use super::AgentManager;
use harnix_agent::{
    ChatMessage, ChatRequest, ChatRole, CredentialSnapshot, DataEgressMode, ProviderConfig,
    ProviderError, check_egress_allowed, find_connection, find_preset,
    normalize_base_url, provider::adapter_for_kind, resolve_connection_credential,
    resolve_provider_connections,
};
use harnix_protocol::{ProviderCheckReq, ProviderCheckResp};
use std::time::Duration;

impl AgentManager {
    pub(crate) async fn check_provider(&self, req: ProviderCheckReq) -> ProviderCheckResp {
        let result = tokio::time::timeout(Duration::from_secs(12), self.try_provider(req)).await;
        let message = match result {
            Ok(Ok(())) => {
                return ProviderCheckResp {
                    ok: true,
                    message: "模型已响应".into(),
                };
            }
            Ok(Err(message)) => message,
            Err(_) => "等待模型响应超时，请检查网络或稍后重试".to_string(),
        };
        ProviderCheckResp {
            ok: false,
            message,
        }
    }

    async fn try_provider(&self, req: ProviderCheckReq) -> Result<(), String> {
        let saved_id = req.saved_connection_id.trim();
        let draft_kind = req.provider_kind.trim().to_ascii_lowercase();
        if saved_id.is_empty() == draft_kind.is_empty() {
            return Err("测试请求必须且只能指定已保存连接或供应商类型".to_string());
        }
        let mode = DataEgressMode::parse_str(&req.egress_mode)
            .ok_or_else(|| "请选择数据出境策略".to_string())?;

        let (cfg, is_local, is_custom) = if !saved_id.is_empty() {
            let user_dir = self
                .runtime_dir
                .parent()
                .ok_or_else(|| "无法定位用户配置目录".to_string())?;
            let saved_cfg = harnix_workspace::config::load_user_config(user_dir)
                .effective
                .agent;
            let creds = CredentialSnapshot::load(Some(&user_dir.join("credentials.json")))
                .map_err(|e| format!("凭据配置不可读，无法测试已保存连接：{e}"))?;
            let connections = match &saved_cfg.provider_connections {
                Some(list) => list.clone(),
                None => resolve_provider_connections(&saved_cfg, &creds).connections,
            };
            let (conn, preset) = find_connection(&connections, saved_id)
                .ok_or_else(|| "供应商连接不存在，请刷新配置后重试".to_string())?;
            let cached_model = {
                let cache = self.model_catalog_cache.lock().await;
                cache.as_ref().and_then(|entry| {
                    entry
                        .results
                        .iter()
                        .find(|r| r.provider == conn.id)
                        .and_then(|r| r.models.first().map(|m| m.id.clone()))
                })
            };
            let model = cached_model.unwrap_or_else(|| preset.default_model.to_string());
            let credential = resolve_connection_credential(conn, &creds);
            let cfg = ProviderConfig::from_connection(
                conn,
                &model,
                credential.api_key,
                mode,
            );
            (cfg, preset.is_local, preset.id == "custom")
        } else {
            let preset = find_preset(&draft_kind)
                .ok_or_else(|| "请选择有效的供应商类型".to_string())?;
            let base_raw = req.base_url.trim();
            if base_raw.is_empty() && is_custom_kind(&preset) {
                return Err("请填写兼容接口地址".to_string());
            }
            let effective = if base_raw.is_empty() {
                normalize_base_url(preset.default_base_url)
            } else {
                normalize_base_url(base_raw)
            };
            let mut api_key = req.api_key.trim().to_string();
            if api_key.is_empty() && effective == normalize_base_url(preset.default_base_url) {
                if !preset.api_key_env.is_empty()
                    && let Ok(value) = std::env::var(preset.api_key_env)
                {
                    api_key = value.trim().to_string();
                }
            }
            let model = if req.model.trim().is_empty() {
                preset.default_model.to_string()
            } else {
                req.model.trim().to_string()
            };
            let cfg = ProviderConfig::from_preset_or_default(
                &preset.id,
                Some(&model),
                Some(&effective),
                api_key,
                mode,
            );
            (cfg, preset.is_local, is_custom_kind(&preset))
        };

        let url = url::Url::parse(&cfg.base_url).map_err(|_| "请检查模型服务地址".to_string())?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.host().is_none()
            || url.query().is_some()
            || url.fragment().is_some()
            || cfg.base_url.contains(['\r', '\n', '"', '\\'])
            || cfg.api_key.contains(['\r', '\n'])
        {
            return Err("请使用不含凭据和查询参数的 HTTP 或 HTTPS 地址".to_string());
        }
        check_egress_allowed(&cfg.base_url, mode)
            .map_err(|_| "仅本机模式无法访问该地址，请检查模型地址和出境策略".to_string())?;
        if mode == DataEgressMode::ClientProxy
            && check_egress_allowed(&cfg.base_url, DataEgressMode::LocalOnly).is_err()
        {
            return Err("请填写客户端代理在本机的监听地址".to_string());
        }
        if cfg.api_key.is_empty() && !is_local && !is_custom {
            return Err("没有可用密钥，请填写 API Key".to_string());
        }

        let chat = ChatRequest {
            messages: vec![ChatMessage::text(ChatRole::User, "Reply OK")],
            tools: Vec::new(),
            max_tokens: 16,
            temperature: None,
            stream: false,
            reasoning_effort: harnix_agent::ReasoningEffort::Auto,
        };
        let response = adapter_for_kind(cfg.kind)
            .complete(&cfg, &chat, None)
            .await
            .map_err(|e| check_error(e).to_string())?;
        if response.content.is_empty() {
            return Err("服务未返回有效的模型回复，请检查模型和接口类型".to_string());
        }
        Ok(())
    }
}

fn is_custom_kind(preset: &harnix_agent::ProviderPreset) -> bool {
    preset.id == "custom"
}

// 服务商的错误正文可能包含原请求或密钥，界面只显示可操作的错误原因。
fn check_error(error: ProviderError) -> &'static str {
    match error {
        ProviderError::Fatal { code, .. } => match code.as_str() {
            "HTTP_401" => "密钥无效或已过期（401），请重新填写 API Key",
            "HTTP_403" => "无权访问该模型（403），请检查账号权限",
            "HTTP_404" => "找不到模型或接口（404），请检查模型名称和地址",
            _ => "模型请求失败，请检查服务地址、接口类型和模型名称",
        },
        ProviderError::Retryable {
            status: Some(429), ..
        } => "请求受限（429），请检查额度或稍后重试",
        ProviderError::Retryable {
            status: Some(_), ..
        } => "模型服务暂时不可用，请稍后重试",
        ProviderError::Retryable { status: None, .. } => "无法连接模型服务，请检查地址、网络和代理",
        ProviderError::ContextTooLong { .. } => "模型拒绝了测试消息，请检查模型设置",
    }
}

