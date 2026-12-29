//! 插件贡献来源抽象、字节级声明解析、名称消歧与实例级核对（Agent 不直接依赖插件持久化与协议 crate）。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::custom_agents::{CustomSubagentSpec, parse_plugin_subagent_from_bytes};
use crate::extensions::{BUILTIN_SLASH_COMMANDS, CustomSlashCommand, parse_command_from_bytes};
use crate::roles::{RoleProfile, parse_plugin_roles_from_bytes, preset_roles};
use crate::skills::{format_plugin_skill_resource, parse_skill_from_bytes};

/// Agent 侧可见的插件贡献分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ContributionKind {
    Command,
    Skill,
    Role,
    Subagent,
}

/// 指向某项插件贡献的精确实例键（工作区 + 插件 ID + 类型 + 本地名 + 实例 ID + 代次）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ContributionKey {
    pub workspace_root: String,
    pub plugin_id: String,
    pub kind: ContributionKind,
    pub local_name: String,
    pub instance_id: String,
    pub generation: u64,
}

impl ContributionKey {
    pub fn full_name(&self) -> String {
        format!("{}:{}", self.plugin_id, self.local_name)
    }
}

/// 插件贡献解析与核对错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributionError {
    pub code: String,
    pub message: String,
}

impl ContributionError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for ContributionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for ContributionError {}

/// 目录快照中的单条轻量元数据（不含命令模板、Skill 正文或角色系统提示词）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContributionEntry {
    pub key: ContributionKey,
    pub full_name: String,
    pub title: String,
    pub description: String,
    pub source_label: String,
    #[serde(default)]
    pub bundled_resources: Vec<String>,
}

/// 工作区插件贡献目录不可变快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContributionSnapshot {
    pub revision: u64,
    pub entries: Vec<ContributionEntry>,
}

impl ContributionSnapshot {
    pub fn entries_of(&self, kind: ContributionKind) -> Vec<&ContributionEntry> {
        self.entries.iter().filter(|e| e.key.kind == kind).collect()
    }

    pub fn resolve_full(
        &self,
        kind: ContributionKind,
        full_name: &str,
    ) -> Option<&ContributionEntry> {
        self.entries
            .iter()
            .find(|e| e.key.kind == kind && e.full_name == full_name)
    }

    /// 仅当唯一一个插件提供该短名时返回命中；多个插件同名冲突时只认全名。
    pub fn resolve_unique_short(
        &self,
        kind: ContributionKind,
        local_name: &str,
    ) -> Option<&ContributionEntry> {
        let mut matched = self
            .entries
            .iter()
            .filter(|e| e.key.kind == kind && e.key.local_name == local_name);
        let first = matched.next()?;
        if matched.next().is_some() {
            return None;
        }
        Some(first)
    }
}

/// 插件调用任务溯源元数据（可选，向后兼容旧版 `TaskProvenance` JSON 记录）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginProvenanceRef {
    pub full_name: String,
    pub source: String,
    pub version: String,
    pub content_sha256: String,
}

/// 插件声明式调用请求（命令与角色均按完整实例键指定，不回退普通字符串猜测）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginTurn {
    pub command: Option<ContributionKey>,
    pub args: String,
    pub role: Option<ContributionKey>,
}

/// 插件工具调用输入（交由服务端插件运行时核对实例、权限并执行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginToolCall {
    pub full_name: String,
    pub call_id: String,
    pub arguments_json: String,
}

/// 插件工具执行输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginToolResult {
    pub output: String,
    pub is_error: bool,
    pub ui_card_json: Option<String>,
}

/// 插件 Hook 汇总结果（`deny` 优先于 `ask` 和 `allow`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHookOutcome {
    pub decision: String,
    pub reason: Option<String>,
    pub updated_input: Option<serde_json::Value>,
    pub additional_context: Option<String>,
}

/// 插件托管 MCP 服务摘要（随目录快照与授权校验同步）。
#[derive(Debug, Clone)]
pub struct PluginMcpServerInfo {
    pub instance_id: String,
    pub plugin_id: String,
    pub server_name: String,
    pub fingerprint: String,
    pub config: crate::mcp::McpServerConfig,
}

/// 进程由插件宿主监管。通知只写入，不等待服务器回包。
pub trait PluginMcpStdio: Send + Sync {
    fn exchange(&self, line: &str, reply: bool) -> Result<String, String>;
    fn is_alive(&self) -> bool;
    fn shutdown(&self);
}

/// 服务端插件贡献来源接口（所有方法均借用 `&self`，线程安全且与当前工作区快照同步）。
pub trait ContributionSource: Send + Sync {
    fn snapshot(&self) -> Arc<ContributionSnapshot>;
    fn check_current(&self, key: &ContributionKey) -> Result<(), ContributionError>;
    fn resolve_command(
        &self,
        key: &ContributionKey,
        args: &str,
    ) -> Result<String, ContributionError>;
    fn read_skill(
        &self,
        key: &ContributionKey,
        resource: Option<&str>,
    ) -> Result<String, ContributionError>;
    fn resolve_role(&self, key: &ContributionKey) -> Result<RoleProfile, ContributionError>;
    fn resolve_subagent(
        &self,
        key: &ContributionKey,
    ) -> Result<CustomSubagentSpec, ContributionError> {
        Err(ContributionError::new(
            "NOT_FOUND",
            format!("插件子代理 `{}` 不存在", key.full_name()),
        ))
    }
    /// 查询某个当前实例贡献对应的任务溯源信息（全名、来源、版本、摘要）。
    fn provenance_for(&self, _key: &ContributionKey) -> Option<PluginProvenanceRef> {
        None
    }

    /// 导出当前工作区可进入 `ToolSearch` 懒加载目录的插件工具描述。
    fn plugin_tools(&self) -> Vec<crate::provider::ToolSpec> {
        Vec::new()
    }

    /// 模型使用的工具名要满足供应商限制。询问模式只暴露声明为只读的工具。
    fn agent_plugin_tools(&self, _allow_write: bool) -> Vec<crate::provider::ToolSpec> {
        self.plugin_tools()
    }

    fn plugin_tool_backend(&self, name: &str, _allow_write: bool) -> Option<&'static str> {
        self.is_plugin_tool(name).then_some("plugin-wasm")
    }

    /// 判断工具名是否属于当前工作区已启用插件声明的工具。
    fn is_plugin_tool(&self, _name: &str) -> bool {
        false
    }

    /// 执行插件工具（调用前必须在服务端重查实例代次与授权）。
    fn invoke_plugin_tool(
        &self,
        call: PluginToolCall,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<PluginToolResult, ContributionError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            Err(ContributionError::new(
                "NOT_FOUND",
                format!("插件工具 `{}` 不可用", call.full_name),
            ))
        })
    }

    /// 执行当前工作区已启用的插件 Hook（拒绝优先）。
    fn run_plugin_hooks(
        &self,
        _event: &str,
        _payload_json: &str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Option<PluginHookOutcome>, ContributionError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async { Ok(None) })
    }

    /// 判断工作区是否启用了支持上下文解析的指定插件。
    fn has_context_plugin(&self, _plugin_id: &str) -> bool {
        false
    }

    /// 调用指定插件的上下文解析接口。
    fn resolve_plugin_context(
        &self,
        plugin_id: &str,
        _query: &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, ContributionError>> + Send + '_>,
    > {
        let pid = plugin_id.to_owned();
        Box::pin(async move {
            Err(ContributionError::new(
                "NOT_FOUND",
                format!("插件 `{pid}` 未提供上下文解析"),
            ))
        })
    }

    /// 列出工作区已启用插件声明的 MCP 服务及 D46 指纹（不自动启动进程）。
    fn plugin_mcp_servers(&self) -> Vec<PluginMcpServerInfo> {
        Vec::new()
    }

    fn authorize_plugin_mcp(
        &self,
        _server: &PluginMcpServerInfo,
        _local_only: bool,
    ) -> Result<(), String> {
        Err("没有可用的插件 MCP 宿主".into())
    }

    fn open_plugin_mcp_stdio(
        &self,
        _server: &PluginMcpServerInfo,
    ) -> Result<Arc<dyn PluginMcpStdio>, String> {
        Err("没有可用的插件 MCP 宿主".into())
    }

    /// 投递宿主事件到插件去抖队列（150ms 批量投递）。
    fn emit_host_event(&self, _kind: &str, _payload_json: &str) {}
}

/// 默认空来源（未接入插件宿主时使用）。
#[derive(Debug, Default)]
pub struct EmptySource;

impl ContributionSource for EmptySource {
    fn snapshot(&self) -> Arc<ContributionSnapshot> {
        Arc::new(ContributionSnapshot::default())
    }

    fn check_current(&self, key: &ContributionKey) -> Result<(), ContributionError> {
        Err(ContributionError::new(
            "PLUGIN_STALE",
            format!("插件贡献 `{}` 未启用或已失效", key.full_name()),
        ))
    }

    fn resolve_command(
        &self,
        key: &ContributionKey,
        _args: &str,
    ) -> Result<String, ContributionError> {
        Err(ContributionError::new(
            "PLUGIN_STALE",
            format!("插件命令 `{}` 不可用", key.full_name()),
        ))
    }

    fn read_skill(
        &self,
        key: &ContributionKey,
        _resource: Option<&str>,
    ) -> Result<String, ContributionError> {
        Err(ContributionError::new(
            "PLUGIN_STALE",
            format!("插件技能 `{}` 不可用", key.full_name()),
        ))
    }

    fn resolve_role(&self, key: &ContributionKey) -> Result<RoleProfile, ContributionError> {
        Err(ContributionError::new(
            "PLUGIN_STALE",
            format!("插件角色 `{}` 已停用，请重新选择角色", key.full_name()),
        ))
    }
}

/// 从已核验清单登记文件解析出的结构化贡献条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedEntry {
    Command {
        local_name: String,
        command: CustomSlashCommand,
    },
    Skill {
        local_name: String,
        description: String,
        body: String,
        resources: BTreeMap<String, Vec<u8>>,
    },
    Role {
        local_name: String,
        profile: RoleProfile,
    },
    Subagent {
        local_name: String,
        spec: CustomSubagentSpec,
    },
}

/// 只接收清单登记的文件 `(rel_path, bytes)`，解析为命令、Skill、角色和子代理，不触碰磁盘。
pub fn parse_entries(files: &[(String, Vec<u8>)]) -> Result<Vec<ParsedEntry>, ContributionError> {
    let mut entries = Vec::new();
    let mut skill_main: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    let mut skill_resources: BTreeMap<String, BTreeMap<String, Vec<u8>>> = BTreeMap::new();

    for (raw_path, bytes) in files {
        let rel = raw_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(ContributionError::new(
                "INVALID_PATH",
                format!("非法插件资源路径 `{raw_path}`"),
            ));
        }

        if let Some(rest) = rel.strip_prefix("commands/")
            && !rest.contains('/')
            && let Some(stem) = rest.strip_suffix(".md")
        {
            if stem.contains(':') {
                return Err(ContributionError::new(
                    "INVALID_NAME",
                    format!("命令名 `{stem}` 不能包含冒号"),
                ));
            }
            let cmd = parse_command_from_bytes(stem, bytes, "plugin")
                .map_err(|m| ContributionError::new("INVALID_COMMAND", m))?;
            entries.push(ParsedEntry::Command {
                local_name: cmd.name.clone(),
                command: cmd,
            });
            continue;
        }

        if let Some(rest) = rel.strip_prefix("skills/") {
            if let Some((skill_dir, sub_path)) = rest.split_once('/') {
                if skill_dir.is_empty() || skill_dir.contains(':') {
                    return Err(ContributionError::new(
                        "INVALID_NAME",
                        format!("技能目录名 `{skill_dir}` 不合法"),
                    ));
                }
                if sub_path == "SKILL.md" {
                    let (name, desc, body) = parse_skill_from_bytes(skill_dir, bytes)
                        .map_err(|m| ContributionError::new("INVALID_SKILL", m))?;
                    if name.contains(':') {
                        return Err(ContributionError::new(
                            "INVALID_NAME",
                            format!("技能名 `{name}` 不能包含冒号"),
                        ));
                    }
                    skill_main.insert(skill_dir.to_string(), (name, desc, body));
                } else {
                    // 提前校验附带资源大小与 UTF-8 合法性（32 KiB 上限）
                    let _ = format_plugin_skill_resource(skill_dir, sub_path, bytes)
                        .map_err(|m| ContributionError::new("INVALID_SKILL_RESOURCE", m))?;
                    skill_resources
                        .entry(skill_dir.to_string())
                        .or_default()
                        .insert(sub_path.to_string(), bytes.clone());
                }
                continue;
            }
            return Err(ContributionError::new(
                "INVALID_SKILL_PATH",
                format!("技能文件 `{rel}` 必须位于 skills/<name>/ 目录下"),
            ));
        }

        if rel == "roles.json" {
            let roles = parse_plugin_roles_from_bytes(bytes, "plugin")
                .map_err(|m| ContributionError::new("INVALID_ROLE", m))?;
            for profile in roles {
                entries.push(ParsedEntry::Role {
                    local_name: profile.name.clone(),
                    profile,
                });
            }
            continue;
        }

        if let Some(rest) = rel.strip_prefix("agents/")
            && !rest.contains('/')
            && let Some(stem) = rest.strip_suffix(".md")
        {
            if stem.contains(':') {
                return Err(ContributionError::new(
                    "INVALID_NAME",
                    format!("子代理名 `{stem}` 不能包含冒号"),
                ));
            }
            let spec = parse_plugin_subagent_from_bytes(stem, bytes, "plugin")
                .map_err(|m| ContributionError::new("INVALID_SUBAGENT", m))?;
            entries.push(ParsedEntry::Subagent {
                local_name: spec.name.clone(),
                spec,
            });
            continue;
        }

        return Err(ContributionError::new(
            "UNREGISTERED_RESOURCE",
            format!("拒绝解析未登记或不支持的贡献文件 `{rel}`"),
        ));
    }

    for (skill_dir, (name, description, body)) in skill_main {
        let resources = skill_resources.remove(&skill_dir).unwrap_or_default();
        entries.push(ParsedEntry::Skill {
            local_name: name,
            description,
            body,
            resources,
        });
    }

    if !skill_resources.is_empty() {
        return Err(ContributionError::new(
            "ORPHAN_SKILL_RESOURCE",
            "检测到缺少 SKILL.md 的孤立技能资源文件",
        ));
    }

    Ok(entries)
}

/// 名称消歧结果：标明最终命中来源（`builtin` / `project` / `user` / `plugin:<id>`）与完整名称。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedScopedName {
    pub source: String,
    pub full_name: String,
    pub plugin_key: Option<ContributionKey>,
}

/// 按统一优先级解析短名或全名：
/// - 全名 `<plugin_id>:<local>` 仅在插件快照中按全名查找（绝不回退其他层）。
/// - 短名顺序：内置保留名（不可覆盖） -> 项目 -> 用户 -> 唯一插件 -> 默认空。
pub fn resolve_scoped_name(
    kind: ContributionKind,
    query: &str,
    project_names: &[String],
    user_names: &[String],
    plugin_snapshot: &ContributionSnapshot,
) -> Option<ResolvedScopedName> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }

    // 显式全名只查插件目录
    if q.contains(':') {
        let entry = plugin_snapshot.resolve_full(kind, q)?;
        return Some(ResolvedScopedName {
            source: format!("plugin:{}", entry.key.plugin_id),
            full_name: entry.full_name.clone(),
            plugin_key: Some(entry.key.clone()),
        });
    }

    let lower = q.to_ascii_lowercase();
    let is_builtin = match kind {
        ContributionKind::Command => BUILTIN_SLASH_COMMANDS.contains(&lower.as_str()),
        ContributionKind::Role => preset_roles().iter().any(|r| r.name == lower),
        ContributionKind::Skill | ContributionKind::Subagent => false,
    };
    if is_builtin {
        return Some(ResolvedScopedName {
            source: "builtin".to_string(),
            full_name: lower,
            plugin_key: None,
        });
    }

    if project_names.iter().any(|n| n.eq_ignore_ascii_case(q)) {
        return Some(ResolvedScopedName {
            source: "project".to_string(),
            full_name: lower,
            plugin_key: None,
        });
    }

    if user_names.iter().any(|n| n.eq_ignore_ascii_case(q)) {
        return Some(ResolvedScopedName {
            source: "user".to_string(),
            full_name: lower,
            plugin_key: None,
        });
    }

    // 同名多插件冲突时 resolve_unique_short 返回 None，迫使用全名
    let entry = plugin_snapshot.resolve_unique_short(kind, &lower)?;
    Some(ResolvedScopedName {
        source: format!("plugin:{}", entry.key.plugin_id),
        full_name: entry.full_name.clone(),
        plugin_key: Some(entry.key.clone()),
    })
}
