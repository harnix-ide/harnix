//! 插件托管 MCP：解析 D46 指纹、校验授权与 D60 出境策略，并在插件专用沙箱中按需启动/停止。
use super::{
    PluginError, PluginHost,
    hooks::expand_plugin_var,
    sandbox::{PluginSandbox, PluginSandboxPolicy, plugin_private_dir},
};
use harnix_agent::mcp::{McpServerConfig, compute_server_fingerprint};
use harnix_plugin::capability::{Action, CallContext, Decision, decide_with_reason};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

pub const MAX_MCP_FILE_BYTES: usize = 64 * 1024;
pub const MAX_MCP_SERVERS: usize = 16;

#[derive(Debug, Clone)]
pub struct ResolvedPluginMcp {
    pub server_name: String,
    pub config: McpServerConfig,
    pub fingerprint: String,
}

use harnix_agent::sandbox::policy::SandboxChild;

type McpKey = (PathBuf, String, String);
type Exchange = (String, bool, mpsc::Sender<Result<String, PluginError>>);

struct ManagedMcp {
    child: SandboxChild,
    cancel: Arc<AtomicBool>,
    sender: mpsc::SyncSender<Exchange>,
    timeout: Duration,
}

impl Drop for ManagedMcp {
    fn drop(&mut self) {
        let _ = self.child.kill_child();
        let _ = self.child.wait_code();
    }
}

impl ManagedMcp {
    fn new(mut child: SandboxChild, cancel: Arc<AtomicBool>, timeout_ms: u64) -> Self {
        let mut stdin = child.take_stdin().expect("stdin piped");
        let mut stdout = BufReader::new(child.take_stdout().expect("stdout piped"));
        let mut stderr = child.take_stderr().expect("stderr piped");
        std::thread::spawn(move || {
            let _ = io::copy(&mut stderr, &mut io::sink());
        });
        let (sender, rx) = mpsc::sync_channel::<Exchange>(1);
        let revoked = Arc::clone(&cancel);
        // 每个进程独立读写，等待响应时不占用进程表的锁。
        std::thread::spawn(move || {
            for (request, expects_reply, reply) in rx {
                if revoked.load(Ordering::Acquire) {
                    break;
                }
                let result = (|| -> io::Result<String> {
                    writeln!(stdin, "{request}")?;
                    stdin.flush()?;
                    if !expects_reply {
                        return Ok(String::new());
                    }
                    // 服务器可以先发通知。限制累计大小和帧数，避免通知淹没真正的响应。
                    let mut frames = String::new();
                    for _ in 0..32 {
                        let start = frames.len();
                        let remaining = harnix_protocol::MAX_FRAME_BYTES - start;
                        stdout
                            .by_ref()
                            .take(remaining as u64 + 1)
                            .read_line(&mut frames)?;
                        let line = &frames[start..];
                        if line.len() > remaining || !line.ends_with('\n') {
                            return Err(io::Error::other("MCP 响应过长或提前结束"));
                        }
                        if !serde_json::from_str::<Value>(line)
                            .is_ok_and(|v| v.get("id").is_none() && v.get("method").is_some())
                        {
                            return Ok(frames);
                        }
                    }
                    Err(io::Error::other("MCP 连续通知过多"))
                })()
                .map_err(|e| PluginError::new("MCP_IO", e.to_string()));
                let failed = result.is_err();
                if reply.send(result).is_err() || failed {
                    break;
                }
            }
        });
        Self {
            child,
            cancel,
            sender,
            timeout: Duration::from_millis(timeout_ms.clamp(1, 30_000)),
        }
    }
}

#[derive(Default)]
pub(crate) struct ManagedMcpRegistry {
    running: BTreeMap<McpKey, ManagedMcp>,
}

impl ManagedMcpRegistry {
    pub(crate) fn stop_plugin(&mut self, root: &Path, plugin_id: &str) -> usize {
        let before = self.running.len();
        self.running
            .retain(|(r, p, _), _| r != root || p != plugin_id);
        before - self.running.len()
    }
    pub(crate) fn reap_cancelled(&mut self) {
        self.running
            .retain(|_, process| !process.cancel.load(Ordering::Acquire));
    }
    pub(crate) fn running_count(&mut self, root: &Path, plugin_id: &str) -> usize {
        self.reap_cancelled();
        self.running
            .keys()
            .filter(|(r, p, _)| r == root && p == plugin_id)
            .count()
    }
}

fn contains_secret_key(v: &Value) -> bool {
    match v {
        Value::Object(map) => map.iter().any(|(k, val)| {
            let norm = k.to_ascii_lowercase().replace(['-', '_'], "");
            matches!(norm.as_str(), "token" | "secret" | "password" | "apikey")
                || contains_secret_key(val)
        }),
        Value::Array(arr) => arr.iter().any(contains_secret_key),
        _ => false,
    }
}

fn is_loopback_url(raw: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(raw) else {
        return false;
    };
    matches!(
        u.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

/// 解析包内 `mcp_servers` 声明文件，拒绝凭据字段和越界路径，计算 D46 指纹（不启动任何进程）。
pub fn parse_plugin_mcp_servers(
    bytes: &[u8],
    file: &str,
    plugin_root: &Path,
    workspace_root: &Path,
) -> Result<Vec<ResolvedPluginMcp>, PluginError> {
    if bytes.len() > MAX_MCP_FILE_BYTES {
        return Err(PluginError::new("MCP_TOO_LARGE", "MCP 配置文件超过 64 KiB"));
    }
    harnix_plugin::manifest::check_json_duplicate_keys(bytes, file)
        .map_err(|d| PluginError::new("INVALID_MCP", d[0].to_string()))?;
    let raw: Value = serde_json::from_slice(bytes)
        .map_err(|e| PluginError::new("INVALID_MCP", format!("MCP 配置解析失败: {e}")))?;
    if contains_secret_key(&raw) {
        return Err(PluginError::new(
            "INVALID_MCP",
            "插件 MCP 声明禁止包含明文凭据或密钥字段",
        ));
    }
    let map = raw
        .as_object()
        .ok_or_else(|| PluginError::new("INVALID_MCP", "MCP 配置顶层必须是对象"))?;
    if map.len() > MAX_MCP_SERVERS {
        return Err(PluginError::new(
            "TOO_MANY_MCP",
            "单个插件 MCP 服务数超过 16",
        ));
    }
    let mut out = Vec::new();
    for (name, val) in map {
        if name.trim().is_empty() || name.contains('/') || name.chars().any(char::is_control) {
            return Err(PluginError::new("INVALID_MCP", "MCP 服务名无效"));
        }
        let mut cfg_val = val.clone();
        if let Some(obj) = cfg_val.as_object_mut() {
            obj.entry("name")
                .or_insert_with(|| Value::String(name.clone()));
            obj.entry("scope")
                .or_insert_with(|| Value::String("plugin".into()));
        }
        let mut cfg: McpServerConfig = serde_json::from_value(cfg_val)
            .map_err(|e| PluginError::new("INVALID_MCP", format!("MCP `{name}` 格式无效: {e}")))?;
        if !cfg.command.is_empty() {
            cfg.command = expand_plugin_var(&cfg.command, plugin_root, workspace_root, false)?;
        }
        for arg in &mut cfg.args {
            *arg = expand_plugin_var(arg, plugin_root, workspace_root, true)?;
        }
        let fingerprint = compute_server_fingerprint(&cfg, workspace_root);
        out.push(ResolvedPluginMcp {
            server_name: name.clone(),
            config: cfg,
            fingerprint,
        });
    }
    Ok(out)
}

impl PluginHost {
    /// 列出已安装激活插件的 MCP 配置及 D46 指纹（不启动任何进程）。
    pub fn resolve_plugin_mcp_servers(
        &self,
        root: &Path,
        plugin_id: &str,
    ) -> Result<Vec<ResolvedPluginMcp>, PluginError> {
        if !self.runtimes.hooks_mcp {
            return Err(PluginError::new(
                "RUNTIME_UNAVAILABLE",
                "当前宿主未启用插件托管 MCP",
            ));
        }
        self.check_running(root, plugin_id)?;
        let snapshot = self.snapshot(root);
        let pkg = snapshot
            .resources
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件资源不可用"))?;
        let Some(rel) = pkg.package.manifest.contributions.mcp_servers.as_deref() else {
            return Ok(Vec::new());
        };
        let bytes = &pkg
            .files
            .iter()
            .find(|f| f.fact.path == rel)
            .ok_or_else(|| PluginError::new("INVALID_MCP", "找不到声明的 MCP 文件"))?
            .bytes;
        let plugin_root = self
            .store
            .object_dir(&pkg.package.package_ref.content_sha256);
        let mut servers = parse_plugin_mcp_servers(bytes, rel, &plugin_root, root)?;
        for server in &mut servers {
            let identity = json!([
                plugin_id,
                server.server_name,
                pkg.package.package_ref.source,
                pkg.package.package_ref.content_sha256,
                server.fingerprint
            ]);
            server.fingerprint = super::journal::sha256_hex(identity.to_string().as_bytes());
        }
        Ok(servers)
    }

    /// 校验 HTTP/SSE 插件 MCP 的 `net.fetch` 授权与 D60 出境策略。
    pub fn authorize_plugin_mcp_http(
        &self,
        root: &Path,
        user_id: &str,
        plugin_id: &str,
        server_name: &str,
        expected_fingerprint: &str,
        local_only: bool,
    ) -> Result<ResolvedPluginMcp, PluginError> {
        let server = self
            .resolve_plugin_mcp_servers(root, plugin_id)?
            .into_iter()
            .find(|s| s.server_name == server_name)
            .ok_or_else(|| PluginError::new("MCP_NOT_FOUND", "找不到指定的 MCP 服务"))?;
        if server.fingerprint != expected_fingerprint {
            return Err(PluginError::new(
                "MCP_FINGERPRINT_CHANGED",
                "MCP 指纹已变化",
            ));
        }
        if !server.config.enabled
            || !matches!(server.config.transport.as_str(), "http" | "sse")
            || !reqwest::Url::parse(&server.config.url).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.username().is_empty()
                    && url.password().is_none()
            })
        {
            return Err(PluginError::new("INVALID_MCP", "HTTP MCP 未启用或地址无效"));
        }
        if local_only && !is_loopback_url(&server.config.url) {
            return Err(PluginError::new(
                "EGRESS_DENIED",
                "LocalOnly 模式拒绝访问非本机 MCP 地址",
            ));
        }
        let host = reqwest::Url::parse(&server.config.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .ok_or_else(|| PluginError::new("INVALID_MCP", "MCP URL 无效"))?;
        self.check_capability_allow(root, user_id, plugin_id, "net", "fetch", &host)?;
        Ok(server)
    }

    /// 校验授权与指纹后，在插件专用沙箱下启动 stdio MCP 进程并登记生命周期句柄。
    pub fn start_plugin_mcp_stdio(
        &self,
        root: &Path,
        user_id: &str,
        plugin_id: &str,
        server_name: &str,
        expected_fingerprint: &str,
    ) -> Result<String, PluginError> {
        let snapshot = self.snapshot(root);
        let server = self
            .resolve_plugin_mcp_servers(root, plugin_id)?
            .into_iter()
            .find(|s| s.server_name == server_name)
            .ok_or_else(|| PluginError::new("MCP_NOT_FOUND", "找不到指定的 MCP 服务"))?;
        if server.fingerprint != expected_fingerprint {
            return Err(PluginError::new(
                "MCP_FINGERPRINT_CHANGED",
                "MCP 指纹已变化",
            ));
        }
        if !server.config.enabled
            || server.config.transport != "stdio"
            || server.config.command.is_empty()
        {
            return Err(PluginError::new("INVALID_MCP", "仅支持 stdio MCP 启动"));
        }
        let inst = snapshot
            .instances
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件未激活"))?;
        let pkg = snapshot
            .resources
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件资源不可用"))?;
        let cancel = self
            .scopes
            .cancel_token(root, &inst.reference.instance_id)
            .ok_or_else(super::batch::stale)?;
        self.check_capability_allow(
            root,
            user_id,
            plugin_id,
            "proc",
            "exec",
            &server.config.command,
        )?;
        if !harnix_plugin::capability::allows_command(
            &pkg.package.manifest.capabilities,
            &server.config.command,
            &server.config.args,
        ) {
            return Err(PluginError::new(
                "CAPABILITY_DENIED",
                "MCP 程序或参数未获授权",
            ));
        }
        let batch = self.store.batch(root)?;
        let ledger = self.store.read_ledger()?;
        let record = batch
            .selected
            .get(plugin_id)
            .and_then(|key| ledger.records.get(key))
            .ok_or_else(super::batch::stale)?;
        if record.package != pkg.package.package_ref {
            return Err(super::batch::stale());
        }
        self.store.verify_record(
            record,
            batch.approvals.get(plugin_id).copied().unwrap_or_default(),
        )?;
        let plugin_root = self
            .store
            .object_dir(&pkg.package.package_ref.content_sha256);
        let private_dir = plugin_private_dir(
            self.store.home(),
            user_id,
            root,
            plugin_id,
            &pkg.package.package_ref.source,
        )?;
        let mut policy =
            PluginSandboxPolicy::for_plugin(plugin_root, private_dir, root, self.store.home());
        policy.allow_network = false;
        policy.allow_subprocess = false;
        let key = (
            root.to_path_buf(),
            plugin_id.to_string(),
            server_name.to_string(),
        );
        {
            let mut reg = self.mcp_processes.lock().unwrap();
            if cancel.load(Ordering::Acquire) {
                return Err(super::batch::stale());
            }
            let child =
                PluginSandbox::spawn_stdio(&policy, &server.config.command, &server.config.args)?;
            let process = ManagedMcp::new(child, cancel, server.config.timeout_ms);
            if process.cancel.load(Ordering::Acquire) {
                return Err(super::batch::stale());
            }
            reg.running.insert(key, process);
        }
        let _ = self.journal.record(
            "plugin_mcp",
            user_id,
            root,
            &inst.reference.instance_id,
            "started",
            json!({"plugin":plugin_id,"server":server_name,"fingerprint":server.fingerprint}),
        );
        Ok(inst.reference.instance_id.clone())
    }

    /// 向已登记的插件 stdio MCP 进程发送一行 JSON-RPC 请求并读取一行响应。
    pub fn exchange_plugin_mcp_line(
        &self,
        root: &Path,
        plugin_id: &str,
        server_name: &str,
        request_line: &str,
    ) -> Result<String, PluginError> {
        self.exchange_mcp(root, plugin_id, server_name, request_line, true, None)
    }

    fn exchange_mcp(
        &self,
        root: &Path,
        plugin_id: &str,
        server_name: &str,
        request_line: &str,
        expects_reply: bool,
        expected_pid: Option<u32>,
    ) -> Result<String, PluginError> {
        self.check_running(root, plugin_id)?;
        if request_line.contains(['\n', '\r'])
            || request_line.len() > harnix_protocol::MAX_FRAME_BYTES
        {
            return Err(PluginError::new(
                "INVALID_MCP",
                "请求必须是单行且不能超过帧上限",
            ));
        }
        let key = (
            root.to_path_buf(),
            plugin_id.to_owned(),
            server_name.to_owned(),
        );
        let (reply, rx) = mpsc::channel();
        let (cancel, timeout, pid) = {
            let mut reg = self.mcp_processes.lock().unwrap();
            reg.reap_cancelled();
            let process = reg
                .running
                .get(&key)
                .ok_or_else(|| PluginError::new("MCP_NOT_RUNNING", "MCP 进程未启动"))?;
            if expected_pid.is_some_and(|pid| pid != process.child.id()) {
                return Err(super::batch::stale());
            }
            process
                .sender
                .try_send((request_line.into(), expects_reply, reply))
                .map_err(|_| PluginError::new("MCP_BUSY", "MCP 进程忙或已关闭"))?;
            (
                Arc::clone(&process.cancel),
                process.timeout,
                process.child.id(),
            )
        };
        let result = rx
            .recv_timeout(timeout)
            .unwrap_or_else(|e| Err(PluginError::new("MCP_IO", format!("MCP 等待响应失败：{e}"))));
        let mut reg = self.mcp_processes.lock().unwrap();
        if cancel.load(Ordering::Acquire)
            || reg.running.get(&key).is_none_or(|p| p.child.id() != pid)
        {
            return Err(super::batch::stale());
        }
        if result.is_err() {
            reg.running.remove(&key);
        }
        result
    }

    pub fn stop_plugin_mcp(&self, root: &Path, plugin_id: &str) -> usize {
        let stopped = self
            .mcp_processes
            .lock()
            .unwrap()
            .stop_plugin(root, plugin_id);
        if stopped > 0 {
            let _ = self.journal.record(
                "plugin_mcp",
                &super::current_host_user(),
                root,
                "",
                "stopped",
                json!({"plugin":plugin_id,"stopped":stopped}),
            );
        }
        stopped
    }

    pub fn is_plugin_mcp_running(&self, root: &Path, plugin_id: &str, server_name: &str) -> bool {
        let key = (
            root.to_path_buf(),
            plugin_id.to_string(),
            server_name.to_string(),
        );
        let mut reg = self.mcp_processes.lock().unwrap();
        let Some(child) = reg.running.get_mut(&key) else {
            return false;
        };
        !child.cancel.load(Ordering::Acquire) && matches!(child.child.try_wait_code(), Ok(None))
    }

    fn check_capability_allow(
        &self,
        root: &Path,
        user_id: &str,
        plugin_id: &str,
        resource: &str,
        action: &str,
        target: &str,
    ) -> Result<(), PluginError> {
        let snapshot = self.snapshot(root);
        let inst = snapshot
            .instances
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件未激活"))?;
        let pkg = snapshot
            .resources
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件资源不可用"))?;
        let batch = self.store.batch(root)?;
        let ctx = CallContext {
            user_id: user_id.to_string(),
            workspace: batch.canonical_root,
            package: pkg.package.package_ref.clone(),
            target_instance: inst.reference.clone(),
            active_instance: Some(inst.reference.clone()),
            has_workspace_access: true,
            has_write_control: false,
            manifest_capabilities: pkg.package.manifest.capabilities.clone(),
            grants: batch
                .grants
                .grants
                .get(plugin_id)
                .cloned()
                .unwrap_or_default(),
            host_policy_denies: Vec::new(),
            caller_allows: true,
            agent_limits: Default::default(),
            interactive: false,
        };
        let (dec, reason) = decide_with_reason(
            &ctx,
            &Action {
                resource: resource.into(),
                action: action.into(),
                target: target.into(),
                requires_write_control: false,
                is_text_declaration_only: false,
            },
        );
        if dec != Decision::Allow {
            return Err(PluginError::new("CAPABILITY_DENIED", reason));
        }
        Ok(())
    }
}

use harnix_agent::{PluginMcpServerInfo, contributions::PluginMcpStdio};

impl PluginHost {
    pub(super) fn authorize_agent_mcp(
        &self,
        root: &Path,
        server: &PluginMcpServerInfo,
        local_only: bool,
    ) -> Result<(), PluginError> {
        let id = &server.plugin_id;
        let user = super::current_host_user();
        let snap = self.snapshot(root);
        if !snap
            .instances
            .get(id)
            .is_some_and(|inst| inst.reference.instance_id == server.instance_id)
        {
            return Err(super::batch::stale());
        }
        if server.config.normalized_transport() == "http" {
            self.authorize_plugin_mcp_http(
                root,
                &user,
                id,
                &server.server_name,
                &server.fingerprint,
                local_only,
            )?;
        } else {
            let current = self
                .resolve_plugin_mcp_servers(root, id)?
                .into_iter()
                .find(|s| {
                    s.server_name == server.server_name && s.fingerprint == server.fingerprint
                })
                .ok_or_else(super::batch::stale)?;
            let cfg = &current.config;
            let pkg = &snap
                .resources
                .get(id)
                .ok_or_else(super::batch::stale)?
                .package;
            if !cfg.enabled
                || cfg.transport != "stdio"
                || !Path::new(&cfg.command).is_absolute()
                || !harnix_plugin::capability::allows_command(
                    &pkg.manifest.capabilities,
                    &cfg.command,
                    &cfg.args,
                )
            {
                return Err(PluginError::new(
                    "CAPABILITY_DENIED",
                    "插件 MCP 程序路径或参数无效",
                ));
            }
            self.check_capability_allow(root, &user, id, "proc", "exec", &cfg.command)?;
        }
        if self.snapshot(root).revision != snap.revision {
            return Err(super::batch::stale());
        }
        Ok(())
    }

    pub(super) fn open_agent_mcp(
        self: &Arc<Self>,
        root: &Path,
        server: &PluginMcpServerInfo,
    ) -> Result<Arc<dyn PluginMcpStdio>, PluginError> {
        let id = &server.plugin_id;
        let _lease = self.scopes.begin_use(root, id)?;
        self.authorize_agent_mcp(root, server, true)?;
        let user = super::current_host_user();
        self.start_plugin_mcp_stdio(root, &user, id, &server.server_name, &server.fingerprint)?;
        let key = (root.to_path_buf(), id.clone(), server.server_name.clone());
        let pid = self
            .mcp_processes
            .lock()
            .unwrap()
            .running
            .get(&key)
            .ok_or_else(super::batch::stale)?
            .child
            .id();
        Ok(Arc::new(AgentMcpSession {
            host: self.clone(),
            key,
            pid,
            server: server.clone(),
        }))
    }
}

// 旧连接回收时，不能终止重载后同名的新进程。
struct AgentMcpSession {
    host: Arc<PluginHost>,
    key: McpKey,
    pid: u32,
    server: PluginMcpServerInfo,
}

impl PluginMcpStdio for AgentMcpSession {
    fn exchange(&self, line: &str, reply: bool) -> Result<String, String> {
        let (root, id, name) = &self.key;
        let control = self.host.current_control_gen_fn(0);
        let generation = control(root);
        let _lease = self
            .host
            .scopes
            .begin_use(root, id)
            .map_err(|e| e.message)?;
        self.host
            .authorize_agent_mcp(root, &self.server, true)
            .map_err(|e| e.message)?;
        let result = self
            .host
            .exchange_mcp(root, id, name, line, reply, Some(self.pid))
            .map_err(|e| e.message)?;
        if control(root) != generation {
            return Err("工作区控制权已变更".into());
        }
        self.host
            .authorize_agent_mcp(root, &self.server, true)
            .map_err(|e| e.message)?;
        Ok(result)
    }
    fn is_alive(&self) -> bool {
        let mut registry = self.host.mcp_processes.lock().unwrap();
        registry.running.get_mut(&self.key).is_some_and(|p| {
            p.child.id() == self.pid
                && !p.cancel.load(Ordering::Acquire)
                && matches!(p.child.try_wait_code(), Ok(None))
        })
    }
    fn shutdown(&self) {
        let mut registry = self.host.mcp_processes.lock().unwrap();
        if registry
            .running
            .get(&self.key)
            .is_some_and(|p| p.child.id() == self.pid)
        {
            let child = registry.running.remove(&self.key);
            drop(registry);
            drop(child);
        }
    }
}
impl Drop for AgentMcpSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}
