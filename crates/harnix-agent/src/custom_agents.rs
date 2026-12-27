//! 自定义子代理发现与解析（`.harnix/agents/*.md` 与用户级 `agents/*.md`）。
//!
//! 参考 Claude Code `.claude/agents/*.md` 规范：
//! - 支持 YAML frontmatter：`name`、`description`、`model`、`tools`、`disallowed_tools`、`isolation`（`none` | `worktree`）、`max_steps`、`reasoning_effort`。
//! - Markdown 正文作为该子代理的专属系统提示词；项目级同名配置覆盖用户级配置。
//! - 严格防符号链接越界、限制文件体积（32 KiB）和最大代理数量（32 个）。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::instructions::sanitize_instruction_text;

const MAX_AGENT_FILE_BYTES: u64 = 32 * 1024;
const MAX_CUSTOM_AGENTS: usize = 32;

/// 单个自定义子代理配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomSubagentSpec {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub disallowed_tools: Vec<String>,
    /// `none`（默认只读探索/审查）或 `worktree`（独立 Git Worktree 可写隔离）。
    #[serde(default = "default_isolation")]
    pub isolation: String,
    #[serde(default)]
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    pub source_scope: String,
    pub source_path: String,
}

fn default_isolation() -> String {
    "none".to_string()
}

impl CustomSubagentSpec {
    pub fn is_worktree(&self) -> bool {
        self.isolation.eq_ignore_ascii_case("worktree")
    }

    /// 判断工具名是否被该自定义子代理允许。
    pub fn allows_tool(&self, tool_name: &str) -> bool {
        if self
            .disallowed_tools
            .iter()
            .any(|d| d.eq_ignore_ascii_case(tool_name))
        {
            return false;
        }
        if self.tools.is_empty() {
            return true;
        }
        self.tools
            .iter()
            .any(|allowed| allowed == "*" || allowed.eq_ignore_ascii_case(tool_name))
    }
}

fn is_valid_agent_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 {
        return false;
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return false;
    }
    bytes
        .iter()
        .all(|b| matches!(*b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
}

fn parse_string_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    inner
        .split([',', ';'])
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

const PLUGIN_SUBAGENT_FORBIDDEN_TOOLS: &[&str] = &[
    "fs_edit",
    "fs_write",
    "fs_delete",
    "fs_multi_edit",
    "fs_propose_patch",
    "apply_patch",
    "proc_exec",
    "proc_start",
    "proc_input",
    "proc_stop",
    "subagent_explore",
    "subagent_review",
    "subagent_run",
    "subagent_send",
    "subagent_wait",
];

/// 从已核验字节解析插件子代理（上限 32 KiB，不扩大工具、模型、写权限且禁止嵌套）。
pub fn parse_plugin_subagent_from_bytes(
    fallback_name: &str,
    bytes: &[u8],
    source_label: &str,
) -> Result<CustomSubagentSpec, String> {
    if (bytes.len() as u64) > MAX_AGENT_FILE_BYTES {
        return Err(format!(
            "插件子代理 `{fallback_name}` 超过 32 KiB 上限（实际 {} 字节）",
            bytes.len()
        ));
    }
    let raw = std::str::from_utf8(bytes)
        .map_err(|_| format!("插件子代理 `{fallback_name}` 不是有效的 UTF-8 文本"))?;
    let mut spec = parse_agent_markdown(fallback_name, raw, "plugin", source_label)
        .ok_or_else(|| format!("插件子代理 `{fallback_name}` 定义不合法或正文为空"))?;
    // 强制约束：不允许指定更高模型、不允许 worktree 写权限、不允许嵌套或写/执行工具
    spec.model = None;
    spec.isolation = "none".to_string();
    spec.tools.retain(|t| {
        t != "*"
            && !PLUGIN_SUBAGENT_FORBIDDEN_TOOLS
                .iter()
                .any(|bad| bad.eq_ignore_ascii_case(t))
    });
    for bad in PLUGIN_SUBAGENT_FORBIDDEN_TOOLS {
        if !spec
            .disallowed_tools
            .iter()
            .any(|d| d.eq_ignore_ascii_case(bad))
        {
            spec.disallowed_tools.push((*bad).to_string());
        }
    }
    Ok(spec)
}

fn parse_agent_markdown(
    fallback_name: &str,
    raw: &str,
    source_scope: &str,
    source_path: &str,
) -> Option<CustomSubagentSpec> {
    let normalized = raw
        .strip_prefix('\u{FEFF}')
        .unwrap_or(raw)
        .replace("\r\n", "\n");
    let mut name = fallback_name.to_ascii_lowercase();
    let mut description: Option<String> = None;
    let mut model: Option<String> = None;
    let mut tools: Vec<String> = Vec::new();
    let mut disallowed_tools: Vec<String> = Vec::new();
    let mut isolation = "none".to_string();
    let mut max_steps: Option<u32> = None;
    let mut reasoning_effort: Option<String> = None;

    let body = if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end_idx) = rest.find("\n---") {
            let front = &rest[..end_idx];
            let lines: Vec<&str> = front.lines().collect();
            let mut i = 0usize;
            while i < lines.len() {
                let line = lines[i].trim();
                if let Some(v) = line.strip_prefix("name:") {
                    let cand = v
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_ascii_lowercase();
                    if is_valid_agent_name(&cand) {
                        name = cand;
                    }
                    i += 1;
                } else if let Some(v) = line.strip_prefix("description:") {
                    let cleaned = v.trim().trim_matches('"').trim_matches('\'').trim();
                    if !cleaned.is_empty() {
                        description = Some(cleaned.to_string());
                    }
                    i += 1;
                } else if let Some(v) = line.strip_prefix("model:") {
                    let cleaned = v.trim().trim_matches('"').trim_matches('\'').trim();
                    if !cleaned.is_empty() && !cleaned.eq_ignore_ascii_case("inherit") {
                        model = Some(cleaned.to_string());
                    }
                    i += 1;
                } else if let Some(v) = line.strip_prefix("isolation:") {
                    let cleaned = v
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_ascii_lowercase();
                    if matches!(cleaned.as_str(), "worktree" | "none") {
                        isolation = cleaned;
                    }
                    i += 1;
                } else if let Some(v) = line.strip_prefix("max_steps:") {
                    if let Ok(n) = v.trim().parse::<u32>()
                        && n > 0
                    {
                        max_steps = Some(n.clamp(1, 200));
                    }
                    i += 1;
                } else if let Some(v) = line.strip_prefix("reasoning_effort:") {
                    let cleaned = v
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_ascii_lowercase();
                    if matches!(cleaned.as_str(), "auto" | "low" | "medium" | "high") {
                        reasoning_effort = Some(cleaned);
                    }
                    i += 1;
                } else if let Some(v) = line.strip_prefix("tools:") {
                    let inline = parse_string_list(v);
                    if !inline.is_empty() {
                        tools.extend(inline);
                        i += 1;
                    } else {
                        i += 1;
                        while i < lines.len() {
                            let item = lines[i].trim();
                            if let Some(entry) = item.strip_prefix("- ") {
                                let clean = entry.trim().trim_matches('"').trim_matches('\'');
                                if !clean.is_empty() {
                                    tools.push(clean.to_string());
                                }
                                i += 1;
                            } else if item.is_empty() {
                                i += 1;
                            } else {
                                break;
                            }
                        }
                    }
                } else if let Some(v) = line
                    .strip_prefix("disallowed_tools:")
                    .or_else(|| line.strip_prefix("disallowedTools:"))
                {
                    let inline = parse_string_list(v);
                    if !inline.is_empty() {
                        disallowed_tools.extend(inline);
                        i += 1;
                    } else {
                        i += 1;
                        while i < lines.len() {
                            let item = lines[i].trim();
                            if let Some(entry) = item.strip_prefix("- ") {
                                let clean = entry.trim().trim_matches('"').trim_matches('\'');
                                if !clean.is_empty() {
                                    disallowed_tools.push(clean.to_string());
                                }
                                i += 1;
                            } else if item.is_empty() {
                                i += 1;
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    i += 1;
                }
            }
            let after = &rest[end_idx + 4..];
            after.strip_prefix('\n').unwrap_or(after)
        } else {
            normalized.as_str()
        }
    } else {
        normalized.as_str()
    };

    if !is_valid_agent_name(&name) {
        return None;
    }
    let (sanitized_body, _) = sanitize_instruction_text(body.trim(), 24 * 1024);
    let system_prompt = sanitized_body.trim().to_string();
    if system_prompt.is_empty() {
        return None;
    }
    let fallback_desc = system_prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .unwrap_or("自定义专用子代理");
    let (clean_desc, _) =
        sanitize_instruction_text(description.as_deref().unwrap_or(fallback_desc), 160);
    Some(CustomSubagentSpec {
        name,
        description: clean_desc.replace('\n', " ").trim().to_string(),
        system_prompt,
        model,
        tools,
        disallowed_tools,
        isolation,
        max_steps,
        reasoning_effort,
        source_scope: source_scope.to_string(),
        source_path: source_path.to_string(),
    })
}

fn has_symlink_parent(dir: &Path) -> bool {
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.file_type().is_symlink()
    {
        return true;
    }
    if let Some(parent) = dir.parent()
        && let Ok(pmeta) = fs::symlink_metadata(parent)
        && pmeta.file_type().is_symlink()
    {
        return true;
    }
    false
}

fn scan_agents_dir(dir: &Path, scope: &str, out: &mut BTreeMap<String, CustomSubagentSpec>) {
    if has_symlink_parent(dir) {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(fmeta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if fmeta.file_type().is_symlink() || !fmeta.is_file() || fmeta.len() > MAX_AGENT_FILE_BYTES
        {
            continue;
        }
        if !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(spec) = parse_agent_markdown(stem, &raw, scope, &path.display().to_string()) {
            out.insert(spec.name.clone(), spec);
        }
    }
}

/// 扫描用户级（`<user_config_dir>/agents/*.md`）与项目级（`.harnix/agents/*.md`）自定义子代理；项目级同名覆盖用户级。
pub fn discover_custom_subagents(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
) -> Vec<CustomSubagentSpec> {
    let mut map = BTreeMap::new();
    if let Some(udir) = user_config_dir {
        scan_agents_dir(&udir.join("agents"), "user", &mut map);
    }
    scan_agents_dir(
        &workspace_canon.join(".harnix").join("agents"),
        "project",
        &mut map,
    );
    map.into_values().take(MAX_CUSTOM_AGENTS).collect()
}

/// 按名称查找指定自定义子代理。
pub fn find_custom_subagent(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
    name: &str,
) -> Option<CustomSubagentSpec> {
    let needle = name.trim().to_ascii_lowercase();
    discover_custom_subagents(workspace_canon, user_config_dir)
        .into_iter()
        .find(|a| a.name == needle)
}

/// 生成注入系统提示词的轻量 `<available_custom_agents>` 目录索引。
pub fn format_available_custom_agents(agents: &[CustomSubagentSpec]) -> String {
    if agents.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        "<available_custom_agents>\n以下为已注册的自定义专用子代理，匹配场景时可调用 `subagent_run(agent=..., task=..., background=...)` 派发：".to_string(),
    ];
    for a in agents {
        let mode_tag = if a.is_worktree() {
            "worktree 可写隔离"
        } else {
            "只读"
        };
        let model_tag = a
            .model
            .as_deref()
            .map(|m| format!(" · 模型 {m}"))
            .unwrap_or_default();
        lines.push(format!(
            "- `{}` ({}/{mode_tag}{model_tag})：{}",
            a.name, a.source_scope, a.description
        ));
    }
    lines.push("</available_custom_agents>".to_string());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn custom_subagents_discover_parse_override_and_filter_tools() {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("hx-custom-agents-{uniq}"));
        let ws = base.join("ws");
        let user = base.join("user");
        fs::create_dir_all(ws.join(".harnix/agents")).unwrap();
        fs::create_dir_all(user.join("agents")).unwrap();

        fs::write(
            user.join("agents/sec-auditor.md"),
            "---\nname: sec-auditor\ndescription: User security reviewer\ntools: fs_read, fs_search\n---\nCheck secrets.\n",
        )
        .unwrap();
        // 项目级覆盖同名用户级代理，并增加 worktree 隔离代理
        fs::write(
            ws.join(".harnix/agents/sec-auditor.md"),
            "---\nname: sec-auditor\ndescription: Project security reviewer\ntools:\n  - fs_read\n  - fs_search\ndisallowed_tools: [web_fetch]\nmax_steps: 12\n---\nAudit workspace strictly.\n",
        )
        .unwrap();
        fs::write(
            ws.join(".harnix/agents/migrator.md"),
            "---\ndescription: DB migration implementer\nisolation: worktree\nmodel: deepseek/deepseek-chat\n---\nImplement migrations safely.\n",
        )
        .unwrap();

        let agents = discover_custom_subagents(&ws, Some(&user));
        assert_eq!(agents.len(), 2);
        let sec = agents.iter().find(|a| a.name == "sec-auditor").unwrap();
        assert_eq!(sec.source_scope, "project");
        assert_eq!(sec.max_steps, Some(12));
        assert!(sec.allows_tool("fs_read"));
        assert!(!sec.allows_tool("web_fetch"));
        assert!(!sec.allows_tool("fs_edit"));

        let mig = agents.iter().find(|a| a.name == "migrator").unwrap();
        assert!(mig.is_worktree());
        assert_eq!(mig.model.as_deref(), Some("deepseek/deepseek-chat"));

        let prompt = format_available_custom_agents(&agents);
        assert!(prompt.contains("sec-auditor"));
        assert!(prompt.contains("migrator"));

        let _ = fs::remove_dir_all(&base);
    }
}
