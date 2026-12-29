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
    path::{Path, PathBuf},
    process::Child,
};

pub const MAX_MCP_FILE_BYTES: usize = 64 * 1024;
pub const MAX_MCP_SERVERS: usize = 16;

#[derive(Debug, Clone)]
pub struct ResolvedPluginMcp {
    pub server_name: String,
    pub config: McpServerConfig,
    pub fingerprint: String,
}

#[derive(Default)]
pub(crate) struct ManagedMcpRegistry {
    running: BTreeMap<(PathBuf, String, String), Child>,
}

impl ManagedMcpRegistry {
    pub(crate) fn stop_plugin(&mut self, root: &Path, plugin_id: &str) -> usize {
        let keys: Vec<_> = self
            .running
            .keys()
            .filter(|(r, p, _)| r == root && p == plugin_id)
            .cloned()
            .collect();
        let mut stopped = 0;
        for key in keys {
            if let Some(mut child) = self.running.remove(&key) {
                let _ = child.kill();
                let _ = child.wait();
                stopped += 1;
            }
        }
        stopped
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
        if name.trim().is_empty() {
            return Err(PluginError::new("INVALID_MCP", "MCP 服务名不能为空"));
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
        parse_plugin_mcp_servers(bytes, rel, &plugin_root, root)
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
        if server.config.transport != "stdio" || server.config.command.is_empty() {
            return Err(PluginError::new("INVALID_MCP", "仅支持 stdio MCP 启动"));
        }
        let snapshot = self.snapshot(root);
        let inst = snapshot
            .instances
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件未激活"))?;
        let pkg = snapshot
            .resources
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件资源不可用"))?;
        // 授权核对使用原始程序名（支持声明短名或展开后的绝对路径）
        let raw_name = Path::new(&server.config.command)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&server.config.command);
        if self
            .check_capability_allow(root, user_id, plugin_id, "proc", "exec", raw_name)
            .is_err()
        {
            self.check_capability_allow(
                root,
                user_id,
                plugin_id,
                "proc",
                "exec",
                &server.config.command,
            )?;
        }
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
        let child =
            PluginSandbox::spawn_stdio(&policy, &server.config.command, &server.config.args)?;
        let key = (
            root.to_path_buf(),
            plugin_id.to_string(),
            server_name.to_string(),
        );
        let mut reg = self.mcp_processes.lock().unwrap();
        if let Some(mut old) = reg.running.insert(key, child) {
            let _ = old.kill();
            let _ = old.wait();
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
        use std::io::{BufRead, BufReader, Write};
        self.check_running(root, plugin_id)?;
        let key = (
            root.to_path_buf(),
            plugin_id.to_string(),
            server_name.to_string(),
        );
        let mut reg = self.mcp_processes.lock().unwrap();
        let child = reg
            .running
            .get_mut(&key)
            .ok_or_else(|| PluginError::new("MCP_NOT_RUNNING", "MCP 进程未启动"))?;
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| PluginError::new("MCP_IO", "MCP stdin 不可用"))?;
        writeln!(stdin, "{request_line}")
            .and_then(|_| stdin.flush())
            .map_err(|e| PluginError::new("MCP_IO", e.to_string()))?;
        let stdout = child
            .stdout
            .as_mut()
            .ok_or_else(|| PluginError::new("MCP_IO", "MCP stdout 不可用"))?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| PluginError::new("MCP_IO", e.to_string()))?;
        Ok(line)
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
        matches!(child.try_wait(), Ok(None))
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
