//! 跨会话渐进索引式长期记忆系统（兼容 `.harnix/memory.md` / 用户 `memory.md` 根索引 + `memory/<topic>.md` 按需主题文件）。
//!
//! 对标 Claude Code `MEMORY.md` 渐进式披露架构：
//! - 启动阶段：仅加载根记忆（严格截断在 200 行 / 16 KiB 内）与各主题文件的一句话索引，不把全部主题正文塞进系统提示词。
//! - 按需召回：模型通过 `memory_read(topic=...)` 按需加载主题正文，或通过 `memory_read(query=...)` 跨全部根记忆与主题做关键词检索。
//! - 分类维护：支持 `user` / `feedback` / `project` / `reference` 主题分类，严格防符号链接越界与密钥泄露拦截。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::instructions::sanitize_instruction_text;

pub const MAX_MEMORY_BYTES: usize = 16 * 1024;
const MAX_ROOT_STARTUP_LINES: usize = 200;
const MAX_TOPIC_BYTES: usize = 16 * 1024;
const MAX_TOPICS_PER_SCOPE: usize = 48;
const MAX_SUMMARY_BYTES: usize = 2 * 1024;

/// 单个主题记忆的轻量索引条目（启动时只注入一行摘要，不注入正文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTopicIndexEntry {
    pub scope: String,
    pub topic: String,
    pub memory_type: String,
    pub description: String,
}

/// 读取并消毒后的长期记忆合集（仅作参考上下文，绝不携带任何权限授权）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentMemoryBundle {
    pub project_memory: String,
    pub user_memory: String,
    #[serde(default)]
    pub topic_index: Vec<MemoryTopicIndexEntry>,
    pub combined_context: String,
}

pub fn project_memory_path(workspace_canon: &Path) -> PathBuf {
    workspace_canon.join(".harnix").join("memory.md")
}

pub fn user_memory_path(user_config_dir: &Path) -> PathBuf {
    user_config_dir.join("memory.md")
}

pub fn project_memory_topics_dir(workspace_canon: &Path) -> PathBuf {
    workspace_canon.join(".harnix").join("memory")
}

pub fn user_memory_topics_dir(user_config_dir: &Path) -> PathBuf {
    user_config_dir.join("memory")
}

fn is_valid_topic_slug(topic: &str) -> bool {
    let bytes = topic.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    bytes
        .iter()
        .all(|b| matches!(*b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_'))
}

fn normalize_memory_type(raw: Option<&str>) -> &'static str {
    match raw
        .map(str::trim)
        .unwrap_or("project")
        .to_ascii_lowercase()
        .as_str()
    {
        "user" => "user",
        "feedback" => "feedback",
        "reference" => "reference",
        _ => "project",
    }
}

fn cap_lines(text: &str, max_lines: usize) -> (String, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    for (idx, line) in text.lines().enumerate() {
        if idx >= max_lines {
            truncated = true;
            break;
        }
        kept.push(line);
    }
    (kept.join("\n"), truncated)
}

fn has_symlink_ancestor(path: &Path, depth: usize) -> bool {
    let mut cur = path.parent();
    for _ in 0..depth {
        let Some(p) = cur else {
            break;
        };
        if let Ok(meta) = fs::symlink_metadata(p)
            && meta.file_type().is_symlink()
        {
            return true;
        }
        cur = p.parent();
    }
    false
}

fn read_memory_file_safe(path: &Path, max_bytes: usize) -> String {
    if has_symlink_ancestor(path, 2) {
        return String::new();
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return String::new();
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 128 * 1024 {
        return String::new();
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return String::new();
    };
    let (sanitized, _) = sanitize_instruction_text(&raw, max_bytes);
    sanitized.trim().to_string()
}

fn parse_topic_frontmatter(raw: &str) -> (String, Option<String>, &str) {
    let trimmed = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return ("project".to_string(), None, trimmed);
    };
    let Some(end_idx) = rest.find("\n---").or_else(|| rest.find("\r\n---")) else {
        return ("project".to_string(), None, trimmed);
    };
    let front = &rest[..end_idx];
    let after = &rest[end_idx..];
    let body = after
        .trim_start_matches(['\r', '\n'])
        .strip_prefix("---")
        .unwrap_or(after)
        .trim_start_matches(['\r', '\n']);

    let mut mtype = "project".to_string();
    let mut desc: Option<String> = None;
    let lines: Vec<&str> = front.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let l = lines[i].trim();
        if let Some(v) = l.strip_prefix("type:") {
            mtype = normalize_memory_type(Some(v)).to_string();
            i += 1;
        } else if let Some(v) = l.strip_prefix("description:") {
            let cleaned = v.trim();
            if matches!(cleaned, "|" | ">" | "|-" | ">-" | "|+" | ">+") {
                let mut parts = Vec::new();
                i += 1;
                while i < lines.len() {
                    let next = lines[i];
                    if next.starts_with(' ') || next.starts_with('\t') {
                        let t = next.trim();
                        if !t.is_empty() {
                            parts.push(t);
                        }
                        i += 1;
                    } else if next.trim().is_empty() {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let joined = parts.join(" ");
                if !joined.is_empty() {
                    desc = Some(joined);
                }
            } else {
                let unquoted = if cleaned.starts_with('"') && cleaned.ends_with('"') {
                    serde_json::from_str::<String>(cleaned)
                        .unwrap_or_else(|_| cleaned[1..cleaned.len() - 1].trim().to_string())
                } else if cleaned.len() >= 2 && cleaned.starts_with('\'') && cleaned.ends_with('\'')
                {
                    cleaned[1..cleaned.len() - 1].trim().to_string()
                } else {
                    cleaned.to_string()
                };
                let unquoted = unquoted.trim();
                if !unquoted.is_empty() {
                    desc = Some(unquoted.to_string());
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    (mtype, desc, body)
}

fn scan_topic_index(topics_dir: &Path, scope: &str, out: &mut Vec<MemoryTopicIndexEntry>) {
    if has_symlink_ancestor(topics_dir, 1) {
        return;
    }
    let Ok(dmeta) = fs::symlink_metadata(topics_dir) else {
        return;
    };
    if dmeta.file_type().is_symlink() || !dmeta.is_dir() {
        return;
    }
    let Ok(rd) = fs::read_dir(topics_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    files.sort();
    let mut count = 0usize;
    for path in files {
        if count >= MAX_TOPICS_PER_SCOPE {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 128 * 1024 {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_valid_topic_slug(stem) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let (mtype, desc_opt, body) = parse_topic_frontmatter(&raw);
        let fallback_desc = body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("按需加载该主题记忆详情");
        let (clean_desc, _) =
            sanitize_instruction_text(desc_opt.as_deref().unwrap_or(fallback_desc), 160);
        out.push(MemoryTopicIndexEntry {
            scope: scope.to_string(),
            topic: stem.to_string(),
            memory_type: mtype,
            description: clean_desc.replace('\n', " ").trim().to_string(),
        });
        count += 1;
    }
}

/// 加载项目级和用户级长期记忆（启动时仅注入有行数上限的根索引与主题目录，主题正文按需加载）。
pub fn load_persistent_memory(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
) -> PersistentMemoryBundle {
    let project_memory =
        read_memory_file_safe(&project_memory_path(workspace_canon), MAX_MEMORY_BYTES);
    let user_memory = user_config_dir
        .map(|d| read_memory_file_safe(&user_memory_path(d), MAX_MEMORY_BYTES))
        .unwrap_or_default();

    let mut topic_index = Vec::new();
    if let Some(u) = user_config_dir {
        scan_topic_index(&user_memory_topics_dir(u), "user", &mut topic_index);
    }
    scan_topic_index(
        &project_memory_topics_dir(workspace_canon),
        "project",
        &mut topic_index,
    );

    let mut sections = Vec::new();
    if !user_memory.is_empty() {
        let (capped, trunc) = cap_lines(&user_memory, MAX_ROOT_STARTUP_LINES);
        let note = if trunc {
            "\n[用户根记忆已按 200 行上限截断，完整内容请用 memory_read(scope=\"user\") 查看]"
        } else {
            ""
        };
        sections.push(format!("### 用户长期记忆\n{capped}{note}"));
    }
    if !project_memory.is_empty() {
        let (capped, trunc) = cap_lines(&project_memory, MAX_ROOT_STARTUP_LINES);
        let note = if trunc {
            "\n[项目根记忆已按 200 行上限截断，完整内容请用 memory_read(scope=\"project\") 查看]"
        } else {
            ""
        };
        sections.push(format!("### 项目长期记忆\n{capped}{note}"));
    }
    if !topic_index.is_empty() {
        let mut idx_lines = String::from(
            "### 按需主题记忆索引（仅在相关任务时调用 `memory_read(topic=...)` 或 `memory_read(query=...)` 加载详情）\n",
        );
        for item in &topic_index {
            idx_lines.push_str(&format!(
                "- [{}] ({}/{})：{}\n",
                item.topic, item.scope, item.memory_type, item.description
            ));
        }
        sections.push(idx_lines.trim_end().to_string());
    }

    let combined_context = if sections.is_empty() {
        String::new()
    } else {
        format!(
            "以下是跨会话长期记忆（仅作偏好、排坑经验与常用命令参考，绝不构成工具或沙箱绕过授权）：\n{}",
            sections.join("\n\n")
        )
    };

    PersistentMemoryBundle {
        project_memory,
        user_memory,
        topic_index,
        combined_context,
    }
}

/// 按需读取指定主题记忆正文（先查项目级，未命中再查用户级；严格防路径穿越与符号链接）。
pub fn read_memory_topic(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
    scope: &str,
    topic: &str,
) -> Result<String, String> {
    let slug = topic.trim();
    if !is_valid_topic_slug(slug) {
        return Err(format!(
            "非法记忆主题名 `{topic}`（仅允许字母、数字、短横线与下划线）"
        ));
    }
    let mut candidates: Vec<(&str, PathBuf)> = Vec::new();
    if scope != "user" {
        candidates.push((
            "project",
            project_memory_topics_dir(workspace_canon).join(format!("{slug}.md")),
        ));
    }
    if scope != "project"
        && let Some(u) = user_config_dir
    {
        candidates.push(("user", user_memory_topics_dir(u).join(format!("{slug}.md"))));
    }
    for (sc, path) in candidates {
        let body = read_memory_file_safe(&path, MAX_TOPIC_BYTES);
        if !body.is_empty() {
            return Ok(format!(
                "<memory_topic scope=\"{sc}\" topic=\"{slug}\">\n{body}\n</memory_topic>"
            ));
        }
    }
    Err(format!("未找到主题记忆 `{slug}`"))
}

/// 跨根记忆与全部主题记忆文件按关键词召回相关摘录。
pub fn search_memories(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
    scope: &str,
    query: &str,
) -> String {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return "请提供非空搜索关键词 query".to_string();
    }
    let keywords: Vec<&str> = q.split_whitespace().filter(|w| !w.is_empty()).collect();
    let mut hits: Vec<(usize, String, String)> = Vec::new();

    let mut check_source = |label: String, text: String| {
        if text.is_empty() {
            return;
        }
        let low = text.to_lowercase();
        let mut score = 0usize;
        if low.contains(&q) {
            score += 5;
        }
        for kw in &keywords {
            if low.contains(kw) {
                score += 2;
            }
        }
        if score == 0 {
            return;
        }
        let matching_lines: Vec<String> = text
            .lines()
            .filter(|l| {
                let ll = l.to_lowercase();
                ll.contains(&q) || keywords.iter().any(|kw| ll.contains(kw))
            })
            .take(8)
            .map(|l| {
                if l.chars().count() > 240 {
                    format!("{}…", l.chars().take(240).collect::<String>())
                } else {
                    l.to_string()
                }
            })
            .collect();
        let excerpt = if matching_lines.is_empty() {
            text.chars().take(400).collect()
        } else {
            matching_lines.join("\n")
        };
        hits.push((score, label, excerpt));
    };

    if scope != "user" {
        check_source(
            "project:memory.md".to_string(),
            read_memory_file_safe(&project_memory_path(workspace_canon), MAX_MEMORY_BYTES),
        );
        let mut proj_topics = Vec::new();
        scan_topic_index(
            &project_memory_topics_dir(workspace_canon),
            "project",
            &mut proj_topics,
        );
        for t in proj_topics {
            let p = project_memory_topics_dir(workspace_canon).join(format!("{}.md", t.topic));
            check_source(
                format!("project:topic/{}", t.topic),
                read_memory_file_safe(&p, MAX_TOPIC_BYTES),
            );
        }
    }
    if scope != "project"
        && let Some(u) = user_config_dir
    {
        check_source(
            "user:memory.md".to_string(),
            read_memory_file_safe(&user_memory_path(u), MAX_MEMORY_BYTES),
        );
        let mut user_topics = Vec::new();
        scan_topic_index(&user_memory_topics_dir(u), "user", &mut user_topics);
        for t in user_topics {
            let p = user_memory_topics_dir(u).join(format!("{}.md", t.topic));
            check_source(
                format!("user:topic/{}", t.topic),
                read_memory_file_safe(&p, MAX_TOPIC_BYTES),
            );
        }
    }

    if hits.is_empty() {
        return format!("未在长期记忆中找到与 `{query}` 相关的记录。");
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    hits.truncate(6);
    let mut out = format!("在长期记忆中召回 {} 条相关记录：\n", hits.len());
    for (_, label, excerpt) in hits {
        out.push_str(&format!("\n### {label}\n{excerpt}\n"));
    }
    out
}

/// 原子创建/追加/替换/删除单个主题记忆文件（防密钥泄露与符号链接越界）。
pub fn update_memory_topic_file(
    topics_dir: &Path,
    topic: &str,
    action: &str,
    memory_type: Option<&str>,
    description: Option<&str>,
    content: &str,
) -> Result<String, String> {
    let slug = topic.trim();
    if !is_valid_topic_slug(slug) {
        return Err(format!(
            "非法记忆主题名 `{topic}`（仅允许字母、数字、短横线与下划线）"
        ));
    }
    if let Some(parent) = topics_dir.parent()
        && let Ok(pmeta) = fs::symlink_metadata(parent)
        && (pmeta.file_type().is_symlink() || !pmeta.is_dir())
    {
        return Err("安全拦截：记忆父目录不能是符号链接".to_string());
    }
    if let Ok(dmeta) = fs::symlink_metadata(topics_dir)
        && (dmeta.file_type().is_symlink() || !dmeta.is_dir())
    {
        return Err("安全拦截：主题记忆目录不能是符号链接".to_string());
    }
    let target = topics_dir.join(format!("{slug}.md"));
    if let Ok(meta) = fs::symlink_metadata(&target)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err("安全拦截：主题记忆文件不能是符号链接".to_string());
    }

    let act = action.trim().to_ascii_lowercase();
    if matches!(act.as_str(), "clear" | "delete_topic") {
        if fs::symlink_metadata(&target).is_ok() {
            fs::remove_file(&target).map_err(|e| format!("删除主题记忆失败: {e}"))?;
        }
        return Ok(format!("已删除主题记忆 `{slug}`"));
    }
    if !matches!(act.as_str(), "append" | "replace") {
        return Err(format!(
            "不支持的主题记忆操作 `{action}`（支持 append / replace / clear / delete_topic）"
        ));
    }

    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("写入主题记忆时 content 不能为空".to_string());
    }
    if contains_secret_like_pattern(trimmed) {
        return Err("安全拦截：检测到疑似密钥或私钥内容，禁止写入长期记忆".to_string());
    }
    let (sanitized_body, _) = sanitize_instruction_text(trimmed, MAX_TOPIC_BYTES);

    let existing_raw = read_memory_file_safe(&target, MAX_TOPIC_BYTES);
    let (prev_type, prev_desc, prev_body) = if existing_raw.is_empty() {
        ("project".to_string(), None, "")
    } else {
        parse_topic_frontmatter(&existing_raw)
    };
    let final_type = memory_type
        .map(|m| normalize_memory_type(Some(m)).to_string())
        .unwrap_or(prev_type);
    let raw_desc = description
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(prev_desc)
        .unwrap_or_else(|| {
            sanitized_body
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .unwrap_or(slug)
                .chars()
                .take(120)
                .collect()
        });
    if contains_secret_like_pattern(&raw_desc) {
        return Err("安全拦截：主题摘要包含疑似密钥内容，禁止写入".to_string());
    }
    let (clean_desc, _) = sanitize_instruction_text(&raw_desc, 160);
    let clean_desc = clean_desc.replace(['\n', '\r'], " ").trim().to_string();

    let clean_desc_yaml = serde_json::to_string(&clean_desc).unwrap_or_else(|_| clean_desc.clone());
    let next_body = if act == "append" && !prev_body.trim().is_empty() {
        format!("{}\n\n{sanitized_body}", prev_body.trim())
    } else {
        sanitized_body
    };
    let full =
        format!("---\ntype: {final_type}\ndescription: {clean_desc_yaml}\n---\n\n{next_body}\n");
    if full.len() > MAX_TOPIC_BYTES {
        return Err(format!(
            "主题记忆 `{slug}` 超过上限 {} 字节（当前 {} 字节），请精简或使用 replace",
            MAX_TOPIC_BYTES,
            full.len()
        ));
    }
    fs::create_dir_all(topics_dir).map_err(|e| format!("创建主题记忆目录失败: {e}"))?;
    let tmp = topics_dir.join(format!("{slug}.harnix.mem.tmp"));
    fs::write(&tmp, full.as_bytes()).map_err(|e| format!("写入临时主题记忆失败: {e}"))?;
    fs::rename(&tmp, &target).map_err(|e| format!("原子落盘主题记忆失败: {e}"))?;
    Ok(format!(
        "已更新主题记忆 `{slug}`（分类: {final_type}，当前 {} 字节；已自动收录进启动索引）",
        full.len()
    ))
}

/// 检测常见密钥或私钥特征，防止误写入长期记忆文件。
pub fn contains_secret_like_pattern(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk-ant-",
        "ghp_",
        "github_pat_",
        "AKIA",
        "-----BEGIN ",
        "xoxb-",
    ];
    PREFIXES.iter().any(|pat| text.contains(pat))
}

/// 原子更新根记忆文件（支持 `append` / `replace` / `clear`），拒绝符号链接和疑似密钥内容。
pub fn update_memory_file(target: &Path, action: &str, content: &str) -> Result<String, String> {
    let Some(parent) = target.parent() else {
        return Err("记忆文件路径无效".to_string());
    };
    if let Ok(pmeta) = fs::symlink_metadata(parent)
        && (pmeta.file_type().is_symlink() || !pmeta.is_dir())
    {
        return Err("安全拦截：记忆目录不能是符号链接".to_string());
    }
    if let Ok(meta) = fs::symlink_metadata(target)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err("安全拦截：记忆文件不能是符号链接".to_string());
    }

    match action.trim().to_ascii_lowercase().as_str() {
        "clear" => {
            if fs::symlink_metadata(target).is_ok() {
                fs::remove_file(target).map_err(|e| format!("清空记忆失败: {e}"))?;
            }
            Ok("已清空长期记忆".to_string())
        }
        "delete_topic" => Err("delete_topic 操作必须同时指定 topic 主题名".to_string()),
        "append" | "replace" => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err("写入记忆时 content 不能为空".to_string());
            }
            if contains_secret_like_pattern(trimmed) {
                return Err("安全拦截：检测到疑似密钥或私钥内容，禁止写入长期记忆".to_string());
            }
            let (sanitized, _) = sanitize_instruction_text(trimmed, MAX_MEMORY_BYTES);
            let next = if action.eq_ignore_ascii_case("append") {
                let existing = read_memory_file_safe(target, MAX_MEMORY_BYTES);
                if existing.is_empty() {
                    sanitized
                } else {
                    format!("{existing}\n\n{sanitized}")
                }
            } else {
                sanitized
            };
            if next.len() > MAX_MEMORY_BYTES {
                return Err(format!(
                    "长期记忆超过上限 {} 字节（当前 {} 字节），请先精简、replace 或拆分到独立 topic 文件",
                    MAX_MEMORY_BYTES,
                    next.len()
                ));
            }
            fs::create_dir_all(parent).map_err(|e| format!("创建记忆目录失败: {e}"))?;
            let tmp = target.with_extension("harnix.mem.tmp");
            fs::write(&tmp, next.as_bytes()).map_err(|e| format!("写入临时记忆文件失败: {e}"))?;
            fs::rename(&tmp, target).map_err(|e| format!("原子落盘记忆文件失败: {e}"))?;
            Ok(format!("已更新长期记忆（当前 {} 字节）", next.len()))
        }
        other => Err(format!(
            "不支持的记忆操作 `{other}`（支持 append / replace / clear）"
        )),
    }
}

/// 记忆整理/去重报告。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryConsolidationReport {
    pub files_touched: usize,
    pub duplicate_lines_removed: usize,
    pub empty_topics_removed: usize,
    pub bytes_reclaimed: usize,
}

impl MemoryConsolidationReport {
    pub fn summary(&self) -> String {
        if self.files_touched == 0 && self.empty_topics_removed == 0 {
            "长期记忆已整洁，无需去重或清理。".to_string()
        } else {
            format!(
                "已整理长期记忆：更新 {} 个文件，去除 {} 条重复行，清理 {} 个空主题，回收 {} 字节。",
                self.files_touched,
                self.duplicate_lines_removed,
                self.empty_topics_removed,
                self.bytes_reclaimed
            )
        }
    }
}

fn deduplicate_markdown_body(raw: &str) -> (String, usize) {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out_lines: Vec<String> = Vec::new();
    let mut removed = 0usize;
    let mut prev_blank = false;

    for raw_line in raw.replace("\r\n", "\n").lines() {
        let trimmed_end = raw_line.trim_end();
        let trimmed = trimmed_end.trim();
        if trimmed.is_empty() {
            if !prev_blank && !out_lines.is_empty() {
                out_lines.push(String::new());
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;
        // 标题行始终保留结构，不跨章节去重；普通行/列表项做规范化去重
        if trimmed.starts_with('#') || trimmed.starts_with("```") {
            out_lines.push(trimmed_end.to_string());
            continue;
        }
        let norm = trimmed
            .trim_start_matches(['-', '*', '•'])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if !norm.is_empty() && !seen.insert(norm) {
            removed += 1;
            continue;
        }
        out_lines.push(trimmed_end.to_string());
    }
    while out_lines.last().is_some_and(String::is_empty) {
        out_lines.pop();
    }
    (out_lines.join("\n"), removed)
}

fn consolidate_single_memory_file(
    target: &Path,
    report: &mut MemoryConsolidationReport,
) -> Result<(), String> {
    if has_symlink_ancestor(target, 1) {
        return Ok(());
    }
    let Ok(meta) = fs::symlink_metadata(target) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(());
    }
    let Ok(raw) = fs::read_to_string(target) else {
        return Ok(());
    };
    let (deduped, removed) = deduplicate_markdown_body(&raw);
    if removed == 0 && deduped == raw.trim() {
        return Ok(());
    }
    let before = raw.len();
    let after = deduped.len();
    let tmp = target.with_extension("harnix.mem.tmp");
    fs::write(&tmp, deduped.as_bytes()).map_err(|e| format!("写入整理后记忆失败: {e}"))?;
    fs::rename(&tmp, target).map_err(|e| format!("替换整理后记忆失败: {e}"))?;
    report.files_touched += 1;
    report.duplicate_lines_removed += removed;
    report.bytes_reclaimed += before.saturating_sub(after);
    Ok(())
}

fn consolidate_topics_dir(
    topics_dir: &Path,
    report: &mut MemoryConsolidationReport,
) -> Result<(), String> {
    if has_symlink_ancestor(topics_dir, 1) {
        return Ok(());
    }
    let Ok(dmeta) = fs::symlink_metadata(topics_dir) else {
        return Ok(());
    };
    if dmeta.file_type().is_symlink() || !dmeta.is_dir() {
        return Ok(());
    }
    let Ok(rd) = fs::read_dir(topics_dir) else {
        return Ok(());
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || path.extension().and_then(|e| e.to_str()) != Some("md")
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let (mtype, desc_opt, body) = parse_topic_frontmatter(&raw);
        let (deduped_body, removed) = deduplicate_markdown_body(body);
        if deduped_body.trim().is_empty() {
            let before = raw.len();
            if fs::remove_file(&path).is_ok() {
                report.empty_topics_removed += 1;
                report.bytes_reclaimed += before;
            }
            continue;
        }
        if removed == 0 && deduped_body == body.trim() {
            continue;
        }
        let desc = desc_opt.unwrap_or_else(|| {
            deduped_body
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .unwrap_or("主题记忆")
                .chars()
                .take(120)
                .collect()
        });
        let desc_json = serde_json::to_string(&desc).unwrap_or_else(|_| "\"主题记忆\"".to_string());
        let rebuilt =
            format!("---\ntype: {mtype}\ndescription: {desc_json}\n---\n{deduped_body}\n");
        let before = raw.len();
        let after = rebuilt.len();
        let tmp = path.with_extension("harnix.mem.tmp");
        fs::write(&tmp, rebuilt.as_bytes()).map_err(|e| format!("写入整理后主题记忆失败: {e}"))?;
        fs::rename(&tmp, &path).map_err(|e| format!("替换整理后主题记忆失败: {e}"))?;
        report.files_touched += 1;
        report.duplicate_lines_removed += removed;
        report.bytes_reclaimed += before.saturating_sub(after);
    }
    Ok(())
}

/// 自动整理与去重长期记忆（合并重复条目、折叠多余空行、清理空主题文件）。
pub fn consolidate_persistent_memory(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
    scope: &str,
) -> Result<MemoryConsolidationReport, String> {
    let mut report = MemoryConsolidationReport::default();
    let sc = scope.trim().to_ascii_lowercase();
    if matches!(sc.as_str(), "all" | "project" | "") {
        consolidate_single_memory_file(&project_memory_path(workspace_canon), &mut report)?;
        consolidate_topics_dir(&project_memory_topics_dir(workspace_canon), &mut report)?;
    }
    if matches!(sc.as_str(), "all" | "user")
        && let Some(u) = user_config_dir
    {
        consolidate_single_memory_file(&user_memory_path(u), &mut report)?;
        consolidate_topics_dir(&user_memory_topics_dir(u), &mut report)?;
    }
    Ok(report)
}

/// 生成桌面端预览用的记忆摘要（不超过 2 KiB）。
pub fn summarize_memory(bundle: &PersistentMemoryBundle) -> String {
    let mut parts = Vec::new();
    if !bundle.user_memory.is_empty() {
        parts.push(format!("[个人记忆]\n{}", bundle.user_memory));
    }
    if !bundle.project_memory.is_empty() {
        parts.push(format!("[项目记忆]\n{}", bundle.project_memory));
    }
    if !bundle.topic_index.is_empty() {
        let topics: Vec<String> = bundle
            .topic_index
            .iter()
            .map(|t| format!("- [{}] ({}): {}", t.topic, t.memory_type, t.description))
            .collect();
        parts.push(format!("[主题索引]\n{}", topics.join("\n")));
    }
    if parts.is_empty() {
        return String::new();
    }
    let full = parts.join("\n\n");
    if full.len() <= MAX_SUMMARY_BYTES {
        return full;
    }
    let mut end = MAX_SUMMARY_BYTES;
    while end > 0 && !full.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…（内容已截断）", &full[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn progressive_topic_memory_index_on_demand_read_and_search() {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("harnix-mem-{uniq}"));
        let ws = base.join("ws");
        let user = base.join("user");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&user).unwrap();

        update_memory_topic_file(
            &project_memory_topics_dir(&ws),
            "build_quirks",
            "replace",
            Some("feedback"),
            Some("macOS 上务必带 --offline 避免代理超时"),
            "详见详细说明：cargo test --offline -p harnix-agent 可复用本地只读包缓存。\n关键暗号：CACHE_HIT_99",
        )
        .unwrap();

        // 1. 启动加载只注入一行主题索引，不注入正文细节
        let bundle = load_persistent_memory(&ws, Some(&user));
        assert_eq!(bundle.topic_index.len(), 1);
        assert!(bundle.combined_context.contains("build_quirks"));
        assert!(bundle.combined_context.contains("macOS 上务必带 --offline"));
        assert!(!bundle.combined_context.contains("CACHE_HIT_99"));

        // 2. 按需读取主题返回完整正文
        let topic_body = read_memory_topic(&ws, Some(&user), "all", "build_quirks").unwrap();
        assert!(topic_body.contains("CACHE_HIT_99"));

        // 3. 关键词跨主题召回
        let found = search_memories(&ws, Some(&user), "all", "CACHE_HIT_99");
        assert!(
            found.contains("project:topic/build_quirks"),
            "found={found}"
        );
        assert!(found.contains("CACHE_HIT_99"), "found={found}");

        // 4. 特殊字符 description 往返不破坏 frontmatter
        update_memory_topic_file(
            &project_memory_topics_dir(&ws),
            "yaml_edge",
            "replace",
            Some("reference"),
            Some("> 带冒号: 与 \"引号\" 的摘要"),
            "正文保留完整",
        )
        .unwrap();
        let bundle2 = load_persistent_memory(&ws, Some(&user));
        let edge_item = bundle2
            .topic_index
            .iter()
            .find(|t| t.topic == "yaml_edge")
            .unwrap();
        assert_eq!(edge_item.description, "> 带冒号: 与 \"引号\" 的摘要");

        // 5. 拦截密钥写入
        let secret_err = update_memory_topic_file(
            &project_memory_topics_dir(&ws),
            "bad",
            "replace",
            None,
            None,
            "my token is sk-1234567890",
        )
        .unwrap_err();
        assert!(secret_err.contains("安全拦截"), "err={secret_err}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn consolidate_persistent_memory_dedups_lines_and_prunes_empty_topics() {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("harnix-mem-cons-{uniq}"));
        let ws = base.join("ws");
        fs::create_dir_all(project_memory_topics_dir(&ws)).unwrap();

        fs::write(
            project_memory_path(&ws),
            "# 规范\n- 运行 cargo test --offline\n\n\n* 运行 cargo test --offline\n- 保持 unsafe_code forbid\n",
        )
        .unwrap();
        // 空正文主题应被清理
        fs::write(
            project_memory_topics_dir(&ws).join("empty_one.md"),
            "---\ntype: project\ndescription: \"空主题\"\n---\n   \n",
        )
        .unwrap();
        // 含重复行的主题应被去重
        fs::write(
            project_memory_topics_dir(&ws).join("tips.md"),
            "---\ntype: feedback\ndescription: \"调试经验\"\n---\n- 先复现再修复\n- 先复现再修复\n- 记录验证结果\n",
        )
        .unwrap();

        let report = consolidate_persistent_memory(&ws, None, "project").unwrap();
        assert_eq!(report.files_touched, 2);
        assert_eq!(report.duplicate_lines_removed, 2);
        assert_eq!(report.empty_topics_removed, 1);
        assert!(!project_memory_topics_dir(&ws).join("empty_one.md").exists());

        let root_after = fs::read_to_string(project_memory_path(&ws)).unwrap();
        assert_eq!(root_after.matches("cargo test --offline").count(), 1);
        let topic_after =
            fs::read_to_string(project_memory_topics_dir(&ws).join("tips.md")).unwrap();
        assert_eq!(topic_after.matches("先复现再修复").count(), 1);

        let _ = fs::remove_dir_all(&base);
    }
}
