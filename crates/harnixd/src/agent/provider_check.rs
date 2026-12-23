use super::AgentManager;
use harnix_agent::{
    ChatMessage, ChatRequest, ChatRole, DataEgressMode, ProviderConfig, ProviderError,
    check_egress_allowed, find_preset, provider::adapter_for_kind, resolve_api_key,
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
            Err(_) => "等待模型响应超时，请检查网络或稍后重试",
        };
        ProviderCheckResp {
            ok: false,
            message: message.into(),
        }
    }

    async fn try_provider(&self, req: ProviderCheckReq) -> Result<(), &'static str> {
        let preset = find_preset(&req.provider).ok_or("请选择模型服务商")?;
        let mode = DataEgressMode::parse_str(&req.egress_mode).ok_or("请选择数据出境策略")?;
        if req.model.trim().is_empty() {
            return Err("请填写模型名称");
        }
        if req.base_url.trim().is_empty() && preset.id == "custom" {
            return Err("请填写兼容接口地址");
        }
        let mut cfg = ProviderConfig::from_preset_or_default(
            preset.id,
            Some(req.model.trim()),
            Some(req.base_url.trim()),
            req.api_key.trim().to_owned(),
            mode,
        );
        let url = url::Url::parse(&cfg.base_url).map_err(|_| "请检查模型服务地址")?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.host().is_none()
            || url.query().is_some()
            || url.fragment().is_some()
            || cfg.base_url.contains(['\r', '\n', '"', '\\'])
            || cfg.api_key.contains(['\r', '\n'])
        {
            return Err("请使用不含凭据和查询参数的 HTTP 或 HTTPS 地址");
        }
        check_egress_allowed(&cfg.base_url, mode)
            .map_err(|_| "仅本机模式无法访问该地址，请检查模型地址和出境策略")?;
        if mode == DataEgressMode::ClientProxy
            && check_egress_allowed(&cfg.base_url, DataEgressMode::LocalOnly).is_err()
        {
            return Err("请填写客户端代理在本机的监听地址");
        }
        // 只有预设地址和用户本人保存的地址能使用已有凭据。
        if cfg.api_key.is_empty()
            && let Some(user) = self.runtime_dir.parent()
        {
            let saved = harnix_workspace::config::load_user_config(user)
                .effective
                .agent;
            let known = saved.default_provider == preset.id
                && saved
                    .base_url
                    .as_deref()
                    .is_some_and(|u| u.trim_end_matches('/') == cfg.base_url);
            let default = cfg.base_url == preset.default_base_url.trim_end_matches('/');
            let path = user.join("credentials.json");
            if default || known {
                let credential = resolve_api_key(preset.id, "", Some(&path));
                if !default && credential.source.starts_with("env:") {
                    return Err("地址与预设不同，请手动填写该地址的密钥");
                }
                cfg.api_key = credential.api_key;
            } else if !preset.is_local
                && check_egress_allowed(&cfg.base_url, DataEgressMode::LocalOnly).is_err()
            {
                return Err("这是新地址，请填写该地址的密钥后再测试");
            }
        }
        if cfg.api_key.is_empty() && !preset.is_local && preset.id != "custom" {
            return Err("没有可用密钥，请填写 API Key");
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
            .map_err(check_error)?;
        if response.content.is_empty() {
            return Err("服务未返回有效的模型回复，请检查模型和接口类型");
        }
        Ok(())
    }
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
