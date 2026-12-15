//! 同源 Markdown 安全解析器与大纲目录提取（FR-A17 / FR-C10–C12）。
//!
//! 对 `<script>` 等危险 HTML 注入做转义清洗，对远程 `http://`/`https://` 图片默认拦截仅显示占位说明。

/// 大纲标题条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownHeading {
    pub level: u8,
    pub title: String,
    pub line: usize,
}

/// 预览块模型（编辑器 Markdown 预览与 Agent 消息流共用此渲染数据结构）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        text: String,
        line: usize,
    },
    CodeBlock {
        lang: String,
        code: String,
    },
    TaskItem {
        checked: bool,
        text: String,
    },
    BulletItem(String),
    Quote(String),
    Paragraph(String),
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    HorizontalRule,
    ImageBlocked {
        alt: String,
        url: String,
    },
    LocalImage {
        alt: String,
        path: String,
    },
}

/// 完整解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownDocument {
    pub headings: Vec<MarkdownHeading>,
    pub blocks: Vec<MarkdownBlock>,
}

/// 解析 CommonMark/GFM 子集（标题、代码块、任务列表、列表、引用、表格、分割线、图片/外链策略与 XSS 消毒）。
pub fn parse_markdown(input: &str) -> MarkdownDocument {
    let mut headings = Vec::new();
    let mut blocks = Vec::new();
    let mut in_code_fence = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();

    let raw_lines: Vec<&str> = input.lines().collect();
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let raw_line = raw_lines[idx];
        let line = sanitize_dangerous_html(raw_line);
        let trimmed = line.trim();

        if let Some(rest) = trimmed.strip_prefix("```") {
            if in_code_fence {
                blocks.push(MarkdownBlock::CodeBlock {
                    lang: std::mem::take(&mut code_lang),
                    code: code_buf.trim_end_matches('\n').to_string(),
                });
                code_buf.clear();
                in_code_fence = false;
            } else {
                in_code_fence = true;
                code_lang = rest.trim().to_string();
            }
            idx += 1;
            continue;
        }

        if in_code_fence {
            code_buf.push_str(&line);
            code_buf.push('\n');
            idx += 1;
            continue;
        }

        if trimmed.is_empty() {
            idx += 1;
            continue;
        }

        // GFM 管道表格：当前行含 `|` 且下一行是合法的 `| --- |` 分隔行
        if trimmed.contains('|')
            && idx + 1 < raw_lines.len()
            && is_table_separator(raw_lines[idx + 1].trim())
        {
            let headers = split_table_cells(trimmed)
                .into_iter()
                .map(|c| sanitize_inline_links(&c))
                .collect::<Vec<_>>();
            let col_count = headers.len().max(1);
            let mut rows = Vec::new();
            idx += 2;
            while idx < raw_lines.len() {
                let row_line = sanitize_dangerous_html(raw_lines[idx]);
                let row_trimmed = row_line.trim();
                if row_trimmed.is_empty()
                    || !row_trimmed.contains('|')
                    || row_trimmed.starts_with("```")
                    || parse_heading_line(row_trimmed).is_some()
                {
                    break;
                }
                let mut cells = split_table_cells(row_trimmed)
                    .into_iter()
                    .map(|c| sanitize_inline_links(&c))
                    .collect::<Vec<_>>();
                cells.resize(col_count, String::new());
                cells.truncate(col_count);
                rows.push(cells);
                idx += 1;
            }
            blocks.push(MarkdownBlock::Table { headers, rows });
            continue;
        }

        if is_horizontal_rule(trimmed) {
            blocks.push(MarkdownBlock::HorizontalRule);
            idx += 1;
            continue;
        }

        if let Some((level, title)) = parse_heading_line(trimmed) {
            let safe_title = sanitize_inline_links(title);
            headings.push(MarkdownHeading {
                level,
                title: safe_title.clone(),
                line: idx,
            });
            blocks.push(MarkdownBlock::Heading {
                level,
                text: safe_title,
                line: idx,
            });
            idx += 1;
            continue;
        }

        if let Some(img_block) = parse_image_line(trimmed) {
            blocks.push(img_block);
            idx += 1;
            continue;
        }

        if let Some(task) = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("* [ ] "))
        {
            blocks.push(MarkdownBlock::TaskItem {
                checked: false,
                text: sanitize_inline_links(task),
            });
            idx += 1;
            continue;
        }
        if let Some(task) = trimmed
            .strip_prefix("- [x] ")
            .or_else(|| trimmed.strip_prefix("- [X] "))
            .or_else(|| trimmed.strip_prefix("* [x] "))
        {
            blocks.push(MarkdownBlock::TaskItem {
                checked: true,
                text: sanitize_inline_links(task),
            });
            idx += 1;
            continue;
        }

        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            blocks.push(MarkdownBlock::BulletItem(sanitize_inline_links(item)));
            idx += 1;
            continue;
        }

        if let Some(quote) = trimmed.strip_prefix("> ") {
            blocks.push(MarkdownBlock::Quote(sanitize_inline_links(quote)));
            idx += 1;
            continue;
        }

        blocks.push(MarkdownBlock::Paragraph(sanitize_inline_links(trimmed)));
        idx += 1;
    }

    if in_code_fence && !code_buf.is_empty() {
        blocks.push(MarkdownBlock::CodeBlock {
            lang: code_lang,
            code: code_buf.trim_end_matches('\n').to_string(),
        });
    }

    MarkdownDocument { headings, blocks }
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 3 {
        return false;
    }
    let first = chars[0];
    matches!(first, '-' | '*' | '_') && chars.iter().all(|&c| c == first)
}

fn split_table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed.strip_prefix('|').unwrap_or(trimmed));
    inner
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

fn is_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    let cells = split_table_cells(trimmed);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let c = cell.trim();
            !c.is_empty()
                && c.chars().any(|ch| ch == '-')
                && c.chars().all(|ch| ch == '-' || ch == ':')
        })
}

fn parse_heading_line(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = trimmed.get(hashes..)?;
    let title = rest.strip_prefix(' ')?.trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes as u8, title))
}

fn parse_image_line(trimmed: &str) -> Option<MarkdownBlock> {
    let rest = trimmed.strip_prefix("![")?;
    let close_alt = rest.find("](")?;
    let alt = rest[..close_alt].to_string();
    let after = &rest[close_alt + 2..];
    let close_url = after.find(')')?;
    let target = after[..close_url].trim().to_string();
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(MarkdownBlock::ImageBlocked { alt, url: target })
    } else {
        Some(MarkdownBlock::LocalImage { alt, path: target })
    }
}

/// 清洗行内 Markdown 链接，拦截危险协议并为外链保留新窗口/只读标记（FR-C12）。
fn sanitize_inline_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open_bracket) = rest.find('[') {
        let before = &rest[..open_bracket];
        out.push_str(before);
        let after_bracket = &rest[open_bracket..];
        let Some(mid) = after_bracket.find("](") else {
            out.push_str(after_bracket);
            return out;
        };
        let label = &after_bracket[1..mid];
        let after_paren = &after_bracket[mid + 2..];
        let Some(close_paren) = after_paren.find(')') else {
            out.push_str(after_bracket);
            return out;
        };
        let target = after_paren[..close_paren].trim();
        let lower = target.to_ascii_lowercase();
        let is_image = before.ends_with('!');
        if !is_image
            && (lower.starts_with("javascript:")
                || lower.starts_with("vbscript:")
                || lower.starts_with("data:text/html"))
        {
            out.push_str(&format!("[{label}](blocked:unsafe-link)"));
        } else if !is_image && (lower.starts_with("http://") || lower.starts_with("https://")) {
            out.push_str(&format!("{label} (外链·无referrer: {target})"));
        } else {
            out.push_str(&after_bracket[..mid + 2 + close_paren + 1]);
        }
        rest = &after_paren[close_paren + 1..];
    }
    out.push_str(rest);
    out
}

/// 对 `<script`、`onerror=`、`javascript:`、`vbscript:` 与 `data:text/html` 等注入载体转义（FR-C12）。
fn sanitize_dangerous_html(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if lower.contains("<script")
        || lower.contains("</script")
        || lower.contains("javascript:")
        || lower.contains("vbscript:")
        || lower.contains("data:text/html")
        || lower.contains("onerror=")
    {
        line.replace('<', "&lt;").replace('>', "&gt;")
    } else {
        line.to_string()
    }
}
