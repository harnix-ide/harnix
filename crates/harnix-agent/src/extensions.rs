//! 自定义斜杠命令（`.harnix/commands/*.md`）与 `PostToolUse` 钩子配置加载。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const BUILTIN_SLASH_COMMANDS: &[&str] = &[
    "clear", "new", "compact", "mode", "plan", "effort", "memory", "commit", "role", "diff",
    "undo", "mcp", "help",
];

const MAX_COMMAND_BYTES: u64 = 32 * 1024;
const MAX_COMMANDS: usize = 32;
const MAX_HOOKS_BYTES: u64 = 64 * 1024;
const MAX_HOOKS: usize = 16;

fn default_hook_timeout() -> u64 {
    15
}

fn default_pre_hook_timeout() -> u64 {
    10
}

/// 项目级或用户级自定义斜杠命令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomSlashCommand {
    pub name: String,
    pub description: String,
    pub template: String,
    pub source_path: String,
}

/// 工具执行前在沙箱里运行的拦截/校验钩子配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreToolUseHook {
    pub name: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub path_globs: Vec<String>,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_pre_hook_timeout")]
    pub timeout_secs: u64,
}

/// 修改文件后在沙箱里自动执行的钩子配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostToolUseHook {
    pub name: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub path_globs: Vec<String>,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_hook_timeout")]
    pub timeout_secs: u64,
}

/// 通用生命周期钩子配置（用于 `session_start` / `user_prompt_submit` / `pre_compact` / `subagent_stop` / `stop`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopHook {
    pub name: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_hook_timeout")]
    pub timeout_secs: u64,
}

/// 生命周期钩子别名，覆盖全生命周期事件。
pub type LifecycleHook = StopHook;

/// `PreToolUse` / `UserPromptSubmit` 结构化 JSON 决策输出（兼容 Claude Code `hookSpecificOutput` 与扁平格式）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookJsonDecision {
    /// `"allow"` / `"deny"` / `"ask"`
    pub decision: Option<String>,
    pub reason: Option<String>,
    pub updated_input: Option<serde_json::Value>,
    pub additional_context: Option<String>,
}

/// 解析 Hook stdout 中的结构化 JSON 决策（支持 Claude Code 的 `hookSpecificOutput` 嵌套或顶层字段）。
pub fn parse_hook_json_decision(stdout: &str) -> Option<HookJsonDecision> {
    let trimmed = stdout.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let scope = val.get("hookSpecificOutput").unwrap_or(&val);
    let decision = scope
        .get("permissionDecision")
        .or_else(|| scope.get("decision"))
        .or_else(|| val.get("decision"))
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "allow" | "deny" | "ask" | "block"));
    let reason = scope
        .get("permissionDecisionReason")
        .or_else(|| scope.get("reason"))
        .or_else(|| val.get("reason"))
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let updated_input = scope
        .get("updatedInput")
        .or_else(|| scope.get("updated_input"))
        .or_else(|| val.get("updatedInput"))
        .or_else(|| val.get("updated_input"))
        .filter(|v| v.is_object())
        .cloned();
    let additional_context = scope
        .get("additionalContext")
        .or_else(|| scope.get("additional_context"))
        .or_else(|| val.get("additionalContext"))
        .or_else(|| val.get("additional_context"))
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if decision.is_none()
        && reason.is_none()
        && updated_input.is_none()
        && additional_context.is_none()
    {
        return None;
    }
    Some(HookJsonDecision {
        decision,
        reason,
        updated_input,
        additional_context,
    })
}

#[derive(Debug, Default, Deserialize)]
struct HooksFile {
    #[serde(default)]
    session_start: Vec<LifecycleHook>,
    #[serde(default)]
    user_prompt_submit: Vec<LifecycleHook>,
    #[serde(default)]
    pre_tool_use: Vec<PreToolUseHook>,
    #[serde(default)]
    post_tool_use: Vec<PostToolUseHook>,
    #[serde(default)]
    pre_compact: Vec<LifecycleHook>,
    #[serde(default)]
    subagent_stop: Vec<LifecycleHook>,
    #[serde(default)]
    stop: Vec<StopHook>,
}

fn is_valid_command_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return false;
    }
    bytes
        .iter()
        .all(|b| matches!(*b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn parse_command_markdown(raw: &str) -> (String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let mut description: Option<String> = None;
    let body = if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end_idx) = rest.find("\n---") {
            let front = &rest[..end_idx];
            for line in front.lines() {
                if let Some(val) = line.trim().strip_prefix("description:") {
                    let trimmed = val.trim().trim_matches('"').trim_matches('\'').trim();
                    if !trimmed.is_empty() {
                        description = Some(trimmed.to_string());
                    }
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

    let desc = description.unwrap_or_else(|| {
        body.lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.chars().take(48).collect::<String>())
            .unwrap_or_else(|| "自定义斜杠命令".to_string())
    });

    (desc, body.trim().to_string())
}

fn scan_commands_dir(dir: &Path, out: &mut BTreeMap<String, CustomSlashCommand>) {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(fmeta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if fmeta.file_type().is_symlink() || !fmeta.is_file() || fmeta.len() > MAX_COMMAND_BYTES {
            continue;
        }
        let is_md = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if !is_md {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let name = stem.trim().to_ascii_lowercase();
        if !is_valid_command_name(&name) || BUILTIN_SLASH_COMMANDS.contains(&name.as_str()) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let (description, template) = parse_command_markdown(&raw);
        if template.is_empty() {
            continue;
        }
        out.insert(
            name.clone(),
            CustomSlashCommand {
                name,
                description,
                template,
                source_path: path.display().to_string(),
            },
        );
    }
}

/// 加载用户级和项目级自定义斜杠命令（项目级同名覆盖用户级）。
pub fn load_custom_commands(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
) -> Vec<CustomSlashCommand> {
    let mut map = BTreeMap::new();
    if let Some(udir) = user_config_dir {
        scan_commands_dir(&udir.join("commands"), &mut map);
    }
    scan_commands_dir(&workspace_canon.join(".harnix").join("commands"), &mut map);
    map.into_values().take(MAX_COMMANDS).collect()
}

/// 从已核验的字节解析单个插件斜杠命令（不接触磁盘，严格限制 32 KiB）。
pub fn parse_command_from_bytes(
    local_name: &str,
    bytes: &[u8],
    source_label: &str,
) -> Result<CustomSlashCommand, String> {
    if (bytes.len() as u64) > MAX_COMMAND_BYTES {
        return Err(format!(
            "命令文件 `{local_name}` 超过上限（{} KiB）",
            MAX_COMMAND_BYTES / 1024
        ));
    }
    let name = local_name.trim().to_ascii_lowercase();
    if !is_valid_command_name(&name) {
        return Err(format!("非法命令名称 `{local_name}`"));
    }
    let raw = std::str::from_utf8(bytes)
        .map_err(|_| format!("命令文件 `{local_name}` 不是有效的 UTF-8 文本"))?;
    let (description, template) = parse_command_markdown(raw);
    if template.is_empty() {
        return Err(format!("命令文件 `{local_name}` 正文不能为空"));
    }
    Ok(CustomSlashCommand {
        name,
        description,
        template,
        source_path: source_label.to_string(),
    })
}

/// 把参数填进自定义斜杠命令模板。
pub fn render_custom_command(cmd: &CustomSlashCommand, args: &str) -> String {
    let trimmed_args = args.trim();
    if cmd.template.contains("$ARGUMENTS") {
        cmd.template.replace("$ARGUMENTS", trimmed_args)
    } else if !trimmed_args.is_empty() {
        format!("{}\n\n{trimmed_args}", cmd.template.trim())
    } else {
        cmd.template.trim().to_string()
    }
}

fn read_hooks_file_at(path: &Path) -> HooksFile {
    if let Some(parent) = path.parent()
        && let Ok(pmeta) = fs::symlink_metadata(parent)
        && pmeta.file_type().is_symlink()
    {
        return HooksFile::default();
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return HooksFile::default();
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_HOOKS_BYTES {
        return HooksFile::default();
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return HooksFile::default();
    };
    serde_json::from_str::<HooksFile>(&raw).unwrap_or_default()
}

fn read_hooks_file(workspace_canon: &Path) -> HooksFile {
    read_hooks_file_at(&workspace_canon.join(".harnix").join("hooks.json"))
}

fn read_merged_hooks_files(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
    enable_project_hooks: bool,
) -> Vec<HooksFile> {
    let mut files = Vec::new();
    if let Some(udir) = user_config_dir {
        files.push(read_hooks_file_at(&udir.join("hooks.json")));
    }
    if enable_project_hooks {
        files.push(read_hooks_file(workspace_canon));
    }
    files
}

fn normalize_lifecycle_hooks(hooks: Vec<LifecycleHook>, max_timeout: u64) -> Vec<LifecycleHook> {
    hooks
        .into_iter()
        .filter(|h| !h.program.trim().is_empty())
        .map(|mut h| {
            if h.name.trim().is_empty() {
                h.name = h.program.clone();
            }
            h.timeout_secs = h.timeout_secs.clamp(1, max_timeout);
            h
        })
        .take(MAX_HOOKS)
        .collect()
}

/// 读取工作区 `.harnix/hooks.json` 中的 `pre_tool_use` 钩子列表。
pub fn load_pre_tool_use_hooks(workspace_canon: &Path) -> Vec<PreToolUseHook> {
    load_pre_tool_use_hooks_merged(workspace_canon, None, true)
}

/// 合并读取用户级与项目级 `pre_tool_use` 钩子列表。
pub fn load_pre_tool_use_hooks_merged(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
    enable_project_hooks: bool,
) -> Vec<PreToolUseHook> {
    read_merged_hooks_files(workspace_canon, user_config_dir, enable_project_hooks)
        .into_iter()
        .flat_map(|f| f.pre_tool_use)
        .filter(|h| !h.program.trim().is_empty())
        .map(|mut h| {
            if h.name.trim().is_empty() {
                h.name = h.program.clone();
            }
            h.timeout_secs = h.timeout_secs.clamp(1, 30);
            h
        })
        .take(MAX_HOOKS)
        .collect()
}

/// 读取工作区 `.harnix/hooks.json` 中的 `post_tool_use` 钩子列表。
pub fn load_post_tool_use_hooks(workspace_canon: &Path) -> Vec<PostToolUseHook> {
    load_post_tool_use_hooks_merged(workspace_canon, None, true)
}

/// 合并读取用户级与项目级 `post_tool_use` 钩子列表。
pub fn load_post_tool_use_hooks_merged(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
    enable_project_hooks: bool,
) -> Vec<PostToolUseHook> {
    read_merged_hooks_files(workspace_canon, user_config_dir, enable_project_hooks)
        .into_iter()
        .flat_map(|f| f.post_tool_use)
        .filter(|h| !h.program.trim().is_empty())
        .map(|mut h| {
            if h.name.trim().is_empty() {
                h.name = h.program.clone();
            }
            h.timeout_secs = h.timeout_secs.clamp(1, 60);
            h
        })
        .take(MAX_HOOKS)
        .collect()
}

/// 读取工作区 `.harnix/hooks.json` 中的 `stop` 钩子列表。
pub fn load_stop_hooks(workspace_canon: &Path) -> Vec<StopHook> {
    load_lifecycle_hooks_merged(workspace_canon, None, true, "stop")
}

/// 按事件名合并读取用户级与项目级生命周期钩子（`session_start` / `user_prompt_submit` / `pre_compact` / `subagent_stop` / `stop`）。
pub fn load_lifecycle_hooks_merged(
    workspace_canon: &Path,
    user_config_dir: Option<&Path>,
    enable_project_hooks: bool,
    event: &str,
) -> Vec<LifecycleHook> {
    let raw: Vec<LifecycleHook> =
        read_merged_hooks_files(workspace_canon, user_config_dir, enable_project_hooks)
            .into_iter()
            .flat_map(|f| match event {
                "session_start" => f.session_start,
                "user_prompt_submit" => f.user_prompt_submit,
                "pre_compact" => f.pre_compact,
                "subagent_stop" => f.subagent_stop,
                "stop" => f.stop,
                _ => Vec::new(),
            })
            .collect();
    normalize_lifecycle_hooks(raw, 60)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    fn inner(pat: &[char], txt: &[char]) -> bool {
        let mut pi = 0;
        let mut ti = 0;
        let mut star: Option<(usize, usize)> = None;
        while ti < txt.len() {
            if pi < pat.len() && pat[pi] == '*' {
                if pi + 1 < pat.len() && pat[pi + 1] == '*' {
                    // `**` matches across path separators, optionally consuming following `/`
                    let next_pi = if pi + 2 < pat.len() && pat[pi + 2] == '/' {
                        pi + 3
                    } else {
                        pi + 2
                    };
                    for skip in ti..=txt.len() {
                        if inner(&pat[next_pi..], &txt[skip..]) {
                            return true;
                        }
                    }
                    return false;
                }
                star = Some((pi, ti));
                pi += 1;
            } else if pi < pat.len() && (pat[pi] == txt[ti] || (pat[pi] == '?' && txt[ti] != '/')) {
                pi += 1;
                ti += 1;
            } else if let Some((sp, st)) = star {
                if txt[st] == '/' {
                    return false;
                }
                let next_st = st + 1;
                star = Some((sp, next_st));
                pi = sp + 1;
                ti = next_st;
            } else {
                return false;
            }
        }
        while pi < pat.len() && pat[pi] == '*' {
            pi += 1;
        }
        pi == pat.len()
    }
    inner(&pat, &txt)
}

/// 判断 `PreToolUse` 钩子是否匹配当前工具名与目标路径列表（`path_globs` 为空时可匹配无路径工具如 `proc_exec`）。
pub fn pre_tool_hook_matches(
    hook: &PreToolUseHook,
    tool_name: &str,
    target_paths: &[String],
) -> bool {
    if !hook.tools.is_empty() && !hook.tools.iter().any(|t| t == tool_name) {
        return false;
    }
    if hook.path_globs.is_empty() {
        return true;
    }
    target_paths.iter().any(|p| {
        let norm = p.replace('\\', "/");
        hook.path_globs
            .iter()
            .any(|g| glob_match(&g.replace('\\', "/"), &norm))
    })
}

/// 判断钩子是否匹配当前工具名和被改动的相对路径列表。
pub fn hook_matches(hook: &PostToolUseHook, tool_name: &str, changed_paths: &[String]) -> bool {
    if !hook.tools.is_empty() && !hook.tools.iter().any(|t| t == tool_name) {
        return false;
    }
    if hook.path_globs.is_empty() {
        return !changed_paths.is_empty();
    }
    changed_paths.iter().any(|p| {
        let norm = p.replace('\\', "/");
        hook.path_globs
            .iter()
            .any(|g| glob_match(&g.replace('\\', "/"), &norm))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matching_handles_single_and_double_star() {
        assert!(glob_match("*.rs", "lib.rs"));
        assert!(!glob_match("*.rs", "src/lib.rs"));
        assert!(glob_match("**/*.rs", "src/nested/lib.rs"));
        assert!(glob_match("**/*.rs", "lib.rs"));
        assert!(glob_match("src/*.rs", "src/main.rs"));
        assert!(!glob_match("src/*.rs", "src/a/main.rs"));
    }

    #[test]
    fn parse_hook_json_decision_handles_claude_code_and_flat_formats() {
        let nested = r#"{"hookSpecificOutput":{"permissionDecision":"allow","permissionDecisionReason":"rewritten safely","updatedInput":{"path":"src/safe.rs"},"additionalContext":"check tests"}}"#;
        let d = parse_hook_json_decision(nested).unwrap();
        assert_eq!(d.decision.as_deref(), Some("allow"));
        assert_eq!(d.reason.as_deref(), Some("rewritten safely"));
        assert_eq!(d.updated_input.unwrap()["path"], "src/safe.rs");
        assert_eq!(d.additional_context.as_deref(), Some("check tests"));

        let flat_deny = r#"{"decision":"deny","reason":"forbidden path"}"#;
        let d2 = parse_hook_json_decision(flat_deny).unwrap();
        assert_eq!(d2.decision.as_deref(), Some("deny"));
        assert_eq!(d2.reason.as_deref(), Some("forbidden path"));
    }
}
