//! 服务来自插件清单，信任由 MCP 管理器保管。标准输入输出始终走插件沙箱。
use super::*;
use crate::contributions::{ContributionSource, PluginMcpServerInfo, PluginMcpStdio};

#[derive(Clone)]
pub(super) struct Binding {
    pub(super) server: PluginMcpServerInfo,
    pub(super) source: Arc<dyn ContributionSource>,
    pub(super) egress: Arc<std::sync::Mutex<DataEgressMode>>,
}

impl Binding {
    pub(super) fn authorize(&self) -> Result<(), String> {
        let mode = *self.egress.lock().unwrap_or_else(|e| e.into_inner());
        let local_only = TURN_EGRESS
            .try_with(|mode| *mode == DataEgressMode::LocalOnly)
            .unwrap_or(false);
        self.source.authorize_plugin_mcp(
            &self.server,
            local_only || mode == DataEgressMode::LocalOnly,
        )
    }
}

enum Transport {
    Stdio(Arc<dyn PluginMcpStdio>),
    Http(McpHttpClient),
}

pub(super) struct Client {
    binding: Binding,
    transport: Transport,
    pub(super) shared: Arc<McpSharedState>,
    next: std::sync::atomic::AtomicU64,
}

impl Client {
    pub(super) fn allows_tool(&self, tool: &str) -> bool {
        let caps = &self.binding.server.config.capabilities;
        caps.is_empty()
            || caps.iter().any(|c| {
                matches!(c.as_str(), "*" | "all" | "tools")
                    || c.strip_prefix("tools.")
                        .or_else(|| c.strip_prefix("tools:"))
                        == Some(tool)
            })
    }

    pub(super) fn tool_name(&self, tool: &str) -> String {
        let server = &self.binding.server;
        let key = json!([
            server.plugin_id,
            server.server_name,
            server.instance_id,
            tool
        ]);
        let digest = sha256_hex(key.to_string().as_bytes());
        let prefix = sanitize_ident(&format!(
            "{}__{}__{tool}",
            server.plugin_id, server.server_name
        ));
        format!(
            "mcp__{}__{}",
            &prefix[..prefix.len().min(41)],
            &digest[..16]
        )
    }
    pub(super) async fn connect(binding: Binding, mode: DataEgressMode) -> Result<Self, String> {
        binding.authorize()?;
        let transport = if binding.server.config.normalized_transport() == "http" {
            Transport::Http(McpHttpClient::connect(&binding.server.config, mode).await?)
        } else {
            let start = binding.clone();
            let session = tokio::task::spawn_blocking(move || {
                start.source.open_plugin_mcp_stdio(&start.server)
            })
            .await
            .map_err(|e| e.to_string())??;
            Transport::Stdio(session)
        };
        let shared = match &transport {
            Transport::Http(c) => c.shared.clone(),
            Transport::Stdio(_) => Arc::default(),
        };
        Ok(Self {
            binding,
            transport,
            shared,
            next: std::sync::atomic::AtomicU64::new(1),
        })
    }

    pub(super) fn is_alive(&self) -> bool {
        match &self.transport {
            Transport::Stdio(c) => c.is_alive(),
            Transport::Http(_) => true,
        }
    }

    pub(super) async fn shutdown(&self) {
        match &self.transport {
            Transport::Stdio(c) => c.shutdown(),
            Transport::Http(c) if self.binding.authorize().is_ok() => c.shutdown().await,
            Transport::Http(_) => {}
        }
    }

    async fn check_http(&self) -> Result<(), String> {
        self.binding.authorize()?;
        let mode = *self
            .binding
            .egress
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cfg = &self.binding.server.config;
        validate_http_mcp_url(&cfg.url, cfg.allow_network, mode).await?;
        Ok(())
    }

    pub(super) async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        if method == "tools/call"
            && (!params["arguments"].is_object()
                || !params["name"].as_str().is_some_and(|n| self.allows_tool(n)))
        {
            return Err("插件 MCP 工具名或参数无效".into());
        }
        match &self.transport {
            Transport::Http(c) => {
                self.check_http().await?;
                let result = c.request(method, params).await?;
                self.binding.authorize()?;
                Ok(result)
            }
            Transport::Stdio(c) => {
                let id = self.next.fetch_add(1, Ordering::Relaxed);
                let request =
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string();
                let session = c.clone();
                let response =
                    tokio::task::spawn_blocking(move || session.exchange(&request, true))
                        .await
                        .map_err(|e| e.to_string())??;
                let mut lines = response.lines().rev();
                let msg: Value = serde_json::from_str(lines.next().unwrap_or_default())
                    .map_err(|_| "插件 MCP 响应不是 JSON")?;
                for notification in lines {
                    if let Ok(event) = serde_json::from_str(notification) {
                        handle_server_notification(&self.shared, &event);
                    }
                }
                if msg["jsonrpc"] != "2.0"
                    || msg["id"] != id
                    || (msg.get("result").is_some() == msg.get("error").is_some())
                {
                    c.shutdown();
                    return Err("插件 MCP 响应格式或请求号不匹配".into());
                }
                extract_jsonrpc_result(&msg, method)
            }
        }
    }

    pub(super) async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        match &self.transport {
            Transport::Http(c) => {
                self.check_http().await?;
                c.notify(method, params).await
            }
            Transport::Stdio(c) => {
                let line = json!({"jsonrpc":"2.0","method":method,"params":params}).to_string();
                let session = c.clone();
                tokio::task::spawn_blocking(move || session.exchange(&line, false))
                    .await
                    .map_err(|e| e.to_string())??;
                Ok(())
            }
        }
    }
}

tokio::task_local! {
    static TURN_EGRESS: DataEgressMode;
}

impl McpManager {
    // 会话只能收紧工作区出网设置，不修改其他会话的策略。
    pub(crate) async fn tools_for_turn(
        &self,
        mode: DataEgressMode,
    ) -> (Vec<ToolSpec>, Vec<ToolSpec>) {
        TURN_EGRESS.scope(mode, self.tool_specs_by_source()).await
    }
    pub(crate) async fn call_for_turn(
        &self,
        name: &str,
        args: &Value,
        mode: DataEgressMode,
    ) -> Result<(String, bool), String> {
        TURN_EGRESS
            .scope(mode, self.call_namespaced_tool(name, args))
            .await
    }

    /// 旧的单行接口也要使用已授信的会话，不能自行启动进程。
    pub(crate) async fn plugin_tool_request(
        &self,
        plugin_id: &str,
        server: &str,
        line: &str,
    ) -> Result<String, String> {
        if line.contains(['\r', '\n']) || line.len() > MAX_HTTP_BODY_BYTES {
            return Err("插件 MCP 请求必须是单行 JSON".into());
        }
        let mut req: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if let Some(params) = req.get_mut("params").and_then(Value::as_object_mut) {
            params.entry("arguments").or_insert_with(|| json!({}));
        }
        let method = req["method"].as_str().unwrap_or_default();
        if req["jsonrpc"] != "2.0"
            || !(req["id"].is_number() || req["id"].is_string())
            || !matches!(method, "tools/list" | "tools/call")
        {
            return Err("只接受插件 MCP 工具请求".into());
        }
        self.ensure_started_all().await;
        let name = format!("plugin/{plugin_id}/{server}");
        let (client, fp) = {
            let inner = self.inner.lock().await;
            let st = inner
                .servers
                .get(&name)
                .filter(|s| {
                    s.plugin.as_ref().is_some_and(|p| {
                        p.server.plugin_id == plugin_id && p.server.server_name == server
                    })
                })
                .ok_or("找不到插件 MCP 服务")?;
            if !is_trust_valid(inner.trust_records.get(&name), &st.fingerprint)
                || !st.config.enabled
                || st.circuit_open
                || st.blocked.is_some()
            {
                return Err("插件 MCP 服务未授权或已停用".into());
            }
            if method == "tools/list" {
                let tools = st
                    .tools
                    .iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "inputSchema": t.input_schema,
                        })
                    })
                    .collect::<Vec<_>>();
                return Ok(
                    json!({"jsonrpc":"2.0","id":req["id"],"result":{"tools":tools}}).to_string(),
                );
            }
            if !st.tools.iter().any(|t| req["params"]["name"] == t.name) {
                return Err("工具未注册或不在许可范围内".into());
            }
            (
                st.client.clone().ok_or("插件 MCP 服务未就绪")?,
                st.fingerprint.clone(),
            )
        };
        let res = client.request(method, req["params"].clone()).await;
        self.record_call_outcome(&name, &fp, res.as_ref().err().map(String::as_str))
            .await;
        Ok(json!({"jsonrpc":"2.0","id":req["id"],"result":res?}).to_string())
    }
}
