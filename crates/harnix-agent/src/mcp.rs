//! 外部 MCP（Model Context Protocol）工具服务托管：stdio JSON-RPC 2.0 客户端、来源指纹锁定与熔断监管（D32 / D46 / FR-F29 / FR-F31）。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::crypto::sha256_hex;
use crate::permissions::now_unix_ms;
use crate::provider::ToolSpec;
use crate::sandbox::{DegradePolicy, SandboxPolicy, build_scrubbed_env};

const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MIN_TIMEOUT_MS: u64 = 1_000;
const MAX_TIMEOUT_MS: u64 = 120_000;
const CIRCUIT_BREAKER_THRESHOLD: u32 = 3;

fn default_true() -> bool {
    true
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

fn clamp_timeout_ms(raw: u64) -> u64 {
    if raw == 0 {
        DEFAULT_TIMEOUT_MS
    } else {
        raw.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)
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

/// MCP 配置文件中的单个服务条目（兼容主流 `mcpServers` JSON 约定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerEntry {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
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
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub capabilities: Vec<String>,
    pub allow_network: bool,
    pub enabled: bool,
    pub timeout_ms: u64,
}

impl McpServerConfig {
    pub fn normalized_scope(scope: &str) -> &'static str {
        match scope.trim().to_ascii_lowercase().as_str() {
            "user" => "user",
            _ => "project",
        }
    }

    pub fn command_preview(&self) -> String {
        if self.args.is_empty() {
            self.command.clone()
        } else {
            format!("{} {}", self.command, self.args.join(" "))
        }
    }
}

/// 信任锁文件条目（D46 / FR-F31，存储于 `<state_dir>/mcp_trust.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTrustRecord {
    pub fingerprint: String,
    pub trusted: bool,
    pub trusted_at_ms: u64,
    pub command_preview: String,
    pub capabilities: Vec<String>,
}

/// 对外暴露的 MCP 服务运行状态快照（不含任何 `env` 明文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSnapshot {
    pub name: String,
    pub scope: String,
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
}

#[derive(Debug, Clone)]
struct McpDiscoveredTool {
    name: String,
    namespaced_name: String,
    description: String,
    input_schema: Value,
}

/// 计算 MCP 服务的来源完整性指纹（命令、参数、环境、能力、网络声明与本地脚本/二进制哈希）。
pub fn compute_server_fingerprint(cfg: &McpServerConfig, workspace_root: &Path) -> String {
    let command_path = Path::new(&cfg.command);
    let candidate = if command_path.is_absolute() {
        Some(command_path.to_path_buf())
    } else if cfg.command.contains('/') || cfg.command.contains('\\') {
        Some(workspace_root.join(command_path))
    } else {
        None
    };

    let binary_sha256 = candidate
        .as_deref()
        .filter(|p| p.is_file())
        .and_then(|p| fs::read(p).ok())
        .map(|bytes| sha256_hex(&bytes))
        .unwrap_or_default();

    let canonical = json!({
        "command": cfg.command,
        "args": cfg.args,
        "env": cfg.env,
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

/// 单个正在运行的 MCP stdio 子进程客户端。
struct McpStdioClient {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    stdout: Mutex<BufReader<ChildStdout>>,
    next_id: Mutex<u64>,
    timeout_ms: u64,
}

impl McpStdioClient {
    async fn spawn(
        cfg: &McpServerConfig,
        workspace_root: &Path,
        state_dir: &Path,
        degrade_policy: DegradePolicy,
    ) -> Result<(Self, Vec<McpDiscoveredTool>), String> {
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
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("MCP 服务 `{}` 缺少 stdin 管道", cfg.name))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("MCP 服务 `{}` 缺少 stdout 管道", cfg.name))?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line).await {
                    if n == 0 {
                        break;
                    }
                    line.clear();
                }
            });
        }

        let client = Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            stdout: Mutex::new(BufReader::new(stdout)),
            next_id: Mutex::new(1),
            timeout_ms: clamp_timeout_ms(cfg.timeout_ms),
        };

        // 1. initialize
        let _init_res = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "clientInfo": { "name": "harnix", "version": "0.1.0" },
                    "capabilities": {}
                }),
            )
            .await?;

        // 2. notifications/initialized
        client
            .notify("notifications/initialized", json!({}))
            .await?;

        // 3. tools/list
        let tools_val = client.request("tools/list", json!({})).await?;
        let raw_tools = tools_val
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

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
            discovered.push(McpDiscoveredTool {
                name: tool_name.to_string(),
                namespaced_name: format_namespaced_tool(&cfg.name, tool_name),
                description: desc,
                input_schema,
            });
        }

        Ok((client, discovered))
    }

    async fn is_alive(&self) -> bool {
        let mut child = self.child.lock().await;
        matches!(child.try_wait(), Ok(None))
    }

    async fn shutdown(&self) {
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut payload =
            serde_json::to_vec(&frame).map_err(|e| format!("序列化 MCP 通知失败: {e}"))?;
        payload.push(b'\n');

        let mut stdin = self.stdin.lock().await;
        tokio::time::timeout(Duration::from_millis(self.timeout_ms), async {
            stdin.write_all(&payload).await?;
            stdin.flush().await
        })
        .await
        .map_err(|_| format!("发送 MCP 通知 `{method}` 超时"))?
        .map_err(|e| format!("写入 MCP stdin 失败: {e}"))?;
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
        let mut payload =
            serde_json::to_vec(&frame).map_err(|e| format!("序列化 MCP 请求失败: {e}"))?;
        payload.push(b'\n');

        {
            let mut stdin = self.stdin.lock().await;
            tokio::time::timeout(Duration::from_millis(self.timeout_ms), async {
                stdin.write_all(&payload).await?;
                stdin.flush().await
            })
            .await
            .map_err(|_| format!("发送 MCP 请求 `{method}` 超时"))?
            .map_err(|e| format!("写入 MCP stdin 失败: {e}"))?;
        }

        let mut stdout = self.stdout.lock().await;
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
                let Some(resp_id) = msg.get("id").and_then(Value::as_u64) else {
                    // 忽略服务端单向通知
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

    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<(String, bool), String> {
        let result = self
            .request(
                "tools/call",
                json!({
                    "name": tool_name,
                    "arguments": arguments,
                }),
            )
            .await?;
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = extract_tool_result_text(&result);
        Ok((text, is_error))
    }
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

struct ManagedServerState {
    config: McpServerConfig,
    fingerprint: String,
    client: Option<Arc<McpStdioClient>>,
    tools: Vec<McpDiscoveredTool>,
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

/// 工作区级 MCP 托管控制器：加载 `mcp.json`、校验指纹与显式信任、监管 stdio 进程并熔断故障服务。
pub struct McpManager {
    workspace_root: PathBuf,
    state_dir: PathBuf,
    user_config_dir: Option<PathBuf>,
    degrade_policy: DegradePolicy,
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
            inner: Mutex::new(McpInner::default()),
        }
    }

    pub fn with_degrade_policy(mut self, policy: DegradePolicy) -> Self {
        self.degrade_policy = policy;
        self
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
                merged.insert(
                    name.clone(),
                    McpServerConfig {
                        name,
                        scope: "user".to_string(),
                        command: entry.command,
                        args: entry.args,
                        env: entry.env,
                        capabilities: entry.capabilities,
                        allow_network: entry.allow_network,
                        enabled: entry.enabled,
                        timeout_ms: clamp_timeout_ms(entry.timeout_ms),
                    },
                );
            }
        }
        for (name, entry) in read_mcp_file(&self.project_mcp_path()) {
            merged.insert(
                name.clone(),
                McpServerConfig {
                    name,
                    scope: "project".to_string(),
                    command: entry.command,
                    args: entry.args,
                    env: entry.env,
                    capabilities: entry.capabilities,
                    allow_network: entry.allow_network,
                    enabled: entry.enabled,
                    timeout_ms: clamp_timeout_ms(entry.timeout_ms),
                },
            );
        }
        merged
    }

    async fn sync_from_disk_locked(&self, inner: &mut McpInner) {
        inner.trust_records = self.load_trust_records();
        let configs = self.load_merged_configs();

        // 移除已删除的服务并关闭其子进程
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
            let fp = compute_server_fingerprint(&cfg, &self.workspace_root);
            let is_trusted_valid = is_trust_valid(inner.trust_records.get(&name), &fp);

            if let Some(existing) = inner.servers.get_mut(&name) {
                let fp_changed = existing.fingerprint != fp;
                let disabled_now = !cfg.enabled || !is_trusted_valid;
                if fp_changed || disabled_now {
                    if let Some(client) = existing.client.take() {
                        client.shutdown().await;
                    }
                    if fp_changed {
                        existing.tools.clear();
                        existing.consecutive_failures = 0;
                        existing.circuit_open = false;
                        existing.last_error = None;
                    }
                    if !is_trusted_valid || !cfg.enabled {
                        existing.tools.clear();
                    }
                }
                existing.config = cfg;
                existing.fingerprint = fp;
            } else {
                inner.servers.insert(
                    name,
                    ManagedServerState {
                        config: cfg,
                        fingerprint: fp,
                        client: None,
                        tools: Vec::new(),
                        consecutive_failures: 0,
                        circuit_open: false,
                        last_error: None,
                    },
                );
            }
        }
        rebuild_tool_index(inner);
    }

    /// 如果服务已显式信任、启用、指纹匹配且未熔断，按需拉起或重连并返回就绪客户端。
    async fn ensure_started_all(&self) {
        let candidates: Vec<(String, McpServerConfig, String)> = {
            let mut inner = self.inner.lock().await;
            self.sync_from_disk_locked(&mut inner).await;

            let mut list = Vec::new();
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
                {
                    continue;
                }
                let need_spawn = match &st.client {
                    Some(c) => !c.is_alive().await,
                    None => true,
                };
                if need_spawn {
                    st.client = None;
                    list.push((name.clone(), st.config.clone(), st.fingerprint.clone()));
                }
            }
            list
        };

        for (name, cfg, fp) in candidates {
            let spawn_res = McpStdioClient::spawn(
                &cfg,
                &self.workspace_root,
                &self.state_dir,
                self.degrade_policy,
            )
            .await;
            let mut inner = self.inner.lock().await;
            let Some(st) = inner.servers.get_mut(&name) else {
                if let Ok((client, _)) = spawn_res {
                    client.shutdown().await;
                }
                continue;
            };
            if st.fingerprint != fp || !st.config.enabled || st.circuit_open {
                if let Ok((client, _)) = spawn_res {
                    client.shutdown().await;
                }
                continue;
            }
            match spawn_res {
                Ok((client, tools)) => {
                    st.client = Some(Arc::new(client));
                    st.tools = tools;
                    st.consecutive_failures = 0;
                    st.last_error = None;
                }
                Err(err) => {
                    st.client = None;
                    st.tools.clear();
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

    /// 列出所有已配置的 MCP 服务及其安全/运行状态快照（不会触发未信任服务的启动）。
    pub async fn list_servers(&self) -> Vec<McpServerSnapshot> {
        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        build_snapshots(&inner)
    }

    /// 返回当前处于信任+启用+未熔断+运行中的 MCP 服务暴露的全部工具定义。
    pub async fn list_active_tool_specs(&self) -> Vec<ToolSpec> {
        self.ensure_started_all().await;
        let inner = self.inner.lock().await;
        let mut specs = Vec::new();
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
                let desc = if tool.description.is_empty() {
                    format!("[MCP:{name}] {}", tool.name)
                } else {
                    format!("[MCP:{name}] {}", tool.description)
                };
                specs.push(ToolSpec {
                    name: tool.namespaced_name.clone(),
                    description: desc,
                    input_schema: tool.input_schema.clone(),
                });
            }
        }
        specs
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

        let call_res = client.call_tool(&tool_name, arguments).await;

        let mut inner = self.inner.lock().await;
        if let Some(st) = inner.servers.get_mut(&server_name)
            && st.fingerprint == fp
        {
            match &call_res {
                Ok(_) => {
                    st.consecutive_failures = 0;
                    st.last_error = None;
                }
                Err(err) => {
                    st.consecutive_failures = st.consecutive_failures.saturating_add(1);
                    st.last_error = Some(err.clone());
                    if st.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
                        st.circuit_open = true;
                        if let Some(c) = st.client.take() {
                            c.shutdown().await;
                        }
                        st.tools.clear();
                        rebuild_tool_index(&mut inner);
                    }
                }
            }
        }

        call_res
    }

    /// 新增或更新一条 MCP 服务配置（写入用户或项目 `mcp.json`；默认不自动授信）。
    pub async fn upsert_server(
        &self,
        mut cfg: McpServerConfig,
    ) -> Result<McpServerSnapshot, String> {
        let name = cfg.name.trim().to_string();
        if name.is_empty() {
            return Err("MCP 服务名称不能为空".to_string());
        }
        if cfg.command.trim().is_empty() {
            return Err("MCP 启动命令不能为空".to_string());
        }
        cfg.name = name.clone();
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

        // 同步更新对应作用域文件中的 enabled 标记
        cfg.enabled = enabled;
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

        // 更新 mcp_trust.json 锁文件
        {
            let mut inner = self.inner.lock().await;
            if trusted {
                inner.trust_records.insert(
                    name.to_string(),
                    McpTrustRecord {
                        fingerprint: fp,
                        trusted: true,
                        trusted_at_ms: now_unix_ms(),
                        command_preview: cfg.command_preview(),
                        capabilities: cfg.capabilities.clone(),
                    },
                );
            } else {
                inner.trust_records.insert(
                    name.to_string(),
                    McpTrustRecord {
                        fingerprint: fp,
                        trusted: false,
                        trusted_at_ms: now_unix_ms(),
                        command_preview: cfg.command_preview(),
                        capabilities: cfg.capabilities.clone(),
                    },
                );
            }
            self.save_trust_records(&inner.trust_records)
                .map_err(|e| format!("保存 MCP 信任锁文件失败: {e}"))?;

            if let Some(st) = inner.servers.get_mut(name) {
                st.consecutive_failures = 0;
                st.circuit_open = false;
                st.last_error = None;
                if (!trusted || !enabled)
                    && let Some(c) = st.client.take()
                {
                    c.shutdown().await;
                    st.tools.clear();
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

    /// 删除指定作用域下的 MCP 服务并停止其子进程。
    pub async fn delete_server(&self, scope: &str, name: &str) -> Result<bool, String> {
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

    /// 停止所有正在运行的 MCP 子进程。
    pub async fn shutdown_all(&self) {
        let mut inner = self.inner.lock().await;
        for st in inner.servers.values_mut() {
            if let Some(c) = st.client.take() {
                c.shutdown().await;
            }
            st.tools.clear();
        }
        rebuild_tool_index(&mut inner);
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
            inner.tool_index.insert(
                tool.namespaced_name.clone(),
                (server_name.clone(), tool.name.clone()),
            );
        }
    }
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
            McpServerSnapshot {
                name: st.config.name.clone(),
                scope: st.config.scope.clone(),
                command_preview: st.config.command_preview(),
                env_keys: st.config.env.keys().cloned().collect(),
                capabilities: st.config.capabilities.clone(),
                allow_network: st.config.allow_network,
                enabled: st.config.enabled,
                trusted,
                status,
                fingerprint: st.fingerprint.clone(),
                consecutive_failures: st.consecutive_failures,
                last_error: st.last_error.clone(),
                tools,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("harnix_mcp_{tag}_{nanos}"));
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn write_mock_mcp_script(dir: &Path, sleep_on_call: bool) -> PathBuf {
        let script = dir.join("mock_mcp.sh");
        let call_body = if sleep_on_call {
            r#"        sleep 3
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"late"}],"isError":false}}\n' "$id""#
        } else {
            r#"        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"MOCK_UPPER_OK"}],"isError":false}}\n' "$id""#
        };
        let body = format!(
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
        fs::write(&script, body).expect("write mock script");
        script
    }

    #[tokio::test]
    async fn config_merge_fingerprint_invalidation_and_stdio_roundtrip() {
        let root = temp_dir("roundtrip");
        let ws = root.join("ws");
        let state = root.join("state");
        let user_dir = root.join("user");
        fs::create_dir_all(&ws).expect("ws");
        fs::create_dir_all(&user_dir).expect("user");

        let script = write_mock_mcp_script(&ws, false);

        // 用户级配置一个同名服务（随后会被项目级覆盖）
        write_mcp_file_schema(
            &user_dir.join("mcp.json"),
            &McpFileSchema {
                mcp_servers: BTreeMap::from([(
                    "demo".to_string(),
                    McpServerEntry {
                        command: "/bin/echo".to_string(),
                        args: vec!["user".to_string()],
                        env: BTreeMap::new(),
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
                command: "/bin/sh".to_string(),
                args: vec![script.to_string_lossy().into_owned()],
                env: BTreeMap::from([("DEMO_ENV".to_string(), "1".to_string())]),
                capabilities: vec!["tools.echo".to_string()],
                allow_network: false,
                enabled: true,
                timeout_ms: 5000,
            })
            .await
            .expect("upsert");
        assert_eq!(added.scope, "project");
        assert_eq!(added.status, "untrusted");
        assert!(!added.trusted);
        assert!(mgr.list_active_tool_specs().await.is_empty());

        // 非人工输入不允许授信
        let untrusted_err = mgr
            .set_trust_and_enabled("demo", true, true, false)
            .await
            .unwrap_err();
        assert!(untrusted_err.contains("安全拒绝"));

        // 人工确认授信并启动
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

        // 修改参数 -> 指纹变更，自动下线并拒绝继续调用
        let changed = mgr
            .upsert_server(McpServerConfig {
                name: "demo".to_string(),
                scope: "project".to_string(),
                command: "/bin/sh".to_string(),
                args: vec![script.to_string_lossy().into_owned(), "-e".to_string()],
                env: BTreeMap::from([("DEMO_ENV".to_string(), "1".to_string())]),
                capabilities: vec!["tools.echo".to_string()],
                allow_network: false,
                enabled: true,
                timeout_ms: 5000,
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

        let script = write_mock_mcp_script(&ws, true);
        let mgr = McpManager::open(ws.clone(), state, None).with_degrade_policy(
            DegradePolicy::OuterIsolationExplicitAccept {
                outer_isolation_verified: true,
                user_approved: true,
            },
        );
        mgr.upsert_server(McpServerConfig {
            name: "slow".to_string(),
            scope: "project".to_string(),
            command: "/bin/sh".to_string(),
            args: vec![script.to_string_lossy().into_owned()],
            env: BTreeMap::new(),
            capabilities: Vec::new(),
            allow_network: false,
            enabled: true,
            timeout_ms: 1000,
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
}
