//! 外部 MCP（Model Context Protocol）完整协议托管：
//! - 双传输：沙箱化 `stdio`（双向 JSON-RPC 2.0）与受控 `Streamable HTTP / SSE`；
//! - 原语：`tools`、`resources`、`resources/templates`、`prompts`、`roots/list`、`sampling/createMessage`、`logging` 与 `list_changed` 通知；
//! - 分页：支持 `nextCursor` 自动分页（上限 20 页）；
//! - 安全：来源指纹锁定（D46 / FR-F31）、人工显式授信、能力门禁、D60 出境校验、SSRF 防护与故障熔断。

mod plugin;
use crate::contributions::ContributionSource;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use url::Url;

use crate::crypto::sha256_hex;
use crate::permissions::now_unix_ms;
use crate::provider::{DataEgressMode, ToolSpec, check_egress_allowed};
use crate::runtime::BoxFuture;
use crate::sandbox::{DegradePolicy, SandboxPolicy, build_scrubbed_env};
use crate::web::is_forbidden_ip;

const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MIN_TIMEOUT_MS: u64 = 1_000;
const MAX_TIMEOUT_MS: u64 = 120_000;
const CIRCUIT_BREAKER_THRESHOLD: u32 = 3;
const MAX_LIST_PAGES: usize = 20;
const MAX_RESOURCE_BYTES: usize = 512 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_SAMPLING_PER_REQUEST: usize = 2;
const MAX_RECENT_LOGS: usize = 20;

fn default_true() -> bool {
    true
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

fn default_transport() -> String {
    "stdio".to_string()
}

fn clamp_timeout_ms(raw: u64) -> u64 {
    if raw == 0 {
        DEFAULT_TIMEOUT_MS
    } else {
        raw.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)
    }
}

/// 归一化传输协议名（`"stdio"` 或 `"http"`）。
pub fn normalize_transport(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "http" | "sse" | "streamable-http" | "streamable_http" => "http",
        _ => "stdio",
    }
}

/// 单个 MCP 工具描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    pub namespaced_name: String,
    pub description: String,
    pub input_schema_json: String,
}

/// 单个 MCP 资源描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceInfo {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub mime_type: String,
}

/// 单个 MCP 资源模板描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceTemplateInfo {
    pub uri_template: String,
    pub name: String,
    pub description: String,
    pub mime_type: String,
}

/// 单个 MCP 提示词模板参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPromptArgInfo {
    pub name: String,
    pub description: String,
    pub required: bool,
}

/// 单个 MCP 提示词模板描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPromptInfo {
    pub name: String,
    pub description: String,
    pub arguments: Vec<McpPromptArgInfo>,
}

/// 服务端通过 `sampling/createMessage` 发起的采样请求。
#[derive(Debug, Clone)]
pub struct McpSamplingRequest {
    pub server_name: String,
    pub messages: Vec<Value>,
    pub system_prompt: Option<String>,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
}

/// 注入给 `McpManager` 的采样回调：返回 `(model_name, response_text)`。
pub type McpSamplingHandler = Arc<
    dyn Fn(McpSamplingRequest) -> BoxFuture<'static, Result<(String, String), String>>
        + Send
        + Sync,
>;

/// MCP 配置文件中的单个服务条目（兼容主流 `mcpServers` JSON 约定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerEntry {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_transport")]
    pub transport: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

/// 磁盘 `mcp.json` 文件结构。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpFileSchema {
    #[serde(rename = "mcpServers", default)]
    pub mcp_servers: BTreeMap<String, McpServerEntry>,
}

/// 规范化后的 MCP 服务配置（含来源层级）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub scope: String,
    #[serde(default = "default_transport")]
    pub transport: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            scope: "project".to_string(),
            transport: "stdio".to_string(),
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            url: String::new(),
            headers: BTreeMap::new(),
            capabilities: Vec::new(),
            allow_network: false,
            enabled: true,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

impl McpServerConfig {
    pub fn normalized_scope(scope: &str) -> &'static str {
        match scope.trim().to_ascii_lowercase().as_str() {
            "user" => "user",
            _ => "project",
        }
    }

    pub fn normalized_transport(&self) -> &'static str {
        normalize_transport(&self.transport)
    }

    pub fn command_preview(&self) -> String {
        if self.normalized_transport() == "http" {
            self.url.clone()
        } else if self.args.is_empty() {
            self.command.clone()
        } else {
            format!("{} {}", self.command, self.args.join(" "))
        }
    }
}

/// 信任锁文件条目（D46 / FR-F31，存储于 `<state_dir>/mcp_trust.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTrustRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_enabled: Option<bool>,
    pub fingerprint: String,
    pub trusted: bool,
    pub trusted_at_ms: u64,
    pub command_preview: String,
    pub capabilities: Vec<String>,
}

/// 对外暴露的 MCP 服务运行状态快照（不含任何 `env` 或 `headers` 明文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSnapshot {
    pub name: String,
    pub scope: String,
    pub transport: String,
    pub url: String,
    pub header_keys: Vec<String>,
    pub command_preview: String,
    pub env_keys: Vec<String>,
    pub capabilities: Vec<String>,
    pub allow_network: bool,
    pub enabled: bool,
    pub trusted: bool,
    pub status: String,
    pub fingerprint: String,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub tools: Vec<McpToolInfo>,
    pub resources: Vec<McpResourceInfo>,
    pub resource_templates: Vec<McpResourceTemplateInfo>,
    pub prompts: Vec<McpPromptInfo>,
    pub recent_logs: Vec<String>,
}

#[derive(Debug, Clone)]
struct McpDiscoveredTool {
    name: String,
    namespaced_name: String,
    description: String,
    input_schema: Value,
}

#[derive(Default)]
struct McpSharedState {
    tools_dirty: AtomicBool,
    resources_dirty: AtomicBool,
    prompts_dirty: AtomicBool,
    recent_logs: std::sync::Mutex<VecDeque<String>>,
}

impl McpSharedState {
    fn push_log(&self, line: String) {
        let mut q = self.recent_logs.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= MAX_RECENT_LOGS {
            q.pop_front();
        }
        q.push_back(line);
    }

    fn logs_snapshot(&self) -> Vec<String> {
        self.recent_logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

/// 计算 MCP 服务的来源完整性指纹（传输方式、地址/命令、参数、环境、请求头、能力、网络声明与本地脚本/二进制哈希）。
pub fn compute_server_fingerprint(cfg: &McpServerConfig, workspace_root: &Path) -> String {
    let transport = cfg.normalized_transport();
    let binary_sha256 = if transport == "stdio" {
        let command_path = Path::new(&cfg.command);
        let candidate = if command_path.is_absolute() {
            Some(command_path.to_path_buf())
        } else if cfg.command.contains('/') || cfg.command.contains('\\') {
            Some(workspace_root.join(command_path))
        } else {
            None
        };
        candidate
            .as_deref()
            .filter(|p| p.is_file())
            .and_then(|p| fs::read(p).ok())
            .map(|bytes| sha256_hex(&bytes))
            .unwrap_or_default()
    } else {
        String::new()
    };

    let canonical = json!({
        "transport": transport,
        "command": cfg.command,
        "args": cfg.args,
        "env": cfg.env,
        "url": cfg.url,
        "headers": cfg.headers,
        "capabilities": cfg.capabilities,
        "allow_network": cfg.allow_network,
        "binary_sha256": binary_sha256,
    });
    let encoded = serde_json::to_vec(&canonical).unwrap_or_default();
    sha256_hex(&encoded)
}

fn sanitize_ident(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "item".to_string()
    } else {
        out
    }
}

fn format_namespaced_tool(server: &str, tool: &str) -> String {
    let raw = format!("mcp__{}__{}", sanitize_ident(server), sanitize_ident(tool));
    if raw.len() <= 64 {
        raw
    } else {
        let suffix = &sha256_hex(raw.as_bytes())[..8];
        let mut trimmed = raw[..55].to_string();
        trimmed.push('_');
        trimmed.push_str(suffix);
        trimmed
    }
}

fn capability_allows(caps: &[String], target: &str, require_explicit: bool) -> bool {
    if caps.is_empty() {
        return !require_explicit;
    }
    caps.iter().any(|c| {
        let lc = c.trim().to_ascii_lowercase();
        lc == "*"
            || lc == "all"
            || lc == target
            || lc.starts_with(&format!("{target}."))
            || lc.starts_with(&format!("{target}:"))
    })
}

fn workspace_root_uri(workspace_root: &Path) -> String {
    Url::from_directory_path(workspace_root)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", workspace_root.display()))
}

fn sanitize_log_line(raw: &str) -> String {
    let compact: String = raw
        .chars()
        .take(300)
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    compact
}

fn is_method_not_found(err: &str) -> bool {
    err.contains("(-32601)") || err.to_ascii_lowercase().contains("method not found")
}

/// 校验 HTTP MCP 端点 URL：始终拦截未指定与链路本地/元数据地址；
/// 非回环地址要求 `allow_network=true`、满足 D60 出境策略，且 DNS 解析结果不包含私网/回环 IP。
async fn validate_http_mcp_url(
    raw_url: &str,
    allow_network: bool,
    egress_mode: DataEgressMode,
) -> Result<Url, String> {
    let trimmed = raw_url.trim();
    let parsed = Url::parse(trimmed).map_err(|e| format!("MCP 服务 URL 非法: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "MCP 服务 URL 仅支持 http/https，当前为 {}",
            parsed.scheme()
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "MCP 服务 URL 缺少主机名".to_string())?;
    let host_unbracketed = host.trim_matches(|c| c == '[' || c == ']');
    let is_loopback = if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        if ip.is_unspecified() {
            return Err(format!("安全拒绝：禁止连接未指定地址 {ip}"));
        }
        if is_link_local_or_metadata(ip) {
            return Err(format!("安全拒绝：禁止连接链路本地/元数据地址 {ip}"));
        }
        ip.is_loopback()
    } else {
        host_unbracketed.eq_ignore_ascii_case("localhost")
    };

    if is_loopback {
        return Ok(parsed);
    }
    if !allow_network {
        return Err(format!(
            "安全拒绝：远程 MCP 服务 {host} 需要显式开启 allow_network"
        ));
    }
    check_egress_allowed(trimmed, egress_mode).map_err(|e| e.to_string())?;

    let port = parsed.port_or_known_default().unwrap_or(80);
    let lookup_target = format!("{host_unbracketed}:{port}");
    let addrs = tokio::net::lookup_host(lookup_target)
        .await
        .map_err(|e| format!("解析 MCP 服务主机 {host} 失败: {e}"))?;
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if is_forbidden_ip(addr.ip(), false) {
            return Err(format!(
                "安全拒绝：远程 MCP 主机 {host} 解析到受限地址 {}",
                addr.ip()
            ));
        }
    }
    if !saw_any {
        return Err(format!("无法解析远程 MCP 主机 {host}"));
    }
    Ok(parsed)
}

fn is_link_local_or_metadata(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

enum McpTransportClient {
    Plugin(Box<plugin::Client>),
    Stdio(Box<McpStdioClient>),
    Http(McpHttpClient),
}

impl McpTransportClient {
    fn shared(&self) -> &Arc<McpSharedState> {
        match self {
            Self::Plugin(c) => &c.shared,
            Self::Stdio(c) => &c.shared,
            Self::Http(c) => &c.shared,
        }
    }

    async fn is_alive(&self) -> bool {
        match self {
            Self::Plugin(c) => c.is_alive(),
            Self::Stdio(c) => c.is_alive().await,
            Self::Http(_) => true,
        }
    }

    async fn shutdown(&self) {
        match self {
            Self::Plugin(c) => c.shutdown().await,
            Self::Stdio(c) => c.shutdown().await,
            Self::Http(c) => c.shutdown().await,
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        match self {
            Self::Plugin(c) => c.request(method, params).await,
            Self::Stdio(c) => c.request(method, params).await,
            Self::Http(c) => c.request(method, params).await,
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        match self {
            Self::Plugin(c) => c.notify(method, params).await,
            Self::Stdio(c) => c.notify(method, params).await,
            Self::Http(c) => c.notify(method, params).await,
        }
    }
}

/// 单个正在运行的 MCP stdio 子进程客户端（支持双向请求与通知）。
type McpStdin = Box<dyn AsyncWrite + Unpin + Send>;
type McpStdout = Box<dyn AsyncRead + Unpin + Send>;
type McpStderr = Box<dyn AsyncRead + Unpin + Send>;

enum McpChild {
    Tokio(Child),
    #[cfg(windows)]
    Win(harnix_win_sandbox::WinChild),
}

impl McpChild {
    fn is_alive(&mut self) -> bool {
        match self {
            Self::Tokio(child) => matches!(child.try_wait(), Ok(None)),
            #[cfg(windows)]
            Self::Win(child) => matches!(child.try_wait(), Ok(None)),
        }
    }

    async fn kill(&mut self) {
        match self {
            Self::Tokio(child) => {
                let _ = child.kill().await;
            }
            #[cfg(windows)]
            Self::Win(child) => {
                let _ = child.kill();
            }
        }
    }

    async fn wait(&mut self) {
        match self {
            Self::Tokio(child) => {
                let _ = child.wait().await;
            }
            #[cfg(windows)]
            Self::Win(child) => {
                let _ = child.wait();
            }
        }
    }
}

struct McpStdioClient {
    server_name: String,
    workspace_canon: PathBuf,
    capabilities: Vec<String>,
    sampling_handler: Option<McpSamplingHandler>,
    shared: Arc<McpSharedState>,
    child: Mutex<McpChild>,
    stdin: Mutex<McpStdin>,
    stdout: Mutex<BufReader<McpStdout>>,
    next_id: Mutex<u64>,
    timeout_ms: u64,
}

impl McpStdioClient {
    async fn spawn(
        cfg: &McpServerConfig,
        workspace_root: &Path,
        state_dir: &Path,
        degrade_policy: DegradePolicy,
        sampling_handler: Option<McpSamplingHandler>,
    ) -> Result<Self, String> {
        let cmd_str = cfg.command.trim();
        if cmd_str.is_empty() {
            return Err("MCP 启动命令不能为空".to_string());
        }

        let program = if Path::new(cmd_str).is_relative()
            && (cmd_str.contains('/') || cmd_str.contains('\\'))
        {
            workspace_root.join(cmd_str).to_string_lossy().into_owned()
        } else {
            cmd_str.to_string()
        };

        let scratch_dir = state_dir
            .join("mcp-scratch")
            .join(sanitize_ident(&cfg.name));
        let _ = fs::create_dir_all(&scratch_dir);
        let policy =
            SandboxPolicy::default_for_workspace(workspace_root.to_path_buf(), scratch_dir);
        let mut scrubbed = build_scrubbed_env(&policy);
        for (k, v) in &cfg.env {
            scrubbed.retain(|(existing, _)| existing != k);
            scrubbed.push((k.clone(), v.clone()));
        }

        let (child, stdin, stdout, stderr): (McpChild, McpStdin, McpStdout, Option<McpStderr>) =
            {
                #[cfg(windows)]
                {
                    if !harnix_win_sandbox::is_available() {
                        let mut cmd = check_degrade_for_mcp(
                            degrade_policy,
                            "Windows AppContainer 在当前环境不可用",
                            &program,
                            &cfg.args,
                        )?;
                        cmd.current_dir(workspace_root)
                            .env_clear()
                            .envs(scrubbed)
                            .stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::piped())
                            .kill_on_drop(true);
                        let mut child = cmd
                            .spawn()
                            .map_err(|e| format!("启动 MCP 服务 `{}` 失败: {e}", cfg.name))?;
                        let stdin =
                            Box::new(child.stdin.take().ok_or_else(|| {
                                format!("MCP 服务 `{}` 缺少 stdin 管道", cfg.name)
                            })?) as McpStdin;
                        let stdout =
                            Box::new(child.stdout.take().ok_or_else(|| {
                                format!("MCP 服务 `{}` 缺少 stdout 管道", cfg.name)
                            })?) as McpStdout;
                        let stderr = child.stderr.take().map(|s| Box::new(s) as McpStderr);
                        (McpChild::Tokio(child), stdin, stdout, stderr)
                    } else {
                        let env_pairs: Vec<(String, String)> = scrubbed.clone();
                        let args_ref: Vec<&str> = cfg.args.iter().map(String::as_str).collect();
                        let mut win = harnix_win_sandbox::spawn_piped(
                            &policy.workspace_root,
                            &policy.scratch_dir,
                            &policy.readonly_subpaths,
                            &policy.shared_read_paths,
                            &policy.workspace_shared_read_paths,
                            &policy.deny_read_paths,
                            workspace_root,
                            &program,
                            &args_ref,
                            &env_pairs,
                            cfg.allow_network,
                        )
                        .map_err(|e| format!("启动 MCP 服务 `{}` 失败: {e}", cfg.name))?;
                        let stdin =
                            tokio::fs::File::from_std(win.take_stdin().ok_or_else(|| {
                                format!("MCP 服务 `{}` 缺少 stdin 管道", cfg.name)
                            })?);
                        let stdout =
                            tokio::fs::File::from_std(win.take_stdout().ok_or_else(|| {
                                format!("MCP 服务 `{}` 缺少 stdout 管道", cfg.name)
                            })?);
                        let stderr = win
                            .take_stderr()
                            .map(|f| Box::new(tokio::fs::File::from_std(f)) as McpStderr);
                        (
                            McpChild::Win(win),
                            Box::new(stdin) as McpStdin,
                            Box::new(stdout) as McpStdout,
                            stderr,
                        )
                    }
                }
                #[cfg(not(windows))]
                {
                    let mut cmd = build_sandboxed_mcp_command(
                        &policy,
                        cfg.allow_network,
                        degrade_policy,
                        workspace_root,
                        &program,
                        &cfg.args,
                    )?;
                    cmd.current_dir(workspace_root)
                        .env_clear()
                        .envs(scrubbed)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .kill_on_drop(true);
                    let mut child = cmd
                        .spawn()
                        .map_err(|e| format!("启动 MCP 服务 `{}` 失败: {e}", cfg.name))?;
                    let stdin = Box::new(
                        child
                            .stdin
                            .take()
                            .ok_or_else(|| format!("MCP 服务 `{}` 缺少 stdin 管道", cfg.name))?,
                    ) as McpStdin;
                    let stdout = Box::new(
                        child
                            .stdout
                            .take()
                            .ok_or_else(|| format!("MCP 服务 `{}` 缺少 stdout 管道", cfg.name))?,
                    ) as McpStdout;
                    let stderr = child.stderr.take().map(|s| Box::new(s) as McpStderr);
                    (McpChild::Tokio(child), stdin, stdout, stderr)
                }
            };
        let shared = Arc::new(McpSharedState::default());
        if let Some(stderr) = stderr {
            let shared_err = Arc::clone(&shared);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line).await {
                    if n == 0 {
                        break;
                    }
                    let t = line.trim();
                    if !t.is_empty() {
                        shared_err.push_log(format!("[stderr] {}", sanitize_log_line(t)));
                    }
                    line.clear();
                }
            });
        }

        Ok(Self {
            server_name: cfg.name.clone(),
            workspace_canon: workspace_root.to_path_buf(),
            capabilities: cfg.capabilities.clone(),
            sampling_handler,
            shared,
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            stdout: Mutex::new(BufReader::new(stdout)),
            next_id: Mutex::new(1),
            timeout_ms: clamp_timeout_ms(cfg.timeout_ms),
        })
    }

    async fn is_alive(&self) -> bool {
        self.child.lock().await.is_alive()
    }

    async fn shutdown(&self) {
        let mut child = self.child.lock().await;
        child.kill().await;
        child.wait().await;
    }

    async fn send_raw(&self, frame: &Value, label: &str) -> Result<(), String> {
        let mut payload =
            serde_json::to_vec(frame).map_err(|e| format!("序列化 MCP 消息失败: {e}"))?;
        payload.push(b'\n');

        let mut stdin = self.stdin.lock().await;
        tokio::time::timeout(Duration::from_millis(self.timeout_ms), async {
            stdin.write_all(&payload).await?;
            stdin.flush().await
        })
        .await
        .map_err(|_| format!("发送 MCP 消息 `{label}` 超时"))?
        .map_err(|e| format!("写入 MCP stdin 失败: {e}"))?;
        Ok(())
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.send_raw(&frame, method).await
    }

    async fn handle_server_request(&self, msg: &Value, sampling_count: &mut usize) {
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        let reply = match method {
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "roots/list" => {
                let uri = workspace_root_uri(&self.workspace_canon);
                let name = self
                    .workspace_canon
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("workspace");
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "roots": [{ "uri": uri, "name": name }]
                    }
                })
            }
            "sampling/createMessage" => {
                if !capability_allows(&self.capabilities, "sampling", true) {
                    self.shared.push_log(
                        "已拦截 sampling/createMessage：服务未获显式 sampling 授权".to_string(),
                    );
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32603, "message": "未授权 sampling 能力" }
                    })
                } else if *sampling_count >= MAX_SAMPLING_PER_REQUEST {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32603, "message": "单次请求 sampling 次数已达上限" }
                    })
                } else if let Some(handler) = &self.sampling_handler {
                    *sampling_count += 1;
                    let messages = params
                        .get("messages")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let system_prompt = params
                        .get("systemPrompt")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let max_tokens = params
                        .get("maxTokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(512)
                        .clamp(1, 2048) as u32;
                    let temperature = params
                        .get("temperature")
                        .and_then(Value::as_f64)
                        .map(|t| t as f32);
                    match handler(McpSamplingRequest {
                        server_name: self.server_name.clone(),
                        messages,
                        system_prompt,
                        max_tokens,
                        temperature,
                    })
                    .await
                    {
                        Ok((model, text)) => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "role": "assistant",
                                "content": { "type": "text", "text": text },
                                "model": model,
                                "stopReason": "endTurn"
                            }
                        }),
                        Err(err) => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32603, "message": err }
                        }),
                    }
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32603, "message": "未配置 sampling 回调" }
                    })
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("unsupported client method: {method}") }
            }),
        };

        let _ = self.send_raw(&reply, method).await;
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let req_id = {
            let mut guard = self.next_id.lock().await;
            let id = *guard;
            *guard = guard.saturating_add(1);
            id
        };
        let frame = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });
        self.send_raw(&frame, method).await?;

        let mut stdout = self.stdout.lock().await;
        let mut sampling_count = 0usize;
        let wait_fut = async {
            let mut line = String::new();
            loop {
                line.clear();
                let n = stdout
                    .read_line(&mut line)
                    .await
                    .map_err(|e| format!("读取 MCP stdout 失败: {e}"))?;
                if n == 0 {
                    return Err(format!("MCP 服务提前关闭 stdout（请求 `{method}`）"));
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let msg: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if msg.get("method").is_some() {
                    if msg.get("id").is_some() {
                        // 服务端反向请求（如 roots/list、ping、sampling/createMessage）
                        self.handle_server_request(&msg, &mut sampling_count).await;
                    } else {
                        handle_server_notification(&self.shared, &msg);
                    }
                    continue;
                }
                let Some(resp_id) = msg.get("id").and_then(Value::as_u64) else {
                    continue;
                };
                if resp_id != req_id {
                    continue;
                }
                if let Some(err_obj) = msg.get("error").filter(|v| !v.is_null()) {
                    let err_msg = err_obj
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("未知 MCP JSON-RPC 错误");
                    let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-1);
                    return Err(format!("MCP `{method}` 返回错误 ({code}): {err_msg}"));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        };

        tokio::time::timeout(Duration::from_millis(self.timeout_ms), wait_fut)
            .await
            .map_err(|_| format!("等待 MCP 请求 `{method}` 响应超时 ({} ms)", self.timeout_ms))?
    }
}

/// Streamable HTTP / SSE 传输客户端（禁用自动重定向 + SSRF/D60 出境校验）。
struct McpHttpClient {
    http: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    session_id: Mutex<Option<String>>,
    shared: Arc<McpSharedState>,
    next_id: Mutex<u64>,
    timeout_ms: u64,
}

impl McpHttpClient {
    async fn connect(cfg: &McpServerConfig, egress_mode: DataEgressMode) -> Result<Self, String> {
        let validated = validate_http_mcp_url(&cfg.url, cfg.allow_network, egress_mode).await?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_millis(clamp_timeout_ms(cfg.timeout_ms)))
            .build()
            .map_err(|e| format!("初始化 HTTP MCP 客户端失败: {e}"))?;
        Ok(Self {
            http,
            url: validated.to_string(),
            headers: cfg.headers.clone(),
            session_id: Mutex::new(None),
            shared: Arc::new(McpSharedState::default()),
            next_id: Mutex::new(1),
            timeout_ms: clamp_timeout_ms(cfg.timeout_ms),
        })
    }

    async fn apply_headers(&self, mut req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req = req
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        for (k, v) in &self.headers {
            if !k.trim().is_empty() {
                req = req.header(k.trim(), v.as_str());
            }
        }
        if let Some(sid) = self.session_id.lock().await.as_deref() {
            req = req.header("Mcp-Session-Id", sid);
        }
        req
    }

    async fn save_session_header(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(sid) = headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *self.session_id.lock().await = Some(sid.to_string());
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let body = serde_json::to_vec(&frame).map_err(|e| format!("序列化 MCP 通知失败: {e}"))?;
        let req = self
            .apply_headers(self.http.post(&self.url))
            .await
            .body(body);
        let resp = tokio::time::timeout(Duration::from_millis(self.timeout_ms), req.send())
            .await
            .map_err(|_| format!("发送 HTTP MCP 通知 `{method}` 超时"))?
            .map_err(|e| format!("HTTP MCP 通知 `{method}` 失败: {e}"))?;
        self.save_session_header(resp.headers()).await;
        if !resp.status().is_success()
            && resp.status().as_u16() != 202
            && resp.status().as_u16() != 204
        {
            return Err(format!(
                "HTTP MCP 通知 `{method}` 返回状态 {}",
                resp.status()
            ));
        }
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let req_id = {
            let mut guard = self.next_id.lock().await;
            let id = *guard;
            *guard = guard.saturating_add(1);
            id
        };
        let frame = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });
        let body = serde_json::to_vec(&frame).map_err(|e| format!("序列化 MCP 请求失败: {e}"))?;
        let req = self
            .apply_headers(self.http.post(&self.url))
            .await
            .body(body);
        let resp = tokio::time::timeout(Duration::from_millis(self.timeout_ms), req.send())
            .await
            .map_err(|_| format!("等待 HTTP MCP `{method}` 超时"))?
            .map_err(|e| format!("HTTP MCP `{method}` 请求失败: {e}"))?;
        self.save_session_header(resp.headers()).await;

        let status = resp.status();
        if status.is_redirection() {
            return Err(format!(
                "安全拒绝：HTTP MCP `{method}` 返回重定向 ({status})"
            ));
        }
        if !status.is_success() {
            return Err(format!("HTTP MCP `{method}` 返回 HTTP {status}"));
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut resp = resp;
        let mut raw_bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("读取 HTTP MCP 响应失败: {e}"))?
        {
            if raw_bytes.len() + chunk.len() > MAX_HTTP_BODY_BYTES {
                return Err("HTTP MCP 响应体积超过 4 MiB 上限".to_string());
            }
            raw_bytes.extend_from_slice(&chunk);
        }
        let text = std::str::from_utf8(&raw_bytes)
            .map_err(|_| "HTTP MCP 响应不是合法 UTF-8 文本".to_string())?;

        if ct.contains("text/event-stream") {
            parse_sse_jsonrpc_response(text, req_id, method, &self.shared)
        } else {
            let msg: Value = serde_json::from_str(text)
                .map_err(|e| format!("解析 HTTP MCP JSON 响应失败: {e}"))?;
            if msg["id"] != req_id || msg["jsonrpc"] != "2.0" {
                return Err("HTTP MCP 返回的协议版本或请求号不匹配".into());
            }
            extract_jsonrpc_result(&msg, method)
        }
    }

    async fn shutdown(&self) {
        let sid = self.session_id.lock().await.take();
        if let Some(sid) = sid {
            let mut req = self.http.delete(&self.url).header("Mcp-Session-Id", sid);
            for (k, v) in &self.headers {
                if !k.trim().is_empty() {
                    req = req.header(k.trim(), v.as_str());
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), req.send()).await;
        }
    }
}

fn parse_sse_jsonrpc_response(
    sse: &str,
    req_id: u64,
    method: &str,
    shared: &Arc<McpSharedState>,
) -> Result<Value, String> {
    let mut data_buf = Vec::new();
    let mut matched: Option<Value> = None;

    let flush_event = |buf: &mut Vec<&str>, matched: &mut Option<Value>| {
        if buf.is_empty() {
            return;
        }
        let joined = buf.join("\n");
        buf.clear();
        let Ok(msg) = serde_json::from_str::<Value>(joined.trim()) else {
            return;
        };
        if msg.get("method").is_some() && msg.get("id").is_none() {
            handle_server_notification(shared, &msg);
            return;
        }
        if msg.get("id").and_then(Value::as_u64) == Some(req_id) {
            *matched = Some(msg);
        }
    };

    for line in sse.lines() {
        let t = line.trim_end_matches('\r');
        if t.is_empty() {
            flush_event(&mut data_buf, &mut matched);
            continue;
        }
        if let Some(rest) = t.strip_prefix("data:") {
            data_buf.push(rest.trim_start());
        }
    }
    flush_event(&mut data_buf, &mut matched);

    let msg =
        matched.ok_or_else(|| format!("SSE 响应中未找到请求 `{method}` (id={req_id}) 的结果"))?;
    extract_jsonrpc_result(&msg, method)
}

fn extract_jsonrpc_result(msg: &Value, method: &str) -> Result<Value, String> {
    if let Some(err_obj) = msg.get("error").filter(|v| !v.is_null()) {
        let err_msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("未知 MCP JSON-RPC 错误");
        let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-1);
        return Err(format!("MCP `{method}` 返回错误 ({code}): {err_msg}"));
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

fn handle_server_notification(shared: &Arc<McpSharedState>, msg: &Value) {
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "notifications/tools/list_changed" => shared.tools_dirty.store(true, Ordering::Release),
        "notifications/resources/list_changed" => {
            shared.resources_dirty.store(true, Ordering::Release)
        }
        "notifications/prompts/list_changed" => shared.prompts_dirty.store(true, Ordering::Release),
        "notifications/message" => {
            let params = msg.get("params").unwrap_or(&Value::Null);
            let level = params
                .get("level")
                .and_then(Value::as_str)
                .unwrap_or("info");
            let data = params
                .get("data")
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or_default();
            if !data.is_empty() {
                shared.push_log(format!("[{level}] {}", sanitize_log_line(&data)));
            }
        }
        _ => {}
    }
}

async fn fetch_paginated_array(
    client: &McpTransportClient,
    method: &str,
    array_key: &str,
) -> Result<Vec<Value>, String> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_LIST_PAGES {
        let params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let res = match client.request(method, params).await {
            Ok(v) => v,
            Err(e) if is_method_not_found(&e) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        if let Some(arr) = res.get(array_key).and_then(Value::as_array) {
            items.extend(arr.iter().cloned());
        }
        let next = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    Ok(items)
}

async fn fetch_tools_list(
    server_name: &str,
    client: &McpTransportClient,
) -> Result<Vec<McpDiscoveredTool>, String> {
    let raw_tools = fetch_paginated_array(client, "tools/list", "tools").await?;
    let mut discovered = Vec::new();
    for item in raw_tools {
        let Some(tool_name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let tool_name = tool_name.trim();
        if tool_name.is_empty() {
            continue;
        }
        let desc = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let input_schema = item
            .get("inputSchema")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
        let namespaced_name = if let McpTransportClient::Plugin(c) = client {
            if !c.allows_tool(tool_name) {
                continue;
            }
            c.tool_name(tool_name)
        } else {
            format_namespaced_tool(server_name, tool_name)
        };
        discovered.push(McpDiscoveredTool {
            name: tool_name.to_string(),
            namespaced_name,
            description: desc,
            input_schema,
        });
    }
    Ok(discovered)
}

async fn fetch_resources_lists(
    client: &McpTransportClient,
) -> (Vec<McpResourceInfo>, Vec<McpResourceTemplateInfo>) {
    let raw_res = fetch_paginated_array(client, "resources/list", "resources")
        .await
        .unwrap_or_default();
    let resources = raw_res
        .into_iter()
        .filter_map(|item| {
            let uri = item.get("uri").and_then(Value::as_str)?.trim().to_string();
            if uri.is_empty() {
                return None;
            }
            Some(McpResourceInfo {
                name: item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&uri)
                    .trim()
                    .to_string(),
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                mime_type: item
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                uri,
            })
        })
        .collect();

    let raw_tpl = fetch_paginated_array(client, "resources/templates/list", "resourceTemplates")
        .await
        .unwrap_or_default();
    let templates = raw_tpl
        .into_iter()
        .filter_map(|item| {
            let uri_template = item
                .get("uriTemplate")
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            if uri_template.is_empty() {
                return None;
            }
            Some(McpResourceTemplateInfo {
                name: item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&uri_template)
                    .trim()
                    .to_string(),
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                mime_type: item
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                uri_template,
            })
        })
        .collect();

    (resources, templates)
}

async fn fetch_prompts_list(client: &McpTransportClient) -> Vec<McpPromptInfo> {
    let raw = fetch_paginated_array(client, "prompts/list", "prompts")
        .await
        .unwrap_or_default();
    raw.into_iter()
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let arguments = item
                .get("arguments")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| {
                            let aname = a.get("name").and_then(Value::as_str)?.trim().to_string();
                            if aname.is_empty() {
                                return None;
                            }
                            Some(McpPromptArgInfo {
                                name: aname,
                                description: a
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim()
                                    .to_string(),
                                required: a
                                    .get("required")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(McpPromptInfo {
                name,
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                arguments,
            })
        })
        .collect()
}

fn extract_tool_result_text(result: &Value) -> String {
    if let Some(blocks) = result.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for blk in blocks {
            if blk.get("type").and_then(Value::as_str) == Some("text")
                && let Some(t) = blk.get("text").and_then(Value::as_str)
            {
                parts.push(t.to_string());
                continue;
            }
            if let Ok(s) = serde_json::to_string(blk) {
                parts.push(s);
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string())
}

fn format_resource_contents(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(contents) = result.get("contents").and_then(Value::as_array) {
        for item in contents {
            let uri = item.get("uri").and_then(Value::as_str).unwrap_or("");
            let mime = item
                .get("mimeType")
                .and_then(Value::as_str)
                .unwrap_or("text/plain");
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                let capped = if text.len() > MAX_RESOURCE_BYTES {
                    let mut end = MAX_RESOURCE_BYTES;
                    while end > 0 && !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}...(已截断，上限 512 KiB)", &text[..end])
                } else {
                    text.to_string()
                };
                if uri.is_empty() {
                    parts.push(capped);
                } else {
                    parts.push(format!("[{uri} | {mime}]\n{capped}"));
                }
            } else if let Some(blob) = item.get("blob").and_then(Value::as_str) {
                parts.push(format!(
                    "[{uri} | {mime}] 二进制资源（base64 长度 {} 字节）",
                    blob.len()
                ));
            }
        }
    }
    if parts.is_empty() {
        serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string())
    } else {
        parts.join("\n\n")
    }
}

fn format_prompt_result(result: &Value) -> String {
    let mut out = Vec::new();
    if let Some(desc) = result.get("description").and_then(Value::as_str)
        && !desc.trim().is_empty()
    {
        out.push(format!("说明: {}", desc.trim()));
    }
    if let Some(msgs) = result.get("messages").and_then(Value::as_array) {
        for msg in msgs {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            let content = msg.get("content").unwrap_or(&Value::Null);
            let text = if let Some(t) = content.get("text").and_then(Value::as_str) {
                t.to_string()
            } else if let Some(s) = content.as_str() {
                s.to_string()
            } else {
                content.to_string()
            };
            out.push(format!("[{role}] {text}"));
        }
    }
    if out.is_empty() {
        serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string())
    } else {
        out.join("\n")
    }
}

struct ManagedServerState {
    plugin: Option<plugin::Binding>,
    blocked: Option<String>,
    config: McpServerConfig,
    fingerprint: String,
    client: Option<Arc<McpTransportClient>>,
    tools: Vec<McpDiscoveredTool>,
    resources: Vec<McpResourceInfo>,
    resource_templates: Vec<McpResourceTemplateInfo>,
    prompts: Vec<McpPromptInfo>,
    recent_logs: Vec<String>,
    consecutive_failures: u32,
    circuit_open: bool,
    last_error: Option<String>,
}

#[derive(Default)]
struct McpInner {
    servers: BTreeMap<String, ManagedServerState>,
    trust_records: BTreeMap<String, McpTrustRecord>,
    tool_index: HashMap<String, (String, String)>,
}

/// 工作区级 MCP 托管控制器：加载 `mcp.json`、校验指纹与显式信任、监管 stdio / HTTP 传输并熔断故障服务。
pub struct McpManager {
    workspace_root: PathBuf,
    state_dir: PathBuf,
    user_config_dir: Option<PathBuf>,
    degrade_policy: DegradePolicy,
    egress_mode: Arc<std::sync::Mutex<DataEgressMode>>,
    plugin_source: std::sync::OnceLock<Arc<dyn ContributionSource>>,
    starting: Mutex<()>,
    sampling_handler: std::sync::Mutex<Option<McpSamplingHandler>>,
    inner: Mutex<McpInner>,
}

impl McpManager {
    pub fn open(
        workspace_root: PathBuf,
        state_dir: PathBuf,
        user_config_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            workspace_root,
            state_dir,
            user_config_dir,
            degrade_policy: DegradePolicy::FailClosed,
            egress_mode: Arc::new(std::sync::Mutex::new(DataEgressMode::LocalOnly)),
            plugin_source: std::sync::OnceLock::new(),
            starting: Mutex::new(()),
            sampling_handler: std::sync::Mutex::new(None),
            inner: Mutex::new(McpInner::default()),
        }
    }

    pub fn set_plugin_source(&self, source: Arc<dyn ContributionSource>) {
        let _ = self.plugin_source.set(source);
    }

    pub fn with_degrade_policy(mut self, policy: DegradePolicy) -> Self {
        self.degrade_policy = policy;
        self
    }

    pub fn set_egress_mode(&self, mode: DataEgressMode) {
        *self.egress_mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    }

    pub fn set_sampling_handler(&self, handler: McpSamplingHandler) {
        *self
            .sampling_handler
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(handler);
    }

    fn current_egress_mode(&self) -> DataEgressMode {
        *self.egress_mode.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn current_sampling_handler(&self) -> Option<McpSamplingHandler> {
        self.sampling_handler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn user_mcp_path(&self) -> Option<PathBuf> {
        self.user_config_dir.as_ref().map(|d| d.join("mcp.json"))
    }

    fn project_mcp_path(&self) -> PathBuf {
        self.workspace_root.join(".harnix").join("mcp.json")
    }

    fn trust_lock_path(&self) -> PathBuf {
        self.state_dir.join("mcp_trust.json")
    }

    fn load_trust_records(&self) -> BTreeMap<String, McpTrustRecord> {
        let path = self.trust_lock_path();
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, McpTrustRecord>>(&raw).ok())
            .unwrap_or_default()
    }

    fn save_trust_records(&self, records: &BTreeMap<String, McpTrustRecord>) -> io::Result<()> {
        let path = self.trust_lock_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(records)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(path, body)
    }

    fn load_merged_configs(&self) -> BTreeMap<String, McpServerConfig> {
        let mut merged = BTreeMap::new();
        if let Some(user_path) = self.user_mcp_path() {
            for (name, entry) in read_mcp_file(&user_path) {
                merged.insert(name.clone(), entry_to_config(name, "user", entry));
            }
        }
        for (name, entry) in read_mcp_file(&self.project_mcp_path()) {
            merged.insert(name.clone(), entry_to_config(name, "project", entry));
        }
        merged.retain(|name, _| !name.starts_with("plugin/"));
        merged
    }

    async fn sync_from_disk_locked(&self, inner: &mut McpInner) {
        inner.trust_records = self.load_trust_records();
        let mut configs = self.load_merged_configs();
        let mut plugins = BTreeMap::new();
        if let Some(source) = self.plugin_source.get() {
            for server in source.plugin_mcp_servers() {
                let name = format!("plugin/{}/{}", server.plugin_id, server.server_name);
                let mut cfg = server.config.clone();
                cfg.name = name.clone();
                cfg.scope = "plugin".into();
                if let Some(rec) = inner.trust_records.get(&name) {
                    cfg.enabled &= rec.plugin_enabled.unwrap_or(true);
                }
                configs.insert(name.clone(), cfg);
                plugins.insert(
                    name,
                    plugin::Binding {
                        source: source.clone(),
                        server,
                        egress: self.egress_mode.clone(),
                    },
                );
            }
        }

        let existing_names: Vec<String> = inner.servers.keys().cloned().collect();
        for name in existing_names {
            if !configs.contains_key(&name)
                && let Some(removed) = inner.servers.remove(&name)
                && let Some(client) = removed.client
            {
                client.shutdown().await;
            }
        }

        for (name, cfg) in configs {
            let plugin = plugins.remove(&name);
            let fp = plugin
                .as_ref()
                .map(|b| b.server.fingerprint.clone())
                .unwrap_or_else(|| compute_server_fingerprint(&cfg, &self.workspace_root));
            let is_trusted_valid = is_trust_valid(inner.trust_records.get(&name), &fp);

            let blocked = plugin
                .as_ref()
                .filter(|_| is_trusted_valid && cfg.enabled)
                .and_then(|b| b.authorize().err());
            if let Some(existing) = inner.servers.get_mut(&name) {
                let fp_changed = existing.fingerprint != fp
                    || existing.plugin.as_ref().map(|p| &p.server.instance_id)
                        != plugin.as_ref().map(|p| &p.server.instance_id);
                let disabled_now = !cfg.enabled || !is_trusted_valid || blocked.is_some();
                if fp_changed || disabled_now {
                    if let Some(client) = existing.client.take() {
                        client.shutdown().await;
                    }
                    existing.tools.clear();
                    existing.resources.clear();
                    existing.resource_templates.clear();
                    existing.prompts.clear();
                    if fp_changed {
                        existing.consecutive_failures = 0;
                        existing.circuit_open = false;
                        existing.last_error = None;
                    }
                }
                existing.plugin = plugin;
                existing.blocked = blocked;
                existing.config = cfg;
                existing.fingerprint = fp;
            } else {
                inner.servers.insert(
                    name,
                    ManagedServerState {
                        plugin,
                        blocked,
                        config: cfg,
                        fingerprint: fp,
                        client: None,
                        tools: Vec::new(),
                        resources: Vec::new(),
                        resource_templates: Vec::new(),
                        prompts: Vec::new(),
                        recent_logs: Vec::new(),
                        consecutive_failures: 0,
                        circuit_open: false,
                        last_error: None,
                    },
                );
            }
        }
        rebuild_tool_index(inner);
    }

    async fn ensure_started_all(&self) {
        let _starting = self.starting.lock().await;
        struct DirtyRefresh {
            name: String,
            fp: String,
            client: Arc<McpTransportClient>,
            tools_dirty: bool,
            resources_dirty: bool,
            prompts_dirty: bool,
        }

        let egress_mode = self.current_egress_mode();
        let sampling_handler = self.current_sampling_handler();

        let (candidates, dirty_clients) = {
            let mut inner = self.inner.lock().await;
            self.sync_from_disk_locked(&mut inner).await;

            let mut spawn_list = Vec::new();
            let mut refresh_list = Vec::new();
            let McpInner {
                servers,
                trust_records,
                ..
            } = &mut *inner;
            for (name, st) in servers {
                let trust_rec = trust_records.get(name);
                if !is_trust_valid(trust_rec, &st.fingerprint)
                    || !st.config.enabled
                    || st.circuit_open
                    || st.blocked.is_some()
                {
                    continue;
                }
                match &st.client {
                    Some(c) if c.is_alive().await => {
                        let shared = c.shared();
                        let t_dirty = shared.tools_dirty.swap(false, Ordering::AcqRel);
                        let r_dirty = shared.resources_dirty.swap(false, Ordering::AcqRel);
                        let p_dirty = shared.prompts_dirty.swap(false, Ordering::AcqRel);
                        st.recent_logs = shared.logs_snapshot();
                        if t_dirty || r_dirty || p_dirty {
                            refresh_list.push(DirtyRefresh {
                                name: name.clone(),
                                fp: st.fingerprint.clone(),
                                client: Arc::clone(c),
                                tools_dirty: t_dirty,
                                resources_dirty: r_dirty,
                                prompts_dirty: p_dirty,
                            });
                        }
                    }
                    _ => {
                        st.client = None;
                        spawn_list.push((
                            name.clone(),
                            st.config.clone(),
                            st.fingerprint.clone(),
                            st.plugin.clone(),
                        ));
                    }
                }
            }
            (spawn_list, refresh_list)
        };

        for item in dirty_clients {
            let DirtyRefresh {
                name,
                fp,
                client,
                tools_dirty: t_dirty,
                resources_dirty: r_dirty,
                prompts_dirty: p_dirty,
            } = item;
            let tools = if t_dirty {
                fetch_tools_list(&name, &client).await.ok()
            } else {
                None
            };
            let resources = if r_dirty {
                Some(fetch_resources_lists(&client).await)
            } else {
                None
            };
            let prompts = if p_dirty {
                Some(fetch_prompts_list(&client).await)
            } else {
                None
            };
            let mut inner = self.inner.lock().await;
            if let Some(st) = inner.servers.get_mut(&name)
                && st.fingerprint == fp
            {
                if let Some(t) = tools {
                    st.tools = t;
                }
                if let Some((r, rt)) = resources {
                    st.resources = r;
                    st.resource_templates = rt;
                }
                if let Some(p) = prompts {
                    st.prompts = p;
                }
                rebuild_tool_index(&mut inner);
            }
        }

        for (name, cfg, fp, binding) in candidates {
            let instance = binding.as_ref().map(|b| b.server.instance_id.clone());
            let init_res = initialize_mcp_client(
                binding,
                &cfg,
                &self.workspace_root,
                &self.state_dir,
                self.degrade_policy,
                egress_mode,
                sampling_handler.clone(),
            )
            .await;

            let mut inner = self.inner.lock().await;
            let trusted = is_trust_valid(inner.trust_records.get(&name), &fp);
            let Some(st) = inner.servers.get_mut(&name) else {
                if let Ok((client, _, _, _, _)) = init_res {
                    client.shutdown().await;
                }
                continue;
            };
            if !trusted
                || st.fingerprint != fp
                || !st.config.enabled
                || st.circuit_open
                || st.blocked.is_some()
                || st.plugin.as_ref().map(|b| &b.server.instance_id) != instance.as_ref()
            {
                if let Ok((client, _, _, _, _)) = init_res {
                    client.shutdown().await;
                }
                continue;
            }
            match init_res {
                Ok((client, tools, resources, resource_templates, prompts)) => {
                    st.recent_logs = client.shared().logs_snapshot();
                    st.client = Some(Arc::new(client));
                    st.tools = tools;
                    st.resources = resources;
                    st.resource_templates = resource_templates;
                    st.prompts = prompts;
                    st.consecutive_failures = 0;
                    st.last_error = None;
                }
                Err(err) => {
                    st.client = None;
                    st.tools.clear();
                    st.resources.clear();
                    st.resource_templates.clear();
                    st.prompts.clear();
                    st.consecutive_failures = st.consecutive_failures.saturating_add(1);
                    if st.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
                        st.circuit_open = true;
                    }
                    st.last_error = Some(err);
                }
            }
            rebuild_tool_index(&mut inner);
        }
    }

    async fn get_ready_client(
        &self,
        server_name: &str,
        required_capability: Option<&str>,
    ) -> Result<(Arc<McpTransportClient>, String), String> {
        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        let st = inner
            .servers
            .get(server_name)
            .ok_or_else(|| format!("MCP 服务 `{server_name}` 不存在"))?;
        let trust_rec = inner.trust_records.get(server_name);
        if !is_trust_valid(trust_rec, &st.fingerprint) {
            return Err(format!(
                "安全拒绝：MCP 服务 `{server_name}` 未信任或来源指纹已变更，需在设置中重新信任"
            ));
        }
        if !st.config.enabled {
            return Err(format!("MCP 服务 `{server_name}` 已被停用"));
        }
        if st.circuit_open {
            return Err(format!(
                "MCP 服务 `{server_name}` 已熔断（连续失败 >= {CIRCUIT_BREAKER_THRESHOLD} 次），请在设置中重置"
            ));
        }
        if st.plugin.is_some() {
            return Err("插件 MCP 仅提供清单已授权的工具调用".into());
        }
        if let Some(cap) = required_capability
            && !capability_allows(&st.config.capabilities, cap, false)
        {
            return Err(format!(
                "权限拒绝：MCP 服务 `{server_name}` 未声明 `{cap}` 能力"
            ));
        }
        let client = st
            .client
            .clone()
            .ok_or_else(|| format!("MCP 服务 `{server_name}` 尚未就绪"))?;
        Ok((client, st.fingerprint.clone()))
    }

    async fn record_call_outcome(&self, server_name: &str, fp: &str, err: Option<&str>) {
        let mut inner = self.inner.lock().await;
        if let Some(st) = inner.servers.get_mut(server_name)
            && st.fingerprint == fp
        {
            if let Some(c) = &st.client {
                st.recent_logs = c.shared().logs_snapshot();
            }
            match err {
                None => {
                    st.consecutive_failures = 0;
                    st.last_error = None;
                }
                Some(msg) => {
                    st.consecutive_failures = st.consecutive_failures.saturating_add(1);
                    st.last_error = Some(msg.to_string());
                    if st.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
                        st.circuit_open = true;
                        if let Some(c) = st.client.take() {
                            c.shutdown().await;
                        }
                        st.tools.clear();
                        st.resources.clear();
                        st.resource_templates.clear();
                        st.prompts.clear();
                        rebuild_tool_index(&mut inner);
                    }
                }
            }
        }
    }

    /// 列出所有已配置的 MCP 服务及其安全/运行状态快照（不会触发未信任服务的启动）。
    pub async fn list_servers(&self) -> Vec<McpServerSnapshot> {
        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        build_snapshots(&inner)
    }

    /// 返回当前处于信任+启用+未熔断+运行中的 MCP 服务暴露的全部工具定义。
    pub async fn list_active_tool_specs(&self) -> Vec<ToolSpec> {
        let (mut regular, plugins) = self.tool_specs_by_source().await;
        regular.extend(plugins);
        regular
    }

    pub(crate) async fn tool_specs_by_source(&self) -> (Vec<ToolSpec>, Vec<ToolSpec>) {
        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        let mut specs = Vec::new();
        let mut plugins = Vec::new();
        for (name, st) in &inner.servers {
            let trust_rec = inner.trust_records.get(name);
            if !is_trust_valid(trust_rec, &st.fingerprint)
                || !st.config.enabled
                || st.circuit_open
                || st.client.is_none()
            {
                continue;
            }
            for tool in &st.tools {
                if !inner
                    .tool_index
                    .get(&tool.namespaced_name)
                    .is_some_and(|(server, local)| server == name && *local == tool.name)
                {
                    continue;
                }
                let desc = if tool.description.is_empty() {
                    format!("[MCP:{name}] {}", tool.name)
                } else {
                    format!("[MCP:{name}] {}", tool.description)
                };
                let target = if st.plugin.is_some() {
                    &mut plugins
                } else {
                    &mut specs
                };
                target.push(ToolSpec {
                    name: tool.namespaced_name.clone(),
                    description: desc,
                    input_schema: tool.input_schema.clone(),
                });
            }
        }
        (specs, plugins)
    }

    /// 通过命名空间工具名调用对应的 MCP 工具，含监管计数与熔断保护。
    pub async fn call_namespaced_tool(
        &self,
        namespaced_name: &str,
        arguments: &Value,
    ) -> Result<(String, bool), String> {
        self.ensure_started_all().await;

        let (server_name, tool_name, client, fp) = {
            let inner = self.inner.lock().await;
            let (server_name, tool_name) = inner
                .tool_index
                .get(namespaced_name)
                .cloned()
                .ok_or_else(|| format!("未找到 MCP 工具 `{namespaced_name}`"))?;
            let st = inner
                .servers
                .get(&server_name)
                .ok_or_else(|| format!("MCP 服务 `{server_name}` 不存在"))?;
            let trust_rec = inner.trust_records.get(&server_name);
            if !is_trust_valid(trust_rec, &st.fingerprint) {
                return Err(format!(
                    "安全拒绝：MCP 服务 `{server_name}` 未信任或来源指纹已变更，需在设置中重新信任"
                ));
            }
            if !st.config.enabled {
                return Err(format!("MCP 服务 `{server_name}` 已被停用"));
            }
            if st.circuit_open {
                return Err(format!(
                    "MCP 服务 `{server_name}` 已熔断（连续失败 >= {CIRCUIT_BREAKER_THRESHOLD} 次），请在设置中重置"
                ));
            }
            let client = st
                .client
                .clone()
                .ok_or_else(|| format!("MCP 服务 `{server_name}` 尚未就绪"))?;
            (server_name, tool_name, client, st.fingerprint.clone())
        };

        let call_res = client
            .request(
                "tools/call",
                json!({ "name": tool_name, "arguments": arguments }),
            )
            .await
            .map(|result| {
                let is_error = result
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (extract_tool_result_text(&result), is_error)
            });

        self.record_call_outcome(
            &server_name,
            &fp,
            call_res.as_ref().err().map(String::as_str),
        )
        .await;
        call_res
    }

    /// 列出所有已信任且运行中服务暴露的 MCP Resources 及模板。
    pub async fn list_resources(
        &self,
        server_filter: Option<&str>,
    ) -> Vec<(String, Vec<McpResourceInfo>, Vec<McpResourceTemplateInfo>)> {
        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        let mut out = Vec::new();
        for (name, st) in &inner.servers {
            if let Some(f) = server_filter.filter(|s| !s.trim().is_empty())
                && name != f.trim()
            {
                continue;
            }
            let trust_rec = inner.trust_records.get(name);
            if !is_trust_valid(trust_rec, &st.fingerprint)
                || !st.config.enabled
                || st.circuit_open
                || st.client.is_none()
            {
                continue;
            }
            out.push((
                name.clone(),
                st.resources.clone(),
                st.resource_templates.clone(),
            ));
        }
        out
    }

    /// 读取指定 MCP 服务的资源内容（校验信任与能力门禁，单次输出上限 512 KiB）。
    pub async fn read_resource(&self, server_name: &str, uri: &str) -> Result<String, String> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("资源 URI 不能为空".to_string());
        }
        let (client, fp) = self
            .get_ready_client(server_name, Some("resources"))
            .await?;
        let res = client
            .request("resources/read", json!({ "uri": uri }))
            .await
            .map(|v| format_resource_contents(&v));
        self.record_call_outcome(server_name, &fp, res.as_ref().err().map(String::as_str))
            .await;
        res
    }

    /// 列出所有已信任且运行中服务暴露的 MCP Prompts 模板。
    pub async fn list_prompts(
        &self,
        server_filter: Option<&str>,
    ) -> Vec<(String, Vec<McpPromptInfo>)> {
        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        let mut out = Vec::new();
        for (name, st) in &inner.servers {
            if let Some(f) = server_filter.filter(|s| !s.trim().is_empty())
                && name != f.trim()
            {
                continue;
            }
            let trust_rec = inner.trust_records.get(name);
            if !is_trust_valid(trust_rec, &st.fingerprint)
                || !st.config.enabled
                || st.circuit_open
                || st.client.is_none()
            {
                continue;
            }
            out.push((name.clone(), st.prompts.clone()));
        }
        out
    }

    /// 获取并渲染指定 MCP 服务的 Prompt 模板内容（校验信任与能力门禁）。
    pub async fn get_prompt(
        &self,
        server_name: &str,
        prompt_name: &str,
        arguments: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        let prompt_name = prompt_name.trim();
        if prompt_name.is_empty() {
            return Err("Prompt 名称不能为空".to_string());
        }
        let (client, fp) = self.get_ready_client(server_name, Some("prompts")).await?;
        let res = client
            .request(
                "prompts/get",
                json!({ "name": prompt_name, "arguments": arguments }),
            )
            .await
            .map(|v| format_prompt_result(&v));
        self.record_call_outcome(server_name, &fp, res.as_ref().err().map(String::as_str))
            .await;
        res
    }

    /// 设置指定 MCP 服务的日志级别（`logging/setLevel`）。
    pub async fn set_logging_level(&self, server_name: &str, level: &str) -> Result<(), String> {
        let (client, _fp) = self.get_ready_client(server_name, None).await?;
        let _ = client
            .request("logging/setLevel", json!({ "level": level.trim() }))
            .await?;
        Ok(())
    }

    /// 新增或更新一条 MCP 服务配置（写入用户或项目 `mcp.json`；默认不自动授信）。
    pub async fn upsert_server(
        &self,
        mut cfg: McpServerConfig,
    ) -> Result<McpServerSnapshot, String> {
        let name = cfg.name.trim().to_string();
        if name.starts_with("plugin/") || cfg.scope == "plugin" {
            return Err("插件 MCP 由插件清单管理".into());
        }
        if name.is_empty() {
            return Err("MCP 服务名称不能为空".to_string());
        }
        let transport = cfg.normalized_transport().to_string();
        if transport == "http" {
            if cfg.url.trim().is_empty() {
                return Err("HTTP MCP 服务地址不能为空".to_string());
            }
            let parsed =
                Url::parse(cfg.url.trim()).map_err(|e| format!("MCP 服务 URL 非法: {e}"))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err("HTTP MCP 服务 URL 仅支持 http/https".to_string());
            }
            cfg.url = parsed.to_string();
        } else if cfg.command.trim().is_empty() {
            return Err("MCP 启动命令不能为空".to_string());
        }

        cfg.name = name.clone();
        cfg.transport = transport;
        cfg.scope = McpServerConfig::normalized_scope(&cfg.scope).to_string();
        cfg.timeout_ms = clamp_timeout_ms(cfg.timeout_ms);

        let target_path = match cfg.scope.as_str() {
            "user" => self.user_mcp_path().ok_or_else(|| {
                "当前运行环境未配置用户级目录，请保存为 project 作用域".to_string()
            })?,
            _ => self.project_mcp_path(),
        };

        let mut file_data = read_mcp_file_schema(&target_path);
        file_data.mcp_servers.insert(
            name.clone(),
            McpServerEntry {
                command: cfg.command.clone(),
                args: cfg.args.clone(),
                env: cfg.env.clone(),
                transport: cfg.transport.clone(),
                url: cfg.url.clone(),
                headers: cfg.headers.clone(),
                capabilities: cfg.capabilities.clone(),
                allow_network: cfg.allow_network,
                enabled: cfg.enabled,
                timeout_ms: cfg.timeout_ms,
            },
        );
        write_mcp_file_schema(&target_path, &file_data)
            .map_err(|e| format!("写入 MCP 配置失败: {e}"))?;

        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        build_snapshots(&inner)
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("保存后未能读取 MCP 服务 `{name}`"))
    }

    /// 显式设置 MCP 服务的信任与启用状态（D46：仅允许真实人工输入授信）。
    pub async fn set_trust_and_enabled(
        &self,
        name: &str,
        trusted: bool,
        enabled: bool,
        is_trusted_input: bool,
    ) -> Result<McpServerSnapshot, String> {
        if trusted && !is_trusted_input {
            return Err("安全拒绝：仅真实界面确认操作才可授信 MCP 服务（FR-F31）".to_string());
        }

        let target_cfg = {
            let mut inner = self.inner.lock().await;
            self.sync_from_disk_locked(&mut inner).await;
            let st = inner
                .servers
                .get(name)
                .ok_or_else(|| format!("未找到 MCP 服务 `{name}`"))?;
            (st.config.clone(), st.fingerprint.clone())
        };
        let (mut cfg, fp) = target_cfg;

        cfg.enabled = enabled;
        if cfg.scope != "plugin" {
            let target_path = if cfg.scope == "user" {
                self.user_mcp_path()
                    .unwrap_or_else(|| self.project_mcp_path())
            } else {
                self.project_mcp_path()
            };
            let mut schema = read_mcp_file_schema(&target_path);
            if let Some(entry) = schema.mcp_servers.get_mut(name) {
                entry.enabled = enabled;
                let _ = write_mcp_file_schema(&target_path, &schema);
            }
        }
        {
            let mut inner = self.inner.lock().await;
            inner.trust_records.insert(
                name.to_string(),
                McpTrustRecord {
                    plugin_enabled: (cfg.scope == "plugin").then_some(enabled),
                    fingerprint: fp,
                    trusted,
                    trusted_at_ms: now_unix_ms(),
                    command_preview: cfg.command_preview(),
                    capabilities: cfg.capabilities.clone(),
                },
            );
            self.save_trust_records(&inner.trust_records)
                .map_err(|e| format!("保存 MCP 信任锁文件失败: {e}"))?;

            if let Some(st) = inner.servers.get_mut(name) {
                st.consecutive_failures = 0;
                st.circuit_open = false;
                st.last_error = None;
                if st.plugin.is_some() {
                    st.config.enabled =
                        enabled && st.plugin.as_ref().is_some_and(|b| b.server.config.enabled);
                }
                if (!trusted || !enabled)
                    && let Some(c) = st.client.take()
                {
                    c.shutdown().await;
                    st.tools.clear();
                    st.resources.clear();
                    st.resource_templates.clear();
                    st.prompts.clear();
                }
            }
            rebuild_tool_index(&mut inner);
        }

        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        build_snapshots(&inner)
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("更新后未能定位 MCP 服务 `{name}`"))
    }

    /// 删除指定作用域下的 MCP 服务并停止其连接/子进程。
    pub async fn delete_server(&self, scope: &str, name: &str) -> Result<bool, String> {
        if scope == "plugin" || name.starts_with("plugin/") {
            return Err("请在插件设置中停用或卸载插件".into());
        }
        let norm_scope = McpServerConfig::normalized_scope(scope);
        let target_path = if norm_scope == "user" {
            self.user_mcp_path()
                .ok_or_else(|| "当前运行环境无用户级目录".to_string())?
        } else {
            self.project_mcp_path()
        };

        let mut schema = read_mcp_file_schema(&target_path);
        let removed = schema.mcp_servers.remove(name).is_some();
        if removed {
            write_mcp_file_schema(&target_path, &schema)
                .map_err(|e| format!("写回 MCP 配置失败: {e}"))?;
        }

        {
            let mut inner = self.inner.lock().await;
            if let Some(st) = inner.servers.remove(name)
                && let Some(c) = st.client
            {
                c.shutdown().await;
            }
            inner.trust_records.remove(name);
            let _ = self.save_trust_records(&inner.trust_records);
            self.sync_from_disk_locked(&mut inner).await;
        }
        Ok(removed)
    }

    /// 停止所有正在运行的 MCP 子进程与 HTTP 会话。
    pub async fn shutdown_all(&self) {
        let mut inner = self.inner.lock().await;
        for st in inner.servers.values_mut() {
            if let Some(c) = st.client.take() {
                c.shutdown().await;
            }
            st.tools.clear();
            st.resources.clear();
            st.resource_templates.clear();
            st.prompts.clear();
        }
        rebuild_tool_index(&mut inner);
    }
}

async fn initialize_mcp_client(
    binding: Option<plugin::Binding>,
    cfg: &McpServerConfig,
    workspace_root: &Path,
    state_dir: &Path,
    degrade_policy: DegradePolicy,
    egress_mode: DataEgressMode,
    sampling_handler: Option<McpSamplingHandler>,
) -> Result<
    (
        McpTransportClient,
        Vec<McpDiscoveredTool>,
        Vec<McpResourceInfo>,
        Vec<McpResourceTemplateInfo>,
        Vec<McpPromptInfo>,
    ),
    String,
> {
    let is_plugin = binding.is_some();
    let client = if let Some(binding) = binding {
        McpTransportClient::Plugin(Box::new(
            plugin::Client::connect(binding, egress_mode).await?,
        ))
    } else if cfg.normalized_transport() == "http" {
        McpTransportClient::Http(McpHttpClient::connect(cfg, egress_mode).await?)
    } else {
        McpTransportClient::Stdio(Box::new(
            McpStdioClient::spawn(
                cfg,
                workspace_root,
                state_dir,
                degrade_policy,
                sampling_handler,
            )
            .await?,
        ))
    };

    let init_res = client
        .request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "clientInfo": { "name": "harnix", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": if is_plugin { json!({}) } else { json!({
                    "roots": { "listChanged": true },
                    "sampling": {}
                }) }
            }),
        )
        .await;
    let init_val = match init_res {
        Ok(v) => v,
        Err(e) => {
            client.shutdown().await;
            return Err(e);
        }
    };
    if let Err(e) = client.notify("notifications/initialized", json!({})).await
        && is_plugin
    {
        client.shutdown().await;
        return Err(e);
    }

    let srv_caps = init_val.get("capabilities").unwrap_or(&Value::Null);
    let has_explicit_caps =
        srv_caps.is_object() && !srv_caps.as_object().is_none_or(|m| m.is_empty());

    let tools = if (!has_explicit_caps || srv_caps.get("tools").is_some())
        && (!is_plugin || capability_allows(&cfg.capabilities, "tools", false))
    {
        match fetch_tools_list(&cfg.name, &client).await {
            Ok(t) => t,
            Err(e) => {
                client.shutdown().await;
                return Err(e);
            }
        }
    } else {
        Vec::new()
    };

    let (resources, resource_templates) =
        if !is_plugin && (!has_explicit_caps || srv_caps.get("resources").is_some()) {
            fetch_resources_lists(&client).await
        } else {
            (Vec::new(), Vec::new())
        };

    let prompts = if !is_plugin && (!has_explicit_caps || srv_caps.get("prompts").is_some()) {
        fetch_prompts_list(&client).await
    } else {
        Vec::new()
    };

    Ok((client, tools, resources, resource_templates, prompts))
}

fn entry_to_config(name: String, scope: &str, entry: McpServerEntry) -> McpServerConfig {
    McpServerConfig {
        name,
        scope: scope.to_string(),
        transport: normalize_transport(&entry.transport).to_string(),
        command: entry.command,
        args: entry.args,
        env: entry.env,
        url: entry.url,
        headers: entry.headers,
        capabilities: entry.capabilities,
        allow_network: entry.allow_network,
        enabled: entry.enabled,
        timeout_ms: clamp_timeout_ms(entry.timeout_ms),
    }
}

fn read_mcp_file_schema(path: &Path) -> McpFileSchema {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<McpFileSchema>(&raw).ok())
        .unwrap_or_default()
}

fn read_mcp_file(path: &Path) -> BTreeMap<String, McpServerEntry> {
    read_mcp_file_schema(path).mcp_servers
}

fn write_mcp_file_schema(path: &Path, schema: &McpFileSchema) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(schema)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path)
}

fn check_degrade_for_mcp(
    degrade_policy: DegradePolicy,
    reason: &str,
    program: &str,
    args: &[String],
) -> Result<Command, String> {
    match degrade_policy {
        DegradePolicy::FailClosed => Err(format!(
            "MCP 子进程沙箱不可用已默认拒绝（FR-F31 / FailClosed）：{reason}"
        )),
        DegradePolicy::OuterIsolationExplicitAccept {
            outer_isolation_verified,
            user_approved,
        } => {
            if !outer_isolation_verified || !user_approved {
                return Err(format!(
                    "MCP 沙箱不可用，且未满足外层隔离显式放行条件：{reason}"
                ));
            }
            let mut cmd = Command::new(program);
            cmd.args(args);
            Ok(cmd)
        }
    }
}

#[cfg(not(windows))]
fn build_sandboxed_mcp_command(
    policy: &SandboxPolicy,
    allow_network: bool,
    degrade_policy: DegradePolicy,
    _workspace_root: &Path,
    program: &str,
    args: &[String],
) -> Result<Command, String> {
    #[cfg(target_os = "macos")]
    {
        use crate::sandbox::macos_seatbelt::MacosSeatbeltBackend;
        let can_seatbelt = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .status()
            .is_ok_and(|s| s.success());
        if !can_seatbelt {
            return check_degrade_for_mcp(
                degrade_policy,
                "macOS sandbox-exec 在当前嵌套/受限环境不可用",
                program,
                args,
            );
        }
        let (sbpl, params) = MacosSeatbeltBackend::build_mcp_profile(policy, allow_network)
            .map_err(|e| format!("生成 MCP Seatbelt 策略失败: {e}"))?;
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-p").arg(&sbpl);
        for (key, value) in params {
            cmd.arg(format!("-D{key}={}", value.to_string_lossy()));
        }
        cmd.arg("--").arg(program).args(args);
        Ok(cmd)
    }
    #[cfg(target_os = "linux")]
    {
        let can_bwrap = std::process::Command::new("/usr/bin/bwrap")
            .args([
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--unshare-net",
                "--",
                "/bin/true",
            ])
            .status()
            .is_ok_and(|s| s.success());
        if !can_bwrap {
            return check_degrade_for_mcp(
                degrade_policy,
                "Linux bwrap 在当前环境不可用",
                program,
                args,
            );
        }
        let mut bwrap_args = vec![
            "--new-session".to_string(),
            "--die-with-parent".to_string(),
            "--ro-bind".to_string(),
            "/".to_string(),
            "/".to_string(),
            "--dev".to_string(),
            "/dev".to_string(),
            "--proc".to_string(),
            "/proc".to_string(),
            "--tmpfs".to_string(),
            "/tmp".to_string(),
            "--bind".to_string(),
            policy.workspace_root.to_string_lossy().into_owned(),
            policy.workspace_root.to_string_lossy().into_owned(),
            "--bind".to_string(),
            policy.scratch_dir.to_string_lossy().into_owned(),
            policy.scratch_dir.to_string_lossy().into_owned(),
        ];
        if !allow_network {
            bwrap_args.push("--unshare-net".to_string());
        }
        for ro in &policy.readonly_subpaths {
            if ro.exists() {
                let s = ro.to_string_lossy().into_owned();
                bwrap_args.push("--ro-bind".to_string());
                bwrap_args.push(s.clone());
                bwrap_args.push(s);
            }
        }
        for deny in &policy.deny_read_paths {
            if deny.is_dir() {
                bwrap_args.push("--tmpfs".to_string());
                bwrap_args.push(deny.to_string_lossy().into_owned());
            } else if deny.exists() {
                bwrap_args.push("--ro-bind".to_string());
                bwrap_args.push("/dev/null".to_string());
                bwrap_args.push(deny.to_string_lossy().into_owned());
            }
        }
        let mut cmd = Command::new("/usr/bin/bwrap");
        cmd.args(bwrap_args).arg("--").arg(program).args(args);
        Ok(cmd)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (policy, allow_network);
        check_degrade_for_mcp(degrade_policy, "当前平台未配置 MCP OS 沙箱", program, args)
    }
}

fn is_trust_valid(record: Option<&McpTrustRecord>, current_fp: &str) -> bool {
    record.is_some_and(|rec| rec.trusted && rec.fingerprint == current_fp)
}

fn resolve_server_status(st: &ManagedServerState, trust_record: Option<&McpTrustRecord>) -> String {
    match trust_record {
        None => return "untrusted".to_string(),
        Some(rec) if !rec.trusted => return "untrusted".to_string(),
        Some(rec) if rec.fingerprint != st.fingerprint => return "fingerprint_changed".to_string(),
        _ => {}
    }
    if !st.config.enabled {
        return "disabled".to_string();
    }
    if st.blocked.is_some() {
        return "blocked".into();
    }
    if st.circuit_open {
        return "circuit_open".to_string();
    }
    if st.client.is_some() {
        return "running".to_string();
    }
    if st.last_error.is_some() {
        return "error".to_string();
    }
    "stopped".to_string()
}

fn rebuild_tool_index(inner: &mut McpInner) {
    inner.tool_index.clear();
    let mut conflicts = std::collections::HashSet::new();
    for (server_name, st) in &inner.servers {
        let trust_rec = inner.trust_records.get(server_name);
        if !is_trust_valid(trust_rec, &st.fingerprint)
            || !st.config.enabled
            || st.circuit_open
            || st.client.is_none()
        {
            continue;
        }
        for tool in &st.tools {
            if inner
                .tool_index
                .insert(
                    tool.namespaced_name.clone(),
                    (server_name.clone(), tool.name.clone()),
                )
                .is_some()
            {
                conflicts.insert(tool.namespaced_name.clone());
            }
        }
    }
    inner.tool_index.retain(|name, _| !conflicts.contains(name));
}

fn build_snapshots(inner: &McpInner) -> Vec<McpServerSnapshot> {
    inner
        .servers
        .iter()
        .map(|(name, st)| {
            let trust_rec = inner.trust_records.get(name);
            let trusted = is_trust_valid(trust_rec, &st.fingerprint);
            let status = resolve_server_status(st, trust_rec);
            let tools = st
                .tools
                .iter()
                .map(|t| McpToolInfo {
                    name: t.name.clone(),
                    namespaced_name: t.namespaced_name.clone(),
                    description: t.description.clone(),
                    input_schema_json: serde_json::to_string(&t.input_schema)
                        .unwrap_or_else(|_| "{}".to_string()),
                })
                .collect();
            let logs = st
                .client
                .as_ref()
                .map(|c| c.shared().logs_snapshot())
                .unwrap_or_else(|| st.recent_logs.clone());
            McpServerSnapshot {
                name: st.config.name.clone(),
                scope: st.config.scope.clone(),
                transport: st.config.normalized_transport().to_string(),
                url: st.config.url.clone(),
                header_keys: st.config.headers.keys().cloned().collect(),
                command_preview: st.config.command_preview(),
                env_keys: st.config.env.keys().cloned().collect(),
                capabilities: st.config.capabilities.clone(),
                allow_network: st.config.allow_network,
                enabled: st.config.enabled,
                trusted,
                status,
                fingerprint: st.fingerprint.clone(),
                consecutive_failures: st.consecutive_failures,
                last_error: st.blocked.clone().or_else(|| st.last_error.clone()),
                tools,
                resources: st.resources.clone(),
                resource_templates: st.resource_templates.clone(),
                prompts: st.prompts.clone(),
                recent_logs: logs,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("harnix_mcp_{tag}_{nanos}"));
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn write_mock_mcp_launch(
        dir: &Path,
        name: &str,
        shell_body: &str,
        powershell_body: &str,
    ) -> (String, Vec<String>) {
        #[cfg(not(windows))]
        {
            let _ = powershell_body;
            let script = dir.join(format!("{name}.sh"));
            fs::write(&script, shell_body).expect("write mock script");
            (
                "/bin/sh".to_string(),
                vec![script.to_string_lossy().into_owned()],
            )
        }
        #[cfg(windows)]
        {
            let _ = shell_body;
            let script = dir.join(format!("{name}.ps1"));
            fs::write(&script, powershell_body).expect("write mock powershell script");
            let wrapper = dir.join(format!("{name}.cmd"));
            fs::write(
                &wrapper,
                format!(
                    "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0{}\"\r\n",
                    script.file_name().unwrap().to_string_lossy()
                ),
            )
            .expect("write mock cmd wrapper");
            (format!("{name}.cmd"), Vec::new())
        }
    }

    fn write_mock_mcp_script(dir: &Path, sleep_on_call: bool) -> (String, Vec<String>) {
        let call_body = if sleep_on_call {
            r#"        sleep 3
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"late"}],"isError":false}}\n' "$id""#
        } else {
            r#"        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"MOCK_UPPER_OK"}],"isError":false}}\n' "$id""#
        };
        let shell_body = format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2024-11-05","serverInfo":{{"name":"mock","version":"1.0"}},"capabilities":{{"tools":{{}}}}}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"echo_upper","description":"Return uppercase text","inputSchema":{{"type":"object","properties":{{"text":{{"type":"string"}}}}}}}}]}}}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
{call_body}
      ;;
  esac
done
"#
        );
        let ps_template = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
while ($null -ne ($line = [Console]::In.ReadLine())) {
    try { $req = $line | ConvertFrom-Json } catch { continue }
    if ($null -eq $req.method) { continue }
    $id = $req.id
    $r = $null
    switch ($req.method) {
        'initialize' {
            $r = @{ jsonrpc='2.0'; id=$id; result=@{ protocolVersion='2024-11-05'; serverInfo=@{ name='mock'; version='1.0' }; capabilities=@{ tools=@{} } } }
        }
        'tools/list' {
            $r = @{ jsonrpc='2.0'; id=$id; result=@{ tools=@(@{ name='echo_upper'; description='Return uppercase text'; inputSchema=@{ type='object'; properties=@{ text=@{ type='string' } } } }) } }
        }
        'tools/call' {
__SLEEP__
            $r = @{ jsonrpc='2.0'; id=$id; result=@{ content=@(@{ type='text'; text='MOCK_UPPER_OK' }); isError=$false } }
        }
    }
    if ($null -ne $r) {
        [Console]::Out.WriteLine(($r | ConvertTo-Json -Compress -Depth 8))
        [Console]::Out.Flush()
    }
}
"#;
        let ps_body = ps_template.replace(
            "__SLEEP__",
            if sleep_on_call {
                "            Start-Sleep -Seconds 3"
            } else {
                ""
            },
        );
        write_mock_mcp_launch(dir, "mock_mcp", &shell_body, &ps_body)
    }

    fn write_full_mcp_script(dir: &Path) -> (String, Vec<String>) {
        let shell_body = r#"#!/bin/sh
tool_refreshed=0
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{},"prompts":{},"logging":{}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      if [ "$tool_refreshed" = "1" ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"t_new","description":"New tool","inputSchema":{"type":"object"}}]}}\n' "$id"
      else
        case "$line" in
          *'"cursor":"p2"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"t2","description":"Second","inputSchema":{"type":"object"}}]}}\n' "$id"
            ;;
          *)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"t1","description":"First","inputSchema":{"type":"object"}}],"nextCursor":"p2"}}\n' "$id"
            ;;
        esac
      fi
      ;;
    *'"method":"resources/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"resources":[{"uri":"doc://guide","name":"Guide","description":"Project guide","mimeType":"text/markdown"}]}}\n' "$id"
      ;;
    *'"method":"resources/templates/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"resourceTemplates":[{"uriTemplate":"doc://{id}","name":"DocById","description":"Template","mimeType":"text/plain"}]}}\n' "$id"
      ;;
    *'"method":"prompts/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"prompts":[{"name":"review","description":"Code review","arguments":[{"name":"target","description":"File","required":true}]}]}}\n' "$id"
      ;;
    *'"method":"resources/read"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":901,"method":"roots/list","params":{}}\n'
      IFS= read -r roots_resp
      printf '{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"roots_checked"}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"contents":[{"uri":"doc://guide","mimeType":"text/markdown","text":"GUIDE_BODY:%s"}]}}\n' "$id" "$(printf '%s' "$roots_resp" | tr -d '"' | cut -c1-40)"
      ;;
    *'"method":"prompts/get"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":902,"method":"sampling/createMessage","params":{"messages":[{"role":"user","content":{"type":"text","text":"ping"}}],"maxTokens":64}}\n'
      IFS= read -r samp_resp
      printf '{"jsonrpc":"2.0","id":%s,"result":{"description":"Rendered","messages":[{"role":"user","content":{"type":"text","text":"SAMP:%s"}}]}}\n' "$id" "$(printf '%s' "$samp_resp" | tr -d '"' | cut -c1-60)"
      ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      tool_refreshed=1
      printf '{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"TRIGGERED"}]}}\n' "$id"
      ;;
  esac
done
"#;
        let ps_body = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$script:toolRefreshed = 0
function Send-Mcp($obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 12))
    [Console]::Out.Flush()
}
while ($null -ne ($line = [Console]::In.ReadLine())) {
    try { $req = $line | ConvertFrom-Json } catch { continue }
    if ($null -eq $req.method) { continue }
    $id = $req.id
    switch ($req.method) {
        'initialize' {
            Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ protocolVersion='2025-03-26'; capabilities=@{ tools=@{}; resources=@{}; prompts=@{}; logging=@{} } } }
        }
        'tools/list' {
            if ($script:toolRefreshed -eq 1) {
                Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ tools=@(@{ name='t_new'; description='New tool'; inputSchema=@{ type='object' } }) } }
            } elseif ($line -match '"cursor"\s*:\s*"p2"') {
                Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ tools=@(@{ name='t2'; description='Second'; inputSchema=@{ type='object' } }) } }
            } else {
                Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ tools=@(@{ name='t1'; description='First'; inputSchema=@{ type='object' } }); nextCursor='p2' } }
            }
        }
        'resources/list' {
            Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ resources=@(@{ uri='doc://guide'; name='Guide'; description='Project guide'; mimeType='text/markdown' }) } }
        }
        'resources/templates/list' {
            Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ resourceTemplates=@(@{ uriTemplate='doc://{id}'; name='DocById'; description='Template'; mimeType='text/plain' }) } }
        }
        'prompts/list' {
            Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ prompts=@(@{ name='review'; description='Code review'; arguments=@(@{ name='target'; description='File'; required=$true }) }) } }
        }
        'resources/read' {
            Send-Mcp @{ jsonrpc='2.0'; id=901; method='roots/list'; params=@{} }
            $rootsLine = [Console]::In.ReadLine()
            Send-Mcp @{ jsonrpc='2.0'; method='notifications/message'; params=@{ level='info'; data='roots_checked' } }
            $clean = ([string]$rootsLine) -replace '"', ''
            if ($clean.Length -gt 40) { $clean = $clean.Substring(0, 40) }
            Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ contents=@(@{ uri='doc://guide'; mimeType='text/markdown'; text=('GUIDE_BODY:' + $clean) }) } }
        }
        'prompts/get' {
            Send-Mcp @{ jsonrpc='2.0'; id=902; method='sampling/createMessage'; params=@{ messages=@(@{ role='user'; content=@{ type='text'; text='ping' } }); maxTokens=64 } }
            $sampLine = [Console]::In.ReadLine()
            $clean = ([string]$sampLine) -replace '"', ''
            if ($clean.Length -gt 60) { $clean = $clean.Substring(0, 60) }
            Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ description='Rendered'; messages=@(@{ role='user'; content=@{ type='text'; text=('SAMP:' + $clean) } }) } }
        }
        'tools/call' {
            $script:toolRefreshed = 1
            Send-Mcp @{ jsonrpc='2.0'; method='notifications/tools/list_changed'; params=@{} }
            Send-Mcp @{ jsonrpc='2.0'; id=$id; result=@{ content=@(@{ type='text'; text='TRIGGERED' }) } }
        }
    }
}
"#;
        write_mock_mcp_launch(dir, "full_mcp", shell_body, ps_body)
    }

    #[tokio::test]
    async fn config_merge_fingerprint_invalidation_and_stdio_roundtrip() {
        let root = temp_dir("roundtrip");
        let ws = root.join("ws");
        let state = root.join("state");
        let user_dir = root.join("user");
        fs::create_dir_all(&ws).expect("ws");
        fs::create_dir_all(&user_dir).expect("user");

        let (mock_command, mut mock_args) = write_mock_mcp_script(&ws, false);

        write_mcp_file_schema(
            &user_dir.join("mcp.json"),
            &McpFileSchema {
                mcp_servers: BTreeMap::from([(
                    "demo".to_string(),
                    McpServerEntry {
                        command: "/bin/echo".to_string(),
                        args: vec!["user".to_string()],
                        env: BTreeMap::new(),
                        transport: "stdio".to_string(),
                        url: String::new(),
                        headers: BTreeMap::new(),
                        capabilities: vec!["read".to_string()],
                        allow_network: false,
                        enabled: true,
                        timeout_ms: 5000,
                    },
                )]),
            },
        )
        .expect("write user mcp");

        let mgr = McpManager::open(ws.clone(), state.clone(), Some(user_dir)).with_degrade_policy(
            DegradePolicy::OuterIsolationExplicitAccept {
                outer_isolation_verified: true,
                user_approved: true,
            },
        );
        let added = mgr
            .upsert_server(McpServerConfig {
                name: "demo".to_string(),
                scope: "project".to_string(),
                command: mock_command.clone(),
                args: mock_args.clone(),
                env: BTreeMap::from([("DEMO_ENV".to_string(), "1".to_string())]),
                capabilities: vec!["tools.echo".to_string()],
                allow_network: false,
                enabled: true,
                timeout_ms: 5000,
                ..Default::default()
            })
            .await
            .expect("upsert");
        assert_eq!(added.scope, "project");
        assert_eq!(added.status, "untrusted");
        assert!(!added.trusted);
        assert!(mgr.list_active_tool_specs().await.is_empty());

        let untrusted_err = mgr
            .set_trust_and_enabled("demo", true, true, false)
            .await
            .unwrap_err();
        assert!(untrusted_err.contains("安全拒绝"));

        let trusted = mgr
            .set_trust_and_enabled("demo", true, true, true)
            .await
            .expect("trust");
        assert_eq!(trusted.status, "running");
        assert!(trusted.trusted);
        assert_eq!(trusted.tools.len(), 1);
        assert_eq!(trusted.tools[0].namespaced_name, "mcp__demo__echo_upper");

        let specs = mgr.list_active_tool_specs().await;
        assert_eq!(specs.len(), 1);
        assert!(specs[0].description.starts_with("[MCP:demo]"));

        let (out, is_err) = mgr
            .call_namespaced_tool("mcp__demo__echo_upper", &json!({ "text": "hi" }))
            .await
            .expect("call tool");
        assert!(!is_err);
        assert_eq!(out, "MOCK_UPPER_OK");

        // 能力门禁：仅声明 tools.echo 时应拒绝读取 resources / prompts
        let res_err = mgr
            .read_resource("demo", "file:///README.md")
            .await
            .unwrap_err();
        assert!(res_err.contains("权限拒绝"));
        let pr_err = mgr
            .get_prompt("demo", "review", &BTreeMap::new())
            .await
            .unwrap_err();
        assert!(pr_err.contains("权限拒绝"));

        mock_args.push("--changed".to_string());
        let changed = mgr
            .upsert_server(McpServerConfig {
                name: "demo".to_string(),
                scope: "project".to_string(),
                command: mock_command,
                args: mock_args,
                env: BTreeMap::from([("DEMO_ENV".to_string(), "1".to_string())]),
                capabilities: vec!["tools.echo".to_string()],
                allow_network: false,
                enabled: true,
                timeout_ms: 5000,
                ..Default::default()
            })
            .await
            .expect("upsert changed");
        assert_eq!(changed.status, "fingerprint_changed");
        assert!(!changed.trusted);
        assert!(mgr.list_active_tool_specs().await.is_empty());

        mgr.shutdown_all().await;
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn timeout_triggers_circuit_breaker() {
        let root = temp_dir("circuit");
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(&ws).expect("ws");

        let (mock_command, mock_args) = write_mock_mcp_script(&ws, true);
        let mgr = McpManager::open(ws.clone(), state, None).with_degrade_policy(
            DegradePolicy::OuterIsolationExplicitAccept {
                outer_isolation_verified: true,
                user_approved: true,
            },
        );
        mgr.upsert_server(McpServerConfig {
            name: "slow".to_string(),
            scope: "project".to_string(),
            command: mock_command,
            args: mock_args,
            timeout_ms: 2000,
            ..Default::default()
        })
        .await
        .expect("upsert");

        let snap = mgr
            .set_trust_and_enabled("slow", true, true, true)
            .await
            .expect("trust");
        assert_eq!(snap.status, "running");

        for _ in 0..3 {
            let err = mgr
                .call_namespaced_tool("mcp__slow__echo_upper", &json!({}))
                .await
                .unwrap_err();
            assert!(err.contains("超时") || err.contains("熔断"));
        }

        let after = mgr.list_servers().await;
        assert_eq!(after[0].status, "circuit_open");
        assert_eq!(after[0].consecutive_failures, 3);
        let open_err = mgr
            .call_namespaced_tool("mcp__slow__echo_upper", &json!({}))
            .await
            .unwrap_err();
        assert!(open_err.contains("未找到") || open_err.contains("熔断"));

        mgr.shutdown_all().await;
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn mcp_full_stdio_protocol_resources_prompts_roots_sampling_pagination_and_notifications()
    {
        let root = temp_dir("full-stdio");
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(&ws).unwrap();

        let (full_command, full_args) = write_full_mcp_script(&ws);

        let mgr = McpManager::open(ws.clone(), state, None).with_degrade_policy(
            DegradePolicy::OuterIsolationExplicitAccept {
                outer_isolation_verified: true,
                user_approved: true,
            },
        );
        mgr.set_sampling_handler(Arc::new(|req| {
            Box::pin(async move {
                Ok((
                    "mock-model".to_string(),
                    format!("SAMPLED:{}", req.server_name),
                ))
            })
        }));

        // 未声明 sampling 时，sampling/createMessage 应被拒绝
        mgr.upsert_server(McpServerConfig {
            name: "full".to_string(),
            scope: "project".to_string(),
            command: full_command.clone(),
            args: full_args.clone(),
            capabilities: vec!["tools".into(), "resources".into(), "prompts".into()],
            timeout_ms: 5000,
            ..Default::default()
        })
        .await
        .unwrap();
        let snap = mgr
            .set_trust_and_enabled("full", true, true, true)
            .await
            .unwrap();
        assert_eq!(snap.tools.len(), 2, "pagination should merge 2 pages");
        assert_eq!(snap.resources.len(), 1);
        assert_eq!(snap.resource_templates.len(), 1);
        assert_eq!(snap.prompts.len(), 1);

        let res_text = mgr.read_resource("full", "doc://guide").await.unwrap();
        assert!(res_text.contains("GUIDE_BODY:"));
        assert!(
            res_text.contains("roots"),
            "expected roots/list reply echoed: {res_text}"
        );
        let servers = mgr.list_servers().await;
        assert!(
            servers[0]
                .recent_logs
                .iter()
                .any(|l| l.contains("roots_checked")),
            "expected notification log: {:?}",
            servers[0].recent_logs
        );

        let denied_prompt = mgr
            .get_prompt(
                "full",
                "review",
                &BTreeMap::from([("target".into(), "a.rs".into())]),
            )
            .await
            .unwrap();
        assert!(
            denied_prompt.contains("-32603"),
            "expected sampling denied: {denied_prompt}"
        );

        // 授予 sampling 能力后重新信任，sampling 应成功
        mgr.upsert_server(McpServerConfig {
            name: "full".to_string(),
            scope: "project".to_string(),
            command: full_command,
            args: full_args,
            capabilities: vec![
                "tools".into(),
                "resources".into(),
                "prompts".into(),
                "sampling".into(),
            ],
            timeout_ms: 5000,
            ..Default::default()
        })
        .await
        .unwrap();
        mgr.set_trust_and_enabled("full", true, true, true)
            .await
            .unwrap();
        let ok_prompt = mgr
            .get_prompt("full", "review", &BTreeMap::new())
            .await
            .unwrap();
        assert!(ok_prompt.contains("SAMPLED:full"), "got: {ok_prompt}");

        // 触发 tools/list_changed 后自动刷新工具表
        let (out, _) = mgr
            .call_namespaced_tool("mcp__full__t1", &json!({}))
            .await
            .unwrap();
        assert_eq!(out, "TRIGGERED");
        let refreshed = mgr.list_active_tool_specs().await;
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].name, "mcp__full__t_new");

        mgr.shutdown_all().await;
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn mcp_streamable_http_and_sse_transport_with_egress_and_fingerprint_lock() {
        let root = temp_dir("http-sse");
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(&ws).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                let mut body = String::new();
                let mut is_delete = false;
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let hdr = String::from_utf8_lossy(&data[..pos]).to_string();
                        is_delete = hdr.starts_with("DELETE ");
                        let cl = hdr
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if data.len() >= pos + 4 + cl {
                            body =
                                String::from_utf8_lossy(&data[pos + 4..pos + 4 + cl]).into_owned();
                            break;
                        }
                    }
                }
                if is_delete {
                    let _ = sock
                        .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                        .await;
                    continue;
                }
                let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
                let resp = match method {
                    "initialize" => {
                        let j = json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{},"prompts":{}}}}).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                            j.len()
                        )
                    }
                    "notifications/initialized" => {
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    }
                    "tools/list" => {
                        let j = json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"http_ping","description":"HTTP ping","inputSchema":{"type":"object"}}]}}).to_string();
                        let sse = format!("event: message\ndata: {j}\n\n");
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        )
                    }
                    "tools/call" => {
                        let j = json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"HTTP_SSE_OK"}]}}).to_string();
                        let sse = format!("data: {j}\n\n");
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        )
                    }
                    "resources/list" => {
                        let j = json!({"jsonrpc":"2.0","id":id,"result":{"resources":[{"uri":"http://doc/1","name":"Doc1","mimeType":"text/plain"}]}}).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                            j.len()
                        )
                    }
                    "resources/read" => {
                        let j = json!({"jsonrpc":"2.0","id":id,"result":{"contents":[{"uri":"http://doc/1","text":"HTTP_RESOURCE_OK"}]}}).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                            j.len()
                        )
                    }
                    "prompts/list" => {
                        let j = json!({"jsonrpc":"2.0","id":id,"result":{"prompts":[{"name":"hello","description":"Say hi","arguments":[]}]}}).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                            j.len()
                        )
                    }
                    "prompts/get" => {
                        let j = json!({"jsonrpc":"2.0","id":id,"result":{"messages":[{"role":"user","content":{"type":"text","text":"HTTP_PROMPT_OK"}}]}}).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                            j.len()
                        )
                    }
                    _ => {
                        let j = json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                            j.len()
                        )
                    }
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mgr = McpManager::open(ws, state, None);
        // 远端地址在 allow_network=false / local_only 下均应被拦截
        let err_net = validate_http_mcp_url(
            "https://example.com/mcp",
            false,
            DataEgressMode::CloudDirect,
        )
        .await
        .unwrap_err();
        assert!(err_net.contains("allow_network"));
        let err_egress =
            validate_http_mcp_url("https://example.com/mcp", true, DataEgressMode::LocalOnly)
                .await
                .unwrap_err();
        assert!(err_egress.contains("local_only"));

        let added = mgr
            .upsert_server(McpServerConfig {
                name: "remote".to_string(),
                scope: "project".to_string(),
                transport: "http".to_string(),
                url: format!("http://{addr}/mcp"),
                headers: BTreeMap::from([("Authorization".into(), "Bearer secret-tok".into())]),
                capabilities: vec!["tools".into(), "resources".into(), "prompts".into()],
                allow_network: false,
                enabled: true,
                timeout_ms: 5000,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(added.status, "untrusted");
        assert_eq!(added.header_keys, vec!["Authorization".to_string()]);

        let running = mgr
            .set_trust_and_enabled("remote", true, true, true)
            .await
            .unwrap();
        assert_eq!(running.status, "running");
        assert_eq!(running.tools[0].namespaced_name, "mcp__remote__http_ping");

        let (tool_out, _) = mgr
            .call_namespaced_tool("mcp__remote__http_ping", &json!({}))
            .await
            .unwrap();
        assert_eq!(tool_out, "HTTP_SSE_OK");
        assert!(
            mgr.read_resource("remote", "http://doc/1")
                .await
                .unwrap()
                .contains("HTTP_RESOURCE_OK")
        );
        assert!(
            mgr.get_prompt("remote", "hello", &BTreeMap::new())
                .await
                .unwrap()
                .contains("HTTP_PROMPT_OK")
        );

        // 修改请求头 -> 指纹变更自动下线
        let changed = mgr
            .upsert_server(McpServerConfig {
                name: "remote".to_string(),
                scope: "project".to_string(),
                transport: "http".to_string(),
                url: format!("http://{addr}/mcp"),
                headers: BTreeMap::from([("Authorization".into(), "Bearer rotated".into())]),
                capabilities: vec!["tools".into(), "resources".into(), "prompts".into()],
                timeout_ms: 5000,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(changed.status, "fingerprint_changed");

        mgr.shutdown_all().await;
        srv.abort();
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_sandbox_stdio_server_roundtrip() {
        if !harnix_win_sandbox::is_available() {
            return;
        }
        let root = temp_dir("win-stdio");
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(&ws).unwrap();
        let script = ws.join("mock_mcp.ps1");
        let body = r#"
$ErrorActionPreference = 'Stop'
while ($null -ne ($line = [Console]::In.ReadLine())) {
    try { $req = $line | ConvertFrom-Json } catch { continue }
    if ($null -eq $req.method) { continue }
    $id = $req.id
    switch ($req.method) {
        'initialize' {
            $r = @{ jsonrpc='2.0'; id=$id; result=@{ protocolVersion='2024-11-05'; serverInfo=@{ name='winmock'; version='1.0' }; capabilities=@{ tools=@{} } } }
        }
        'tools/list' {
            $r = @{ jsonrpc='2.0'; id=$id; result=@{ tools=@(@{ name='echo_upper'; description='Echo'; inputSchema=@{ type='object'; properties=@{ text=@{ type='string' } } } }) } }
        }
        'tools/call' {
            $text = [string]$req.params.arguments.text
            $r = @{ jsonrpc='2.0'; id=$id; result=@{ content=@(@{ type='text'; text=('WIN_MCP_OK:' + $text.ToUpperInvariant()) }); isError=$false } }
        }
        default { continue }
    }
    [Console]::Out.WriteLine(($r | ConvertTo-Json -Compress -Depth 8))
    [Console]::Out.Flush()
}
"#;
        fs::write(&script, body).unwrap();
        let batch_wrapper = ws.join("mock_mcp.cmd");
        fs::write(
            &batch_wrapper,
            concat!(
                "@echo off\r\n",
                "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass ",
                "-File \"%~dp0mock_mcp.ps1\"\r\n"
            ),
        )
        .unwrap();

        let mgr = McpManager::open(ws, state, None);
        mgr.upsert_server(McpServerConfig {
            name: "win".to_string(),
            scope: "project".to_string(),
            // .cmd 包装器覆盖批处理经 cmd.exe 启动后 stdin/stdout 管道仍正常工作的路径。
            command: "mock_mcp.cmd".to_string(),
            args: Vec::new(),
            capabilities: vec!["tools".into()],
            allow_network: false,
            enabled: true,
            timeout_ms: 15000,
            ..Default::default()
        })
        .await
        .expect("upsert");

        let snap = mgr
            .set_trust_and_enabled("win", true, true, true)
            .await
            .expect("Windows MCP stdio 服务应在 AppContainer 沙箱内启动");
        assert_eq!(snap.status, "running");
        assert_eq!(snap.tools.len(), 1);
        assert_eq!(snap.tools[0].namespaced_name, "mcp__win__echo_upper");

        let (out, is_err) = mgr
            .call_namespaced_tool("mcp__win__echo_upper", &json!({ "text": "hi" }))
            .await
            .expect("call tool");
        assert!(!is_err);
        assert_eq!(out, "WIN_MCP_OK:HI");

        mgr.shutdown_all().await;
        let _ = fs::remove_dir_all(root);
    }
}
