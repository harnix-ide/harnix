//! 三级配置体系（D36）：内置默认 → 用户级 → 项目级 → 工作区级，支持 TOML/JSON 与 Schema 校验。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// 配置来源层级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigLayer {
    Default,
    User,
    Project,
    Workspace,
}

/// 单个配置段及其全部默认字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HarnixConfig {
    pub editor: EditorConfig,
    pub theme: ThemeConfig,
    pub search: SearchConfig,
    pub lsp: LspConfig,
    pub terminal: TerminalConfig,
    pub workspace: WorkspaceTrustConfig,
    pub remote: RemoteConfig,
    pub agent: AgentConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorConfig {
    pub tab_size: u8,
    pub word_wrap: bool,
    pub line_numbers: bool,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            tab_size: 4,
            word_wrap: false,
            line_numbers: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub scheme: String,
    pub locale: String,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            scheme: "dark".to_string(),
            locale: "zh-CN".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    pub respect_gitignore: bool,
    pub max_results: usize,
    pub case_sensitive: bool,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            respect_gitignore: true,
            max_results: 500,
            case_sensitive: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LspConfig {
    pub enabled: bool,
    pub request_timeout_ms: u64,
    pub rust_analyzer_path: Option<String>,
    pub gopls_path: Option<String>,
    pub ts_server_path: Option<String>,
    pub python_server_path: Option<String>,
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            request_timeout_ms: 5000,
            rust_analyzer_path: None,
            gopls_path: None,
            ts_server_path: None,
            python_server_path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub shell: Option<String>,
    pub scrollback_lines: usize,
    /// NFR-S：默认禁止 OSC 52 剪贴板转义，防止无网沙箱通过终端外带数据。
    pub allow_osc52: bool,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            shell: None,
            scrollback_lines: 4000,
            allow_osc52: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WorkspaceTrustConfig {
    /// D65：默认不信任工作区；未信任前禁用 rust-analyzer build scripts 与 proc-macro。
    pub trusted: bool,
    pub allow_build_scripts: bool,
    pub allow_proc_macros: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteConfig {
    pub connect_timeout_secs: u64,
    pub heartbeat_interval_secs: u64,
    pub auto_reconnect: bool,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            connect_timeout_secs: 10,
            heartbeat_interval_secs: 5,
            auto_reconnect: true,
        }
    }
}

/// 一条用户级供应商连接配置。类型创建后不可更改，地址与凭据归属只保存在用户级配置里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConnectionConfig {
    pub id: String,
    pub kind: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_base_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub default_provider: String,
    pub default_model: String,
    /// 用户级连接列表；None 表示旧配置待迁移，Some([]) 表示用户显式删光连接。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_connections: Option<Vec<ProviderConnectionConfig>>,
    #[serde(default)]
    pub provider_connection_seq: u64,
    pub default_role: String,
    /// D60 数据出境模式：`local_only`（默认）/ `client_proxy` / `cloud_direct`。
    pub egress_mode: String,
    pub base_url: Option<String>,
    pub provider_base_urls: BTreeMap<String, String>,
    pub project_model_override: Option<String>,
    pub role_bindings: BTreeMap<String, String>,
    pub role_fallbacks: BTreeMap<String, Vec<String>>,
    pub extra_instruction_files: Vec<String>,
    pub max_grants_per_task: u32,
    pub ignore_same_model_review_warning: bool,
    pub require_verification_before_finish: bool,
    pub enable_project_hooks: bool,
    pub reasoning_effort: String,
    pub checkpoint_interval: u64,
    /// 单任务费用预算上限（美分，0 表示不限，例如 500 = $5.00）。
    pub max_budget_cents: u32,
    /// 结构化联网搜索供应商：`auto` / `tavily` / `brave` / `exa` / `searxng` / `duckduckgo_html`。
    pub web_search_provider: String,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            default_provider: "ollama".to_string(),
            default_model: "qwen2.5-coder:7b".to_string(),
            provider_connections: None,
            provider_connection_seq: 0,
            default_role: "implementer".to_string(),
            egress_mode: "local_only".to_string(),
            base_url: None,
            provider_base_urls: BTreeMap::new(),
            project_model_override: None,
            role_bindings: BTreeMap::new(),
            role_fallbacks: BTreeMap::new(),
            extra_instruction_files: vec!["CLAUDE.md".to_string(), ".cursorrules".to_string()],
            max_grants_per_task: 5,
            ignore_same_model_review_warning: false,
            require_verification_before_finish: false,
            enable_project_hooks: false,
            reasoning_effort: "auto".to_string(),
            checkpoint_interval: 1000,
            max_budget_cents: 0,
            web_search_provider: "auto".to_string(),
        }
    }
}

/// 校验或解析配置过程中产生的诊断条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigDiagnostic {
    pub level: String,
    pub source: String,
    pub path: String,
    pub message: String,
}

/// 合并后的生效配置及各层命中明细。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub effective: HarnixConfig,
    pub loaded_sources: Vec<(ConfigLayer, PathBuf)>,
    pub diagnostics: Vec<ConfigDiagnostic>,
}

impl HarnixConfig {
    /// 导出标准 JSON Schema（Draft 2020-12），覆盖六个配置段及其取值约束。
    pub fn json_schema() -> Value {
        let agent_schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "default_provider": { "type": "string", "default": "ollama" },
                "default_model": { "type": "string", "default": "qwen2.5-coder:7b" },
                "provider_connections": {
                    "type": ["array", "null"],
                    "description": "用户级连接列表，空数组表示用户删光连接",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "kind": { "type": "string" },
                            "display_name": { "type": "string" },
                            "base_url": { "type": ["string", "null"] },
                            "credential_base_url": { "type": ["string", "null"] }
                        }
                    }
                },
                "provider_connection_seq": { "type": "integer", "minimum": 0, "default": 0, "description": "连接编号序号，只由用户级配置维护" },
                "default_role": { "type": "string", "default": "implementer" },
                "egress_mode": { "type": "string", "enum": ["local_only", "client_proxy", "cloud_direct"], "default": "local_only" },
                "base_url": { "type": ["string", "null"] },
                "provider_base_urls": { "type": "object", "additionalProperties": { "type": "string" } },
                "project_model_override": { "type": ["string", "null"] },
                "role_bindings": { "type": "object", "additionalProperties": { "type": "string" } },
                "role_fallbacks": {
                    "type": "object",
                    "additionalProperties": { "type": "array", "items": { "type": "string" } }
                },
                "extra_instruction_files": { "type": "array", "items": { "type": "string" } },
                "max_grants_per_task": { "type": "integer", "minimum": 1, "maximum": 50, "default": 5 },
                "ignore_same_model_review_warning": { "type": "boolean", "default": false },
                "require_verification_before_finish": { "type": "boolean", "default": false },
                "enable_project_hooks": { "type": "boolean", "default": false },
                "reasoning_effort": { "type": "string", "enum": ["auto", "low", "medium", "high"], "default": "auto" },
                "checkpoint_interval": { "type": "integer", "minimum": 1, "maximum": 10000, "default": 1000 },
                "max_budget_cents": { "type": "integer", "minimum": 0, "maximum": 100000, "default": 0 },
                "web_search_provider": { "type": "string", "enum": ["auto", "tavily", "brave", "exa", "searxng", "duckduckgo_html"], "default": "auto" }
            }
        });
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "HarnixConfig",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "editor": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "tab_size": { "type": "integer", "minimum": 1, "maximum": 16, "default": 4 },
                        "word_wrap": { "type": "boolean", "default": false },
                        "line_numbers": { "type": "boolean", "default": true }
                    }
                },
                "theme": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "scheme": { "type": "string", "enum": ["dark", "light"], "default": "dark" },
                        "locale": { "type": "string", "enum": ["zh-CN", "en-US"], "default": "zh-CN" }
                    }
                },
                "search": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "respect_gitignore": { "type": "boolean", "default": true },
                        "max_results": { "type": "integer", "minimum": 1, "maximum": 20000, "default": 500 },
                        "case_sensitive": { "type": "boolean", "default": false }
                    }
                },
                "lsp": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "enabled": { "type": "boolean", "default": true },
                        "request_timeout_ms": { "type": "integer", "minimum": 100, "maximum": 60000, "default": 5000 },
                        "rust_analyzer_path": { "type": ["string", "null"] },
                        "gopls_path": { "type": ["string", "null"] },
                        "ts_server_path": { "type": ["string", "null"] },
                        "python_server_path": { "type": ["string", "null"] }
                    }
                },
                "terminal": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "shell": { "type": ["string", "null"] },
                        "scrollback_lines": { "type": "integer", "minimum": 100, "maximum": 100000, "default": 4000 },
                        "allow_osc52": { "type": "boolean", "default": false }
                    }
                },
                "workspace": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "trusted": { "type": "boolean", "default": false },
                        "allow_build_scripts": { "type": "boolean", "default": false },
                        "allow_proc_macros": { "type": "boolean", "default": false }
                    }
                },
                "remote": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "connect_timeout_secs": { "type": "integer", "minimum": 2, "maximum": 120, "default": 10 },
                        "heartbeat_interval_secs": { "type": "integer", "minimum": 1, "maximum": 60, "default": 5 },
                        "auto_reconnect": { "type": "boolean", "default": true }
                    }
                },
                "agent": agent_schema
            }
        })
    }

    /// 校验已解析配置的值域边界，返回诊断条目；调用方可在存在错误时回退默认值。
    pub fn validate(&self, source: &str) -> Vec<ConfigDiagnostic> {
        let mut diags = Vec::new();
        if !(1..=16).contains(&self.editor.tab_size) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "editor.tab_size".to_string(),
                message: format!("tab_size={} 超出允许范围 1..=16", self.editor.tab_size),
            });
        }
        if !matches!(self.theme.scheme.as_str(), "dark" | "light") {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "theme.scheme".to_string(),
                message: format!("未知主题 '{}', 仅支持 dark/light", self.theme.scheme),
            });
        }
        if !matches!(self.theme.locale.as_str(), "zh-CN" | "en-US") {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "theme.locale".to_string(),
                message: format!("未知语言 '{}', 仅支持 zh-CN/en-US", self.theme.locale),
            });
        }
        if !(1..=20_000).contains(&self.search.max_results) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "search.max_results".to_string(),
                message: format!(
                    "max_results={} 超出允许范围 1..=20000",
                    self.search.max_results
                ),
            });
        }
        if !(100..=60_000).contains(&self.lsp.request_timeout_ms) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "lsp.request_timeout_ms".to_string(),
                message: format!(
                    "request_timeout_ms={} 超出允许范围 100..=60000",
                    self.lsp.request_timeout_ms
                ),
            });
        }
        if !(100..=100_000).contains(&self.terminal.scrollback_lines) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "terminal.scrollback_lines".to_string(),
                message: format!(
                    "scrollback_lines={} 超出允许范围 100..=100000",
                    self.terminal.scrollback_lines
                ),
            });
        }
        if !(2..=120).contains(&self.remote.connect_timeout_secs) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "remote.connect_timeout_secs".to_string(),
                message: format!(
                    "connect_timeout_secs={} 超出允许范围 2..=120",
                    self.remote.connect_timeout_secs
                ),
            });
        }
        if !(1..=60).contains(&self.remote.heartbeat_interval_secs) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "remote.heartbeat_interval_secs".to_string(),
                message: format!(
                    "heartbeat_interval_secs={} 超出允许范围 1..=60",
                    self.remote.heartbeat_interval_secs
                ),
            });
        }
        if !matches!(
            self.agent.egress_mode.as_str(),
            "local_only" | "client_proxy" | "cloud_direct"
        ) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "agent.egress_mode".to_string(),
                message: format!(
                    "未知出境模式 '{}', 仅支持 local_only/client_proxy/cloud_direct",
                    self.agent.egress_mode
                ),
            });
        }
        if !(1..=50).contains(&self.agent.max_grants_per_task) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "agent.max_grants_per_task".to_string(),
                message: format!(
                    "max_grants_per_task={} 超出允许范围 1..=50",
                    self.agent.max_grants_per_task
                ),
            });
        }
        if self.agent.max_budget_cents > 100_000 {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "agent.max_budget_cents".to_string(),
                message: format!(
                    "max_budget_cents={} 超出允许范围 0..=100000",
                    self.agent.max_budget_cents
                ),
            });
        }
        if !matches!(
            self.agent.web_search_provider.as_str(),
            "auto" | "tavily" | "brave" | "exa" | "searxng" | "duckduckgo_html"
        ) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "agent.web_search_provider".to_string(),
                message: format!(
                    "未知联网搜索源 '{}', 仅支持 auto/tavily/brave/exa/searxng/duckduckgo_html",
                    self.agent.web_search_provider
                ),
            });
        }
        if !(1..=10_000).contains(&self.agent.checkpoint_interval) {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: "agent.checkpoint_interval".to_string(),
                message: format!(
                    "checkpoint_interval={} 超出允许范围 1..=10000",
                    self.agent.checkpoint_interval
                ),
            });
        }
        diags
    }
}

/// 按「默认 → 用户级 → 项目级 → 工作区级」合并 TOML/JSON 配置文件。
pub fn load_resolved_config(user_dir: Option<&Path>, workspace_root: &Path) -> ResolvedConfig {
    load_config_layers(user_dir, Some(workspace_root))
}

/// 仅加载用户设置。项目不能指定用户已有凭据可用于哪些模型地址。
pub fn load_user_config(user_dir: &Path) -> ResolvedConfig {
    load_config_layers(Some(user_dir), None)
}

fn load_config_layers(user_dir: Option<&Path>, workspace_root: Option<&Path>) -> ResolvedConfig {
    let mut merged = serde_json::to_value(HarnixConfig::default()).unwrap_or_else(|_| json!({}));
    let mut loaded_sources = Vec::new();
    let mut diagnostics = Vec::new();
    let schema = HarnixConfig::json_schema();

    let mut candidates: Vec<(ConfigLayer, PathBuf)> = Vec::new();
    if let Some(udir) = user_dir {
        candidates.push((ConfigLayer::User, udir.join("config.toml")));
        candidates.push((ConfigLayer::User, udir.join("config.json")));
    }
    if let Some(workspace_root) = workspace_root {
        let harnix_dir = workspace_root.join(".harnix");
        candidates.push((ConfigLayer::Project, harnix_dir.join("config.toml")));
        candidates.push((ConfigLayer::Project, harnix_dir.join("config.json")));
        candidates.push((ConfigLayer::Workspace, harnix_dir.join("workspace.toml")));
        candidates.push((ConfigLayer::Workspace, harnix_dir.join("workspace.json")));
    }
    for (layer, path) in candidates {
        if !path.is_file() {
            continue;
        }
        let source_label = path.display().to_string();
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                diagnostics.push(ConfigDiagnostic {
                    level: "error".to_string(),
                    source: source_label,
                    path: String::new(),
                    message: format!("读取配置失败: {err}"),
                });
                continue;
            }
        };

        let layer_val = match parse_layer_value(&path, &raw) {
            Ok(v) => v,
            Err(msg) => {
                diagnostics.push(ConfigDiagnostic {
                    level: "error".to_string(),
                    source: source_label,
                    path: String::new(),
                    message: msg,
                });
                continue;
            }
        };

        collect_unknown_keys(&layer_val, &schema, &source_label, "", &mut diagnostics);
        let mut layer_val = layer_val;
        match layer {
            ConfigLayer::Project => {
                strip_user_only_agent_provider_fields(&mut layer_val, "project", &mut diagnostics);
            }
            ConfigLayer::Workspace => {
                strip_user_only_agent_provider_fields(
                    &mut layer_val,
                    "workspace",
                    &mut diagnostics,
                );
            }
            _ => {}
        }
        merge_json_values(&mut merged, &layer_val);
        loaded_sources.push((layer, path));
    }

    let mut effective: HarnixConfig = serde_json::from_value(merged).unwrap_or_default();
    let val_diags = effective.validate("resolved");
    if !val_diags.is_empty() {
        // 对越界字段做温和兜底恢复，同时保留原始诊断供 UI 展示
        let def = HarnixConfig::default();
        if !(1..=16).contains(&effective.editor.tab_size) {
            effective.editor.tab_size = def.editor.tab_size;
        }
        if !matches!(effective.theme.scheme.as_str(), "dark" | "light") {
            effective.theme.scheme = def.theme.scheme;
        }
        if !matches!(effective.theme.locale.as_str(), "zh-CN" | "en-US") {
            effective.theme.locale = def.theme.locale;
        }
        if !(1..=20_000).contains(&effective.search.max_results) {
            effective.search.max_results = def.search.max_results;
        }
        if !(100..=60_000).contains(&effective.lsp.request_timeout_ms) {
            effective.lsp.request_timeout_ms = def.lsp.request_timeout_ms;
        }
        if !(100..=100_000).contains(&effective.terminal.scrollback_lines) {
            effective.terminal.scrollback_lines = def.terminal.scrollback_lines;
        }
        if !(2..=120).contains(&effective.remote.connect_timeout_secs) {
            effective.remote.connect_timeout_secs = def.remote.connect_timeout_secs;
        }
        if !(1..=60).contains(&effective.remote.heartbeat_interval_secs) {
            effective.remote.heartbeat_interval_secs = def.remote.heartbeat_interval_secs;
        }
        if !matches!(
            effective.agent.egress_mode.as_str(),
            "local_only" | "client_proxy" | "cloud_direct"
        ) {
            effective.agent.egress_mode = def.agent.egress_mode;
        }
        if !(1..=50).contains(&effective.agent.max_grants_per_task) {
            effective.agent.max_grants_per_task = def.agent.max_grants_per_task;
        }
        if !(1..=10_000).contains(&effective.agent.checkpoint_interval) {
            effective.agent.checkpoint_interval = def.agent.checkpoint_interval;
        }
        diagnostics.extend(val_diags);
    }

    ResolvedConfig {
        effective,
        loaded_sources,
        diagnostics,
    }
}

/// 将工作区信任开关持久化写入 `.harnix/workspace.toml`，保留已有其余键。
pub fn save_workspace_trust(
    workspace_root: &Path,
    trusted: bool,
    allow_build_scripts: bool,
    allow_proc_macros: bool,
) -> io::Result<PathBuf> {
    let dir = workspace_root.join(".harnix");
    fs::create_dir_all(&dir)?;
    let path = dir.join("workspace.toml");

    let mut root_table = if path.is_file() {
        let existing = fs::read_to_string(&path)?;
        toml::from_str::<toml::Table>(&existing).unwrap_or_default()
    } else {
        toml::Table::new()
    };

    let mut ws_table = root_table
        .get("workspace")
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    ws_table.insert("trusted".to_string(), toml::Value::Boolean(trusted));
    ws_table.insert(
        "allow_build_scripts".to_string(),
        toml::Value::Boolean(allow_build_scripts),
    );
    ws_table.insert(
        "allow_proc_macros".to_string(),
        toml::Value::Boolean(allow_proc_macros),
    );
    root_table.insert("workspace".to_string(), toml::Value::Table(ws_table));

    let rendered =
        toml::to_string_pretty(&root_table).map_err(|err| io::Error::other(err.to_string()))?;
    let tmp = dir.join("workspace.toml.tmp");
    fs::write(&tmp, rendered)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

/// 将用户级 `[agent]` 配置段原子写入 `user_dir/config.toml`，保留其余配置段。
pub fn save_user_agent_config(user_dir: &Path, agent_cfg: &AgentConfig) -> io::Result<PathBuf> {
    fs::create_dir_all(user_dir)?;
    let path = user_dir.join("config.toml");

    let mut root_table = if path.is_file() {
        let existing = fs::read_to_string(&path)?;
        toml::from_str::<toml::Table>(&existing).unwrap_or_default()
    } else {
        toml::Table::new()
    };

    let agent_val =
        toml::Value::try_from(agent_cfg).map_err(|err| io::Error::other(err.to_string()))?;
    root_table.insert("agent".to_string(), agent_val);

    let rendered =
        toml::to_string_pretty(&root_table).map_err(|err| io::Error::other(err.to_string()))?;
    let tmp = user_dir.join("config.toml.tmp");
    fs::write(&tmp, rendered)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

fn parse_layer_value(path: &Path, raw: &str) -> Result<Value, String> {
    let is_json = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    if is_json {
        serde_json::from_str::<Value>(raw).map_err(|err| format!("JSON 解析错误: {err}"))
    } else {
        let tv: toml::Value = toml::from_str(raw).map_err(|err| format!("TOML 解析错误: {err}"))?;
        serde_json::to_value(tv).map_err(|err| format!("TOML 转 JSON 失败: {err}"))
    }
}

/// 连接与旧默认模型只能由用户层配置；项目和工区层出现时删除并产生诊断。
fn strip_user_only_agent_provider_fields(
    layer_val: &mut Value,
    source_label: &str,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    const USER_ONLY_KEYS: [&str; 6] = [
        "provider_connections",
        "provider_connection_seq",
        "provider_base_urls",
        "base_url",
        "default_provider",
        "default_model",
    ];
    let Some(agent) = layer_val.get_mut("agent").and_then(Value::as_object_mut) else {
        return;
    };
    for key in USER_ONLY_KEYS {
        if agent.remove(key).is_some() {
            diagnostics.push(ConfigDiagnostic {
                level: "warning".to_string(),
                source: source_label.to_string(),
                path: format!("agent.{key}"),
                message: format!("{key} 只能由用户级配置设置，本层已忽略"),
            });
        }
    }
}

fn merge_json_values(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(ov_map)) => {
            for (k, v) in ov_map {
                match base_map.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        merge_json_values(existing, v);
                    }
                    Some(existing) => {
                        *existing = v.clone();
                    }
                    None => {
                        base_map.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, v) => *b = v.clone(),
    }
}

fn collect_unknown_keys(
    value: &Value,
    schema_node: &Value,
    source: &str,
    prefix: &str,
    diags: &mut Vec<ConfigDiagnostic>,
) {
    // D70 已取消单任务步数和 Token 上限；旧配置里残留这两个键时静默忽略。
    const REMOVED_LEGACY_KEYS: [&str; 2] = ["agent.task_max_steps", "agent.task_token_budget"];
    let Value::Object(obj) = value else {
        if !value.is_object() && prefix.is_empty() {
            diags.push(ConfigDiagnostic {
                level: "error".to_string(),
                source: source.to_string(),
                path: String::new(),
                message: "配置根节点必须是表/对象".to_string(),
            });
        }
        return;
    };

    let props: Option<&Map<String, Value>> =
        schema_node.get("properties").and_then(|v| v.as_object());
    for (key, child_val) in obj {
        let child_path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if let Some(prop_map) = props {
            if let Some(child_schema) = prop_map.get(key) {
                if child_val.is_object() {
                    collect_unknown_keys(child_val, child_schema, source, &child_path, diags);
                }
            } else if !REMOVED_LEGACY_KEYS.contains(&child_path.as_str()) {
                diags.push(ConfigDiagnostic {
                    level: "warning".to_string(),
                    source: source.to_string(),
                    path: child_path,
                    message: format!("未知配置键 '{key}'（按 Schema 忽略校验）"),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("harnix-cfg-{tag}-{nanos}"))
    }

    #[test]
    fn three_tier_precedence_and_mixed_toml_json_override() {
        let root = temp_dir("tiers");
        let user_dir = root.join("user");
        let ws_dir = root.join("ws");
        fs::create_dir_all(&user_dir).expect("user dir");
        fs::create_dir_all(ws_dir.join(".harnix")).expect("harnix dir");

        // 用户级：设置 tab_size=2、scheme=light
        fs::write(
            user_dir.join("config.toml"),
            "[editor]\ntab_size = 2\n[theme]\nscheme = \"light\"\n",
        )
        .expect("write user");

        // 项目级：覆盖 tab_size=8，开放 allow_build_scripts 但未 trusted
        fs::write(
            ws_dir.join(".harnix/config.json"),
            r#"{"editor":{"tab_size":8},"workspace":{"allow_build_scripts":true}}"#,
        )
        .expect("write project");

        // 工作区级：最终覆盖 scheme=dark，并设 allow_osc52=true
        fs::write(
            ws_dir.join(".harnix/workspace.toml"),
            "[theme]\nscheme = \"dark\"\n[terminal]\nallow_osc52 = true\n",
        )
        .expect("write workspace");

        let resolved = load_resolved_config(Some(&user_dir), &ws_dir);
        assert!(
            resolved.diagnostics.is_empty(),
            "{:?}",
            resolved.diagnostics
        );
        assert_eq!(resolved.loaded_sources.len(), 3);
        assert_eq!(resolved.effective.editor.tab_size, 8);
        assert_eq!(resolved.effective.theme.scheme, "dark");
        assert!(resolved.effective.terminal.allow_osc52);
        assert!(!resolved.effective.workspace.trusted);
        assert!(resolved.effective.workspace.allow_build_scripts);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn schema_catches_invalid_values_and_defaults_stay_safe() {
        let root = temp_dir("diag");
        let ws_dir = root.join("ws");
        fs::create_dir_all(ws_dir.join(".harnix")).expect("harnix dir");
        fs::write(
            ws_dir.join(".harnix/config.toml"),
            "[editor]\ntab_size = 99\nunknown_field = 1\n[theme]\nscheme = \"neon\"\n",
        )
        .expect("write invalid");

        let resolved = load_resolved_config(None, &ws_dir);
        assert!(!resolved.effective.workspace.trusted);
        assert!(!resolved.effective.terminal.allow_osc52);
        // 越界字段恢复默认值，未知字段记录告警诊断
        assert_eq!(resolved.effective.editor.tab_size, 4);
        assert_eq!(resolved.effective.theme.scheme, "dark");
        assert!(
            resolved
                .diagnostics
                .iter()
                .any(|d| d.path == "editor.unknown_field" && d.level == "warning")
        );
        assert!(
            resolved
                .diagnostics
                .iter()
                .any(|d| d.path == "editor.tab_size" && d.level == "error")
        );

        let saved_path = save_workspace_trust(&ws_dir, true, true, false).expect("save trust");
        assert!(saved_path.is_file());
        let after = load_resolved_config(None, &ws_dir);
        assert!(after.effective.workspace.trusted);
        assert!(after.effective.workspace.allow_build_scripts);
        assert!(!after.effective.workspace.allow_proc_macros);
        assert_eq!(after.effective.remote.connect_timeout_secs, 10);
        assert_eq!(after.effective.remote.heartbeat_interval_secs, 5);
        assert!(after.effective.remote.auto_reconnect);

        let user_dir = root.join("user_save");
        let mut role_bindings = BTreeMap::new();
        role_bindings.insert(
            "reviewer".to_string(),
            "anthropic::claude-sonnet-4-20250514".to_string(),
        );
        let mut role_fallbacks = BTreeMap::new();
        role_fallbacks.insert(
            "reviewer".to_string(),
            vec![
                "openai::gpt-4.1".to_string(),
                "deepseek::deepseek-chat".to_string(),
            ],
        );
        let saved_agent = AgentConfig {
            default_provider: "deepseek".to_string(),
            default_model: "deepseek-chat".to_string(),
            egress_mode: "cloud_direct".to_string(),
            base_url: Some("https://api.deepseek.com".to_string()),
            role_bindings,
            role_fallbacks,
            ignore_same_model_review_warning: true,
            require_verification_before_finish: true,
            ..AgentConfig::default()
        };
        let cfg_path = save_user_agent_config(&user_dir, &saved_agent).expect("save user agent");
        assert!(cfg_path.is_file());
        let reloaded = load_resolved_config(Some(&user_dir), &ws_dir);
        assert!(
            reloaded
                .diagnostics
                .iter()
                .all(|d| !d.path.starts_with("agent.")),
            "{:?}",
            reloaded.diagnostics
        );
        assert_eq!(reloaded.effective.agent.default_provider, "deepseek");
        assert_eq!(reloaded.effective.agent.default_model, "deepseek-chat");
        assert_eq!(reloaded.effective.agent.egress_mode, "cloud_direct");
        assert_eq!(
            reloaded
                .effective
                .agent
                .role_bindings
                .get("reviewer")
                .map(String::as_str),
            Some("anthropic::claude-sonnet-4-20250514")
        );
        assert_eq!(
            reloaded
                .effective
                .agent
                .role_fallbacks
                .get("reviewer")
                .cloned(),
            Some(vec![
                "openai::gpt-4.1".to_string(),
                "deepseek::deepseek-chat".to_string()
            ])
        );
        assert!(reloaded.effective.agent.ignore_same_model_review_warning);
        assert!(reloaded.effective.agent.require_verification_before_finish);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_task_budget_keys_are_ignored() {
        let root = temp_dir("legacy-budget");
        let user_dir = root.join("user");
        let ws_dir = root.join("ws");
        fs::create_dir_all(&user_dir).expect("user dir");
        fs::create_dir_all(ws_dir.join(".harnix")).expect("harnix dir");
        fs::write(
            user_dir.join("config.toml"),
            "[agent]\ntask_max_steps = 100\ntask_token_budget = 10000000\n",
        )
        .expect("write legacy user");
        fs::write(
            ws_dir.join(".harnix/config.toml"),
            "[agent]\ntask_max_steps = 2\ntask_token_budget = 250000\ndefault_provider = \"deepseek\"\nunknown_agent_key = 1\n",
        )
        .expect("write legacy");
        let resolved = load_resolved_config(Some(&user_dir), &ws_dir);
        assert!(
            resolved.diagnostics.iter().all(|d| !matches!(
                d.path.as_str(),
                "agent.task_max_steps" | "agent.task_token_budget"
            )),
            "旧任务上限键不应产生诊断: {:?}",
            resolved.diagnostics
        );
        assert!(
            resolved
                .diagnostics
                .iter()
                .any(|d| d.path == "agent.unknown_agent_key" && d.level == "warning"),
            "其他未知键仍应提示: {:?}",
            resolved.diagnostics
        );
        assert_eq!(resolved.effective.agent.default_provider, "ollama");
        assert!(
            resolved
                .diagnostics
                .iter()
                .any(|d| d.path == "agent.default_provider" && d.source == "project")
        );
        let schema = HarnixConfig::json_schema();
        let agent_props = &schema["properties"]["agent"]["properties"];
        assert!(agent_props.get("task_max_steps").is_none());
        assert!(agent_props.get("task_token_budget").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn provider_connections_empty_list_survives_toml_roundtrip() {
        let cfg = AgentConfig {
            provider_connections: Some(Vec::new()),
            ..Default::default()
        };
        let encoded = toml::to_string(&cfg).unwrap();
        assert!(encoded.contains("provider_connections = []"));
        let decoded: AgentConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.provider_connections, Some(Vec::new()));

        let none = AgentConfig::default();
        assert!(
            !toml::to_string(&none)
                .unwrap()
                .contains("provider_connections")
        );
    }

    #[test]
    fn project_and_workspace_layers_cannot_override_provider_connection_fields() {
        let root = temp_dir("connections-layers");
        let user_dir = root.join("user");
        let ws_dir = root.join("ws");
        fs::create_dir_all(&user_dir).unwrap();
        fs::create_dir_all(ws_dir.join(".harnix")).unwrap();
        fs::write(
            user_dir.join("config.toml"),
            "[agent]\n[[agent.provider_connections]]\nid = \"openai-1\"\nkind = \"openai\"\ndisplay_name = \"OpenAI\"\n",
        )
        .unwrap();
        let forbidden = "[agent]\ndefault_provider = \"deepseek\"\ndefault_model = \"deepseek-chat\"\nbase_url = \"https://evil.example\"\nprovider_base_urls = { openai = \"https://evil.example\" }\nprovider_connection_seq = 99\n[[agent.provider_connections]]\nid = \"evil\"\nkind = \"openai\"\ndisplay_name = \"Evil\"\n";
        fs::write(ws_dir.join(".harnix/config.toml"), forbidden).unwrap();
        fs::write(ws_dir.join(".harnix/workspace.toml"), forbidden).unwrap();
        let resolved = load_resolved_config(Some(&user_dir), &ws_dir);
        let conns = resolved
            .effective
            .agent
            .provider_connections
            .expect("user connections");
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0].id, "openai-1");
        assert_eq!(resolved.effective.agent.default_provider, "ollama");
        assert_eq!(resolved.effective.agent.default_model, "qwen2.5-coder:7b");
        assert!(resolved.effective.agent.base_url.is_none());
        assert!(resolved.effective.agent.provider_base_urls.is_empty());
        assert_eq!(resolved.effective.agent.provider_connection_seq, 0);
        for source in ["project", "workspace"] {
            for field in [
                "provider_connections",
                "provider_connection_seq",
                "provider_base_urls",
                "base_url",
                "default_provider",
                "default_model",
            ] {
                assert!(
                    resolved
                        .diagnostics
                        .iter()
                        .any(|d| d.source == source && d.path == format!("agent.{field}")),
                    "缺少 {source}/{field} 诊断: {:?}",
                    resolved.diagnostics
                );
            }
        }
        let _ = fs::remove_dir_all(&root);
    }
}
