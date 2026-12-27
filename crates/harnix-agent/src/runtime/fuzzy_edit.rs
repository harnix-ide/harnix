//! 多级容错局部编辑（参考 OpenCode 匹配链）与统一多文件补丁引擎（参考 Codex `apply_patch`）。
//!
//! 设计原则：
//! - `fs_edit` 按严格到宽松 5 档回退：Exact -> LineTrimmed -> IndentationFlexible -> WhitespaceNormalized -> BlockAnchor；
//! - 除 `replace_all=true` 外，每一档模糊匹配都要求在目标文件中**唯一命中**，绝不猜测多义位置；
//! - `apply_patch` 支持标准 `*** Begin Patch` / `*** Add File` / `*** Update File` / `*** Move to` / `*** Delete File` / `*** End Patch` 语法，并在写入前完成全文件原子预检。

use super::files::preserve_crlf;

/// 命中 `fs_edit` 时的匹配策略标签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditMatchStrategy {
    Exact,
    CrlfNormalized,
    LineTrimmed,
    IndentationFlexible,
    WhitespaceNormalized,
    BlockAnchor,
}

impl EditMatchStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::CrlfNormalized => "crlf_normalized",
            Self::LineTrimmed => "line_trimmed",
            Self::IndentationFlexible => "indentation_flexible",
            Self::WhitespaceNormalized => "whitespace_normalized",
            Self::BlockAnchor => "block_anchor",
        }
    }

    pub fn is_fuzzy(self) -> bool {
        !matches!(self, Self::Exact | Self::CrlfNormalized)
    }
}

/// 单文件 `fs_edit` 应用结果（含实际采用的匹配策略）。
#[derive(Debug, Clone)]
pub struct EditApplyOutcome {
    pub updated: String,
    pub strategy: EditMatchStrategy,
}

/// 兼容旧调用的简洁封装。
pub(super) fn apply_edit_to_text(
    rel: &str,
    current: &str,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
) -> Result<String, String> {
    apply_edit_to_text_with_strategy(rel, current, old_text, new_text, replace_all)
        .map(|out| out.updated)
}

/// 多级容错 `fs_edit`：优先精确匹配，失败时按 4 级安全模糊策略回退（均严格保证唯一命中）。
pub fn apply_edit_to_text_with_strategy(
    rel: &str,
    current: &str,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
) -> Result<EditApplyOutcome, String> {
    if old_text.is_empty() {
        return Err("fs_edit 的 old_text 不能为空（创建新文件请用 fs_write）".to_string());
    }

    // 第 1 档：字面精确匹配（含自动 CRLF 行尾归一）
    let mut match_count = current.match_indices(old_text).count();
    let mut owned_old = None;
    let mut owned_new = Some(preserve_crlf(current, new_text));
    let mut exact_strategy = EditMatchStrategy::Exact;
    if match_count == 0
        && current.contains("\r\n")
        && !old_text.contains("\r\n")
        && old_text.contains('\n')
    {
        let old_crlf = old_text.replace('\n', "\r\n");
        let crlf_count = current.match_indices(&old_crlf).count();
        if crlf_count > 0 {
            match_count = crlf_count;
            owned_old = Some(old_crlf);
            owned_new = Some(new_text.replace("\r\n", "\n").replace('\n', "\r\n"));
            exact_strategy = EditMatchStrategy::CrlfNormalized;
        }
    }
    let eff_old = owned_old.as_deref().unwrap_or(old_text);
    let eff_new = owned_new.as_deref().unwrap_or(new_text);

    if match_count == 1 || (match_count > 1 && replace_all) {
        let updated = if replace_all {
            current.replace(eff_old, eff_new)
        } else {
            current.replacen(eff_old, eff_new, 1)
        };
        return Ok(EditApplyOutcome {
            updated,
            strategy: exact_strategy,
        });
    }
    if match_count > 1 && !replace_all {
        let line_nums = format_match_lines(current, eff_old);
        return Err(format!(
            "old_text 在 `{rel}` 中出现 {match_count} 次（{line_nums}），请补充更多上下文确保唯一匹配或传 replace_all=true"
        ));
    }

    // 精确匹配为 0 次时，按多级行感知模糊链回退（保留原文件行尾格式）
    let line_spans = collect_line_spans(current);
    let old_lines = split_logical_lines(old_text);
    if old_lines.is_empty() {
        return Err(format!(
            "未在 `{rel}` 中找到匹配的 old_text，请先 fs_read 确认最新内容"
        ));
    }
    let trailing_newline_in_old = old_text.ends_with('\n');
    let line_ending = detect_line_ending(current);

    // 第 2 档：缩进弹性匹配（IndentationFlexible：优先于 LineTrimmed，保持块内相对缩进结构，避免 Python/嵌套块误配）
    if !replace_all {
        let indent_matches = find_indentation_flexible_matches(current, &line_spans, &old_lines);
        if indent_matches.len() == 1 {
            let updated = apply_span_replacements(
                current,
                &indent_matches,
                old_text,
                new_text,
                trailing_newline_in_old,
                line_ending,
                true,
            );
            return Ok(EditApplyOutcome {
                updated,
                strategy: EditMatchStrategy::IndentationFlexible,
            });
        } else if indent_matches.len() > 1 {
            let lines = format_span_lines(&indent_matches);
            return Err(format!(
                "old_text（缩进宽容匹配）在 `{rel}` 中出现 {} 次（{lines}），请补充更多上下文确保唯一匹配",
                indent_matches.len()
            ));
        }
    }

    // 第 3 档：行首尾空白忽略匹配（LineTrimmed）
    let trimmed_matches = find_line_trimmed_matches(current, &line_spans, &old_lines);
    if !trimmed_matches.is_empty() {
        if trimmed_matches.len() > 1 && !replace_all {
            let lines = format_span_lines(&trimmed_matches);
            return Err(format!(
                "old_text（忽略首尾空白后）在 `{rel}` 中出现 {} 次（{lines}），请补充更多上下文确保唯一匹配或传 replace_all=true",
                trimmed_matches.len()
            ));
        }
        let updated = apply_span_replacements(
            current,
            &trimmed_matches,
            old_text,
            new_text,
            trailing_newline_in_old,
            line_ending,
            true,
        );
        return Ok(EditApplyOutcome {
            updated,
            strategy: EditMatchStrategy::LineTrimmed,
        });
    }

    if replace_all {
        let hint = suggest_near_matches(current, old_text);
        return Err(format!(
            "未在 `{rel}` 中找到匹配的 old_text（replace_all 模式仅启用精确与行去空白匹配），请先 fs_read 确认最新内容{hint}"
        ));
    }

    // 第 4 档：行内连续空白归一化匹配（WhitespaceNormalized）
    let ws_matches = find_whitespace_normalized_matches(current, &line_spans, &old_lines);
    if ws_matches.len() == 1 {
        let updated = apply_span_replacements(
            current,
            &ws_matches,
            old_text,
            new_text,
            trailing_newline_in_old,
            line_ending,
            true,
        );
        return Ok(EditApplyOutcome {
            updated,
            strategy: EditMatchStrategy::WhitespaceNormalized,
        });
    } else if ws_matches.len() > 1 {
        let lines = format_span_lines(&ws_matches);
        return Err(format!(
            "old_text（空白归一匹配）在 `{rel}` 中出现 {} 次（{lines}），请补充更多上下文确保唯一匹配",
            ws_matches.len()
        ));
    }

    // 第 5 档：块锚点相似度匹配（BlockAnchor：仅针对 >=3 行，首尾锚点行精确去空白匹配 + 内部行编辑距离相似度门槛）
    if old_lines.len() >= 3
        && let Some(anchor_match) = find_block_anchor_match(current, &line_spans, &old_lines)
    {
        let updated = apply_span_replacements(
            current,
            &[anchor_match],
            old_text,
            new_text,
            trailing_newline_in_old,
            line_ending,
            true,
        );
        return Ok(EditApplyOutcome {
            updated,
            strategy: EditMatchStrategy::BlockAnchor,
        });
    }

    let hint = suggest_near_matches(current, old_text);
    Err(format!(
        "未在 `{rel}` 中找到匹配的 old_text，请先 fs_read 确认最新内容{hint}"
    ))
}

#[derive(Debug, Clone, Copy)]
struct LineSpan {
    line_no: usize,
    start: usize,
    content_end: usize,
    full_end: usize,
}

#[derive(Debug, Clone, Copy)]
struct MatchedRange {
    start_line: usize,
    byte_start: usize,
    byte_end_content: usize,
    byte_end_full: usize,
}

fn collect_line_spans(text: &str) -> Vec<LineSpan> {
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut line_no = 1usize;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i] != b'\n' {
            i += 1;
        }
        let content_end = if i > start && bytes[i - 1] == b'\r' {
            i - 1
        } else {
            i
        };
        let full_end = if i < bytes.len() && bytes[i] == b'\n' {
            i + 1
        } else {
            i
        };
        spans.push(LineSpan {
            line_no,
            start,
            content_end,
            full_end,
        });
        i = full_end;
        line_no += 1;
    }
    spans
}

fn split_logical_lines(text: &str) -> Vec<&str> {
    let stripped = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if stripped.is_empty() {
        return Vec::new();
    }
    stripped
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn detect_line_ending(text: &str) -> &'static str {
    if text.contains("\r\n") && !text.replace("\r\n", "").contains('\n') {
        "\r\n"
    } else {
        "\n"
    }
}

fn format_match_lines(current: &str, needle: &str) -> String {
    let mut line_nums = Vec::new();
    for (byte_pos, _) in current.match_indices(needle).take(5) {
        let line = current[..byte_pos].bytes().filter(|&b| b == b'\n').count() + 1;
        line_nums.push(format!("L{line}"));
    }
    line_nums.join(", ")
}

fn format_span_lines(spans: &[MatchedRange]) -> String {
    spans
        .iter()
        .take(5)
        .map(|m| format!("L{}", m.start_line))
        .collect::<Vec<_>>()
        .join(", ")
}

fn find_line_trimmed_matches(
    text: &str,
    spans: &[LineSpan],
    old_lines: &[&str],
) -> Vec<MatchedRange> {
    let n = old_lines.len();
    if n == 0 || spans.len() < n {
        return Vec::new();
    }
    let target_trimmed: Vec<&str> = old_lines.iter().map(|l| l.trim()).collect();
    // 防止全空行片段误匹配任意空行
    if target_trimmed.iter().all(|l| l.is_empty()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + n <= spans.len() {
        let mut ok = true;
        for k in 0..n {
            let line = &text[spans[i + k].start..spans[i + k].content_end];
            if line.trim() != target_trimmed[k] {
                ok = false;
                break;
            }
        }
        if ok {
            out.push(MatchedRange {
                start_line: spans[i].line_no,
                byte_start: spans[i].start,
                byte_end_content: spans[i + n - 1].content_end,
                byte_end_full: spans[i + n - 1].full_end,
            });
            i += n;
        } else {
            i += 1;
        }
    }
    out
}

fn common_indent_prefix<'a>(lines: &[&'a str]) -> &'a str {
    let mut min_prefix: Option<&str> = None;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let ws_len = line
            .bytes()
            .take_while(|b| matches!(*b, b' ' | b'\t'))
            .count();
        let prefix = &line[..ws_len];
        min_prefix = Some(match min_prefix {
            None => prefix,
            Some(cur) => {
                let common = cur
                    .bytes()
                    .zip(prefix.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &cur[..common]
            }
        });
    }
    min_prefix.unwrap_or("")
}

fn dedent_lines(lines: &[&str]) -> Vec<String> {
    let min_indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|b| matches!(*b, b' ' | b'\t')).count())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                let strip = l
                    .bytes()
                    .take_while(|b| matches!(*b, b' ' | b'\t'))
                    .count()
                    .min(min_indent);
                l[strip..].trim_end().to_string()
            }
        })
        .collect()
}

fn find_indentation_flexible_matches(
    text: &str,
    spans: &[LineSpan],
    old_lines: &[&str],
) -> Vec<MatchedRange> {
    let n = old_lines.len();
    if n == 0 || spans.len() < n {
        return Vec::new();
    }
    let target_dedented = dedent_lines(old_lines);
    if target_dedented.iter().all(|l| l.is_empty()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..=(spans.len() - n) {
        let cand_lines: Vec<&str> = (0..n)
            .map(|k| &text[spans[i + k].start..spans[i + k].content_end])
            .collect();
        if dedent_lines(&cand_lines) == target_dedented {
            out.push(MatchedRange {
                start_line: spans[i].line_no,
                byte_start: spans[i].start,
                byte_end_content: spans[i + n - 1].content_end,
                byte_end_full: spans[i + n - 1].full_end,
            });
        }
    }
    out
}

fn collapse_horizontal_ws(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_ws = false;
    for ch in line.trim().chars() {
        if matches!(ch, ' ' | '\t') {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}

fn find_whitespace_normalized_matches(
    text: &str,
    spans: &[LineSpan],
    old_lines: &[&str],
) -> Vec<MatchedRange> {
    let n = old_lines.len();
    if n == 0 || spans.len() < n {
        return Vec::new();
    }
    let target_norm: Vec<String> = old_lines
        .iter()
        .map(|l| collapse_horizontal_ws(l))
        .collect();
    if target_norm.iter().all(|l| l.is_empty()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..=(spans.len() - n) {
        let mut ok = true;
        for k in 0..n {
            let line = &text[spans[i + k].start..spans[i + k].content_end];
            if collapse_horizontal_ws(line) != target_norm[k] {
                ok = false;
                break;
            }
        }
        if ok {
            out.push(MatchedRange {
                start_line: spans[i].line_no,
                byte_start: spans[i].start,
                byte_end_content: spans[i + n - 1].content_end,
                byte_end_full: spans[i + n - 1].full_end,
            });
        }
    }
    out
}

fn levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];
    for (i, ca) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}

fn find_block_anchor_match(
    text: &str,
    spans: &[LineSpan],
    old_lines: &[&str],
) -> Option<MatchedRange> {
    let n = old_lines.len();
    if n < 3 || spans.len() < n {
        return None;
    }
    let first_anchor = old_lines[0].trim();
    let last_anchor = old_lines[n - 1].trim();
    if first_anchor.is_empty()
        || last_anchor.is_empty()
        || first_anchor.len().max(last_anchor.len()) < 4
    {
        return None;
    }

    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for i in 0..spans.len() {
        let start_line = text[spans[i].start..spans[i].content_end].trim();
        if start_line != first_anchor {
            continue;
        }
        let max_j = (i + n + 4).min(spans.len());
        for j in (i + 2)..max_j {
            let end_line = text[spans[j].start..spans[j].content_end].trim();
            if end_line == last_anchor {
                candidates.push((i, j));
                break;
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }

    let score_candidate = |start_idx: usize, end_idx: usize| -> f64 {
        let cand_len = end_idx - start_idx + 1;
        let inner_search = n.saturating_sub(2);
        let inner_cand = cand_len.saturating_sub(2);
        let pairs = inner_search.min(inner_cand);
        if pairs == 0 {
            return if inner_search == 0 && inner_cand == 0 {
                1.0
            } else {
                0.0
            };
        }
        let mut total_sim = 0.0f64;
        for k in 1..=pairs {
            let s_line = old_lines[k].trim();
            let c_line = text[spans[start_idx + k].start..spans[start_idx + k].content_end].trim();
            let max_len = s_line.chars().count().max(c_line.chars().count());
            if max_len == 0 {
                total_sim += 1.0;
            } else {
                let dist = levenshtein_distance(s_line, c_line);
                total_sim += 1.0 - (dist as f64 / max_len as f64);
            }
        }
        let denom = inner_search.max(inner_cand) as f64;
        total_sim / denom
    };

    if candidates.len() == 1 {
        let (s, e) = candidates[0];
        // 单候选门槛 0.70，防止拿过期旧上下文误覆写已修改代码
        if score_candidate(s, e) >= 0.70 {
            return Some(MatchedRange {
                start_line: spans[s].line_no,
                byte_start: spans[s].start,
                byte_end_content: spans[e].content_end,
                byte_end_full: spans[e].full_end,
            });
        }
        return None;
    }

    let mut scored: Vec<(f64, usize, usize)> = candidates
        .into_iter()
        .map(|(s, e)| (score_candidate(s, e), s, e))
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (best_sim, bs, be) = scored[0];
    let second_sim = scored[1].0;
    // 多候选时要求高置信度（>=0.85）且明显领先第二候选（差值 >=0.10）
    if best_sim >= 0.85 && (best_sim - second_sim) >= 0.10 {
        Some(MatchedRange {
            start_line: spans[bs].line_no,
            byte_start: spans[bs].start,
            byte_end_content: spans[be].content_end,
            byte_end_full: spans[be].full_end,
        })
    } else {
        None
    }
}

fn reindent_replacement(
    matched_block: &str,
    old_text: &str,
    new_text: &str,
    line_ending: &str,
) -> String {
    let matched_lines = split_logical_lines(matched_block);
    let old_lines = split_logical_lines(old_text);
    let target_indent = common_indent_prefix(&matched_lines);
    let old_indent = common_indent_prefix(&old_lines);

    let normalized_new = new_text.replace("\r\n", "\n");
    let has_trailing_nl = normalized_new.ends_with('\n');
    let body = normalized_new.strip_suffix('\n').unwrap_or(&normalized_new);

    let result_lines: Vec<String> = if target_indent == old_indent || body.is_empty() {
        body.split('\n').map(str::to_string).collect()
    } else {
        body.split('\n')
            .map(|line| {
                if line.trim().is_empty() {
                    String::new()
                } else if let Some(rest) = line.strip_prefix(old_indent) {
                    format!("{target_indent}{rest}")
                } else {
                    let old_ws_len = old_indent.len();
                    let line_ws_len = line
                        .bytes()
                        .take_while(|b| matches!(*b, b' ' | b'\t'))
                        .count();
                    let strip = line_ws_len.min(old_ws_len);
                    format!("{target_indent}{}", &line[strip..])
                }
            })
            .collect()
    };

    let mut joined = result_lines.join(line_ending);
    if has_trailing_nl {
        joined.push_str(line_ending);
    }
    joined
}

fn apply_span_replacements(
    current: &str,
    matches: &[MatchedRange],
    old_text: &str,
    new_text: &str,
    trailing_newline_in_old: bool,
    line_ending: &str,
    preserve_indent: bool,
) -> String {
    let mut out = String::with_capacity(current.len());
    let mut cursor = 0usize;
    for m in matches {
        // 若 old_text 以换行结尾，但非空 new_text 漏写了末尾换行，仅替换到 content_end 以保住原行尾换行，避免与下一行粘连。
        let eat_trailing_nl =
            trailing_newline_in_old && (new_text.is_empty() || new_text.ends_with('\n'));
        let replace_end = if eat_trailing_nl {
            m.byte_end_full
        } else {
            m.byte_end_content
        };
        out.push_str(&current[cursor..m.byte_start]);
        let matched_slice = &current[m.byte_start..replace_end];
        let replacement = if preserve_indent {
            reindent_replacement(matched_slice, old_text, new_text, line_ending)
        } else {
            preserve_crlf(current, new_text)
        };
        out.push_str(&replacement);
        cursor = replace_end;
    }
    out.push_str(&current[cursor..]);
    out
}

pub(super) fn suggest_near_matches(current: &str, old_text: &str) -> String {
    let anchor = old_text
        .lines()
        .map(str::trim)
        .find(|l| l.len() >= 4)
        .unwrap_or("");
    if anchor.is_empty() {
        return String::new();
    }
    let anchor_low = anchor.to_ascii_lowercase();
    let lines: Vec<&str> = current.lines().collect();
    let mut snippets = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if line.to_ascii_lowercase().contains(&anchor_low) {
            let start = idx.saturating_sub(2);
            let end = (idx + 3).min(lines.len());
            let body = lines[start..end]
                .iter()
                .enumerate()
                .map(|(off, l)| format!("{:>4} | {l}", start + off + 1))
                .collect::<Vec<_>>()
                .join("\n");
            snippets.push(format!("相近位置 L{} 附近：\n{body}", idx + 1));
            if snippets.len() >= 2 {
                break;
            }
        }
    }
    if snippets.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", snippets.join("\n\n"))
    }
}

// ---------------- Codex 风格统一补丁 `apply_patch` 解析与应用 ----------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchFileOp {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<PatchHunk>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchHunk {
    pub context_header: Option<String>,
    pub lines: Vec<PatchLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchLine {
    Context(String),
    Remove(String),
    Add(String),
}

/// 解析 Codex 风格 `*** Begin Patch` ... `*** End Patch` 多文件补丁文本。
pub fn parse_apply_patch(patch_text: &str) -> Result<Vec<PatchFileOp>, String> {
    let normalized = patch_text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let Some(begin_idx) = lines.iter().position(|l| {
        let t = l.trim();
        t == "*** Begin Patch" || t == "*** Begin Patch ***"
    }) else {
        return Err("补丁缺少 `*** Begin Patch` 起始标记".to_string());
    };
    let Some(end_rel) = lines[begin_idx + 1..].iter().position(|l| {
        let t = l.trim();
        t == "*** End Patch" || t == "*** End Patch ***"
    }) else {
        return Err("补丁缺少 `*** End Patch` 结束标记".to_string());
    };
    let body = &lines[begin_idx + 1..begin_idx + 1 + end_rel];
    let mut ops = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        let line = body[i].trim_end();
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some(raw_path) = line.strip_prefix("*** Add File:") {
            let path = raw_path.trim().replace('\\', "/");
            if path.is_empty() {
                return Err("`*** Add File:` 缺少文件路径".to_string());
            }
            i += 1;
            let mut added_lines = Vec::new();
            while i < body.len() && !is_patch_file_directive(body[i]) {
                let l = body[i];
                if l.trim().is_empty() && next_non_empty_is_file_directive(body, i + 1) {
                    i += 1;
                    continue;
                }
                if let Some(rest) = l.strip_prefix('+') {
                    added_lines.push(rest);
                } else {
                    return Err(format!(
                        "`*** Add File: {path}` 正文行必须以 `+` 开头，实际为 `{l}`"
                    ));
                }
                i += 1;
            }
            let mut content = added_lines.join("\n");
            if !added_lines.is_empty() {
                content.push('\n');
            }
            ops.push(PatchFileOp::Add { path, content });
        } else if let Some(raw_path) = line.strip_prefix("*** Delete File:") {
            let path = raw_path.trim().replace('\\', "/");
            if path.is_empty() {
                return Err("`*** Delete File:` 缺少文件路径".to_string());
            }
            i += 1;
            ops.push(PatchFileOp::Delete { path });
        } else if let Some(raw_path) = line.strip_prefix("*** Update File:") {
            let path = raw_path.trim().replace('\\', "/");
            if path.is_empty() {
                return Err("`*** Update File:` 缺少文件路径".to_string());
            }
            i += 1;
            let mut move_to = None;
            if i < body.len()
                && let Some(raw_dest) = body[i].trim_end().strip_prefix("*** Move to:")
            {
                let dest = raw_dest.trim().replace('\\', "/");
                if dest.is_empty() {
                    return Err(format!(
                        "`*** Update File: {path}` 的 `*** Move to:` 路径为空"
                    ));
                }
                move_to = Some(dest);
                i += 1;
            }
            let mut hunks: Vec<PatchHunk> = Vec::new();
            let mut cur_header: Option<String> = None;
            let mut cur_lines: Vec<PatchLine> = Vec::new();
            while i < body.len() && !is_patch_file_directive(body[i]) {
                let l = body[i];
                if l.trim() == "*** End of File" {
                    i += 1;
                    continue;
                }
                if let Some(rest) = l.strip_prefix("@@") {
                    if !cur_lines.is_empty() {
                        hunks.push(PatchHunk {
                            context_header: cur_header.take(),
                            lines: std::mem::take(&mut cur_lines),
                        });
                    }
                    // 兼容标准 unified diff 范围头 `@@ -10,5 +10,6 @@ fn main()`：剥离范围号只取尾部函数锚点
                    let trimmed_rest = rest.trim();
                    let hdr = if let Some(after_second) = trimmed_rest
                        .find("@@")
                        .map(|idx| trimmed_rest[idx + 2..].trim())
                    {
                        after_second
                    } else {
                        trimmed_rest
                    };
                    cur_header = (!hdr.is_empty()).then(|| hdr.to_string());
                } else if let Some(rest) = l.strip_prefix(' ') {
                    cur_lines.push(PatchLine::Context(rest.to_string()));
                } else if let Some(rest) = l.strip_prefix('-') {
                    cur_lines.push(PatchLine::Remove(rest.to_string()));
                } else if let Some(rest) = l.strip_prefix('+') {
                    cur_lines.push(PatchLine::Add(rest.to_string()));
                } else if l.is_empty() {
                    if !next_non_empty_is_file_directive(body, i + 1) {
                        cur_lines.push(PatchLine::Context(String::new()));
                    }
                } else {
                    return Err(format!(
                        "`*** Update File: {path}` 含非法补丁行（需以空格/`+`/`-`/`@@` 开头）：`{l}`"
                    ));
                }
                i += 1;
            }
            if !cur_lines.is_empty() {
                hunks.push(PatchHunk {
                    context_header: cur_header.take(),
                    lines: cur_lines,
                });
            }
            if hunks.is_empty() && move_to.is_none() {
                return Err(format!("`*** Update File: {path}` 未包含任何变更 hunk"));
            }
            ops.push(PatchFileOp::Update {
                path,
                move_to,
                hunks,
            });
        } else {
            return Err(format!("补丁包含无法识别的指令行: `{line}`"));
        }
    }
    if ops.is_empty() {
        return Err("补丁中未包含任何文件操作".to_string());
    }
    Ok(ops)
}

fn is_patch_file_directive(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("*** Add File:")
        || t.starts_with("*** Delete File:")
        || t.starts_with("*** Update File:")
        || t == "*** End Patch"
        || t == "*** End Patch ***"
}

/// 判断从 `start` 起下一个非空行是否是新的文件指令（或已到补丁末尾），用于忽略文件块之间的分隔空行。
fn next_non_empty_is_file_directive(body: &[&str], start: usize) -> bool {
    for line in &body[start..] {
        if line.trim().is_empty() {
            continue;
        }
        return is_patch_file_directive(line);
    }
    true
}

/// 将 `PatchHunk` 序列按顺序应用到原文本，利用上下文锚点与多级容错匹配定位每个 hunk。
pub fn apply_hunks_to_text(
    rel: &str,
    original: &str,
    hunks: &[PatchHunk],
) -> Result<String, String> {
    let line_ending = detect_line_ending(original);
    let had_trailing_nl = original.ends_with('\n');
    let mut file_lines: Vec<String> = split_logical_lines(original)
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut search_from = 0usize;

    for (hidx, hunk) in hunks.iter().enumerate() {
        let old_seq: Vec<&str> = hunk
            .lines
            .iter()
            .filter_map(|l| match l {
                PatchLine::Context(s) | PatchLine::Remove(s) => Some(s.as_str()),
                PatchLine::Add(_) => None,
            })
            .collect();
        let new_seq: Vec<String> = hunk
            .lines
            .iter()
            .filter_map(|l| match l {
                PatchLine::Context(s) | PatchLine::Add(s) => Some(s.clone()),
                PatchLine::Remove(_) => None,
            })
            .collect();

        // 若有 `@@ <anchor>` 上下文头，优先把搜索起点推进到锚点附近
        let mut effective_from = search_from;
        if let Some(hdr) = hunk.context_header.as_deref()
            && let Some(pos) = file_lines
                .iter()
                .enumerate()
                .skip(search_from)
                .find(|(_, l)| l.trim() == hdr || l.contains(hdr))
                .map(|(idx, _)| idx)
        {
            effective_from = pos;
        }

        if old_seq.is_empty() {
            // 纯新增 hunk：追加到锚点后或文件末尾
            let insert_at = if hunk.context_header.is_some() {
                (effective_from + 1).min(file_lines.len())
            } else {
                file_lines.len()
            };
            file_lines.splice(insert_at..insert_at, new_seq.clone());
            search_from = insert_at + new_seq.len();
            continue;
        }

        let (pos, used_trimmed) = find_hunk_position(&file_lines, &old_seq, effective_from)
            .or_else(|| {
                if effective_from > 0 {
                    find_hunk_position(&file_lines, &old_seq, 0)
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                format!(
                    "文件 `{rel}` 的第 {} 个 hunk 未找到匹配上下文（首行：`{}`）",
                    hidx + 1,
                    old_seq.first().copied().unwrap_or("")
                )
            })?;

        let end = pos + old_seq.len();
        let replacement_lines: Vec<String> = if used_trimmed {
            let matched_refs: Vec<&str> = file_lines[pos..end].iter().map(String::as_str).collect();
            let target_indent = common_indent_prefix(&matched_refs);
            let old_indent = common_indent_prefix(&old_seq);
            if target_indent == old_indent {
                new_seq
            } else {
                new_seq
                    .into_iter()
                    .map(|line| {
                        if line.trim().is_empty() {
                            String::new()
                        } else if let Some(rest) = line.strip_prefix(old_indent) {
                            format!("{target_indent}{rest}")
                        } else {
                            let strip = line
                                .bytes()
                                .take_while(|b| matches!(*b, b' ' | b'\t'))
                                .count()
                                .min(old_indent.len());
                            format!("{target_indent}{}", &line[strip..])
                        }
                    })
                    .collect()
            }
        } else {
            new_seq
        };
        let inserted_len = replacement_lines.len();
        file_lines.splice(pos..end, replacement_lines);
        search_from = pos + inserted_len;
    }

    let mut out = file_lines.join(line_ending);
    if (had_trailing_nl || original.is_empty()) && !file_lines.is_empty() {
        out.push_str(line_ending);
    }
    Ok(out)
}

fn find_hunk_position(lines: &[String], needle: &[&str], from: usize) -> Option<(usize, bool)> {
    let n = needle.len();
    if n == 0 || lines.len() < n || from + n > lines.len() {
        return None;
    }
    // 1. 精确行匹配
    for i in from..=(lines.len() - n) {
        if (0..n).all(|k| lines[i + k] == needle[k]) {
            return Some((i, false));
        }
    }
    // 2. 忽略行尾空白匹配
    for i in from..=(lines.len() - n) {
        if (0..n).all(|k| lines[i + k].trim_end() == needle[k].trim_end()) {
            return Some((i, false));
        }
    }
    // 3. 忽略行首尾空白匹配（仅唯一命中时采纳，由调用方按目标块缩进重排新行）
    let mut trimmed_hits = Vec::new();
    for i in from..=(lines.len() - n) {
        if (0..n).all(|k| lines[i + k].trim() == needle[k].trim()) {
            trimmed_hits.push(i);
        }
    }
    if trimmed_hits.len() == 1 {
        return Some((trimmed_hits[0], true));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_edit_handles_indentation_trailing_ws_and_block_anchor() {
        let src = "fn demo() {\n    let alpha = 1;  \n    let beta = 2;\n    let gamma = 3;\n}\n";

        // 1. 缩进差了 2 空格 + 尾随空格 -> IndentationFlexible 优先命中并保留 4 空格缩进
        let r1 = apply_edit_to_text_with_strategy(
            "src/demo.rs",
            src,
            "  let alpha = 1;\n  let beta = 2;",
            "  let alpha = 10;\n  let beta = 20;",
            false,
        )
        .unwrap();
        assert_eq!(r1.strategy, EditMatchStrategy::IndentationFlexible);
        assert!(
            r1.updated
                .contains("    let alpha = 10;\n    let beta = 20;"),
            "updated={}",
            r1.updated
        );

        // 1b. old_text 带末尾换行但 new_text 忘写末尾换行时，不会把下一行粘连到同一行
        let r1b = apply_edit_to_text_with_strategy(
            "src/demo.rs",
            src,
            "  let alpha = 1;\n",
            "  let alpha = 99;",
            false,
        )
        .unwrap();
        assert!(
            r1b.updated
                .contains("    let alpha = 99;\n    let beta = 2;"),
            "updated={}",
            r1b.updated
        );

        // 2. 块锚点相似度（首尾锚点一致，中间有轻微差异）
        let src2 = "fn compute() {\n    let step_one = init_state();\n    let step_two = run_core(step_one);\n    return step_two;\n}\n";
        let r2 = apply_edit_to_text_with_strategy(
            "src/compute.rs",
            src2,
            "fn compute() {\n    let step_one = init_state();\n    let step_two = run_cor(step_one);\n    return step_two;\n}",
            "fn compute() {\n    let step_one = init_state();\n    let step_two = run_core_v2(step_one);\n    return step_two;\n}",
            false,
        )
        .unwrap();
        assert_eq!(r2.strategy, EditMatchStrategy::BlockAnchor);
        assert!(r2.updated.contains("run_core_v2"));

        // 3. 多义模糊匹配必须拒绝而非瞎改
        let dup = "fn a() {\n    x();\n}\nfn b() {\n    x();\n}\n";
        let err =
            apply_edit_to_text_with_strategy("dup.rs", dup, "  x();", "  y();", false).unwrap_err();
        assert!(err.contains("出现 2 次"), "err={err}");
    }

    #[test]
    fn apply_patch_parses_and_applies_add_update_move_delete() {
        // 文件块之间故意带空行分隔，并使用标准 unified diff @@ 范围头
        let patch = r#"*** Begin Patch
*** Add File: src/new.rs
+pub fn hi() -> i32 { 42 }

*** Update File: src/old.rs
@@ -2,3 +2,3 @@ fn main()
 fn main() {
-    println!("old");
+    println!("new");
 }

*** Delete File: src/unused.rs
*** End Patch
"#;
        let ops = parse_apply_patch(patch).unwrap();
        assert_eq!(ops.len(), 3);
        let PatchFileOp::Update { hunks, .. } = &ops[1] else {
            panic!("expected update");
        };
        let orig = "fn helper() {}\nfn main() {\n    println!(\"old\");\n}\n";
        let updated = apply_hunks_to_text("src/old.rs", orig, hunks).unwrap();
        assert!(updated.contains("println!(\"new\")"));
        assert!(!updated.contains("println!(\"old\")"));
    }
}
