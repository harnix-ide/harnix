//! 双类 LLM Provider 适配器（OpenAI 兼容 + Anthropic 原生）、统一语义中间层、D60 出境门禁与韧性重试。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use url::Url;

/// D60 数据出境模式：默认仅本机 `local_only`，云端外发必须显式开启。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataEgressMode {
    #[default]
    LocalOnly,
    ClientProxy,
    CloudDirect,
}

impl DataEgressMode {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local_only" | "local" => Some(Self::LocalOnly),
            "client_proxy" | "proxy" => Some(Self::ClientProxy),
            "cloud_direct" | "cloud" => Some(Self::CloudDirect),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalOnly => "local_only",
            Self::ClientProxy => "client_proxy",
            Self::CloudDirect => "cloud_direct",
        }
    }
}

/// Provider 协议族：覆盖 OpenAI Chat Completions、OpenAI Responses API、Anthropic 原生与 Google Gemini 原生四类协议（FR-F1/F2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenAiCompat,
    AnthropicNative,
    OpenAiResponses,
    GeminiNative,
}

/// 模型能力声明（FR-F3 能力协商与显式降级）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub supports_streaming: bool,
    pub supports_tools: bool,
    pub supports_reasoning: bool,
    pub supports_vision: bool,
    pub supports_prompt_cache: bool,
    pub context_window: u32,
}

impl Default for ProviderCapabilities {
    fn default() -> Self {
        Self {
            supports_streaming: true,
            supports_tools: true,
            supports_reasoning: true,
            supports_vision: false,
            supports_prompt_cache: false,
            context_window: 128_000,
        }
    }
}

/// 预设服务商元数据（覆盖常用云端/国内/自定义兼容与本机后端）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderPreset {
    pub id: &'static str,
    pub display_name: &'static str,
    pub kind: ProviderKind,
    pub default_base_url: &'static str,
    pub default_model: &'static str,
    pub suggested_models: &'static [&'static str],
    pub api_key_env: &'static str,
    pub is_local: bool,
    pub default_caps: ProviderCapabilities,
}

/// 返回内建预设服务商列表（云端常用优先：DeepSeek / Claude / OpenAI / 国内兼容 / 自定义 / 本机）。
pub fn preset_providers() -> Vec<ProviderPreset> {
    vec![
        ProviderPreset {
            id: "deepseek",
            display_name: "DeepSeek",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://api.deepseek.com",
            default_model: "deepseek-chat",
            suggested_models: &["deepseek-chat", "deepseek-reasoner", "deepseek-flash"],
            api_key_env: "DEEPSEEK_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        },
        ProviderPreset {
            id: "anthropic",
            display_name: "Claude (Anthropic)",
            kind: ProviderKind::AnthropicNative,
            default_base_url: "https://api.anthropic.com",
            default_model: "claude-sonnet-4-20250514",
            suggested_models: &[
                "claude-sonnet-4-20250514",
                "claude-opus-4-20250514",
                "claude-3-7-sonnet-latest",
            ],
            api_key_env: "ANTHROPIC_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities {
                supports_vision: true,
                supports_prompt_cache: true,
                context_window: 200_000,
                ..ProviderCapabilities::default()
            },
        },
        ProviderPreset {
            id: "openai",
            display_name: "OpenAI",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://api.openai.com/v1",
            default_model: "gpt-4.1",
            suggested_models: &["gpt-4.1", "o3", "o4-mini", "gpt-4o"],
            api_key_env: "OPENAI_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities {
                supports_vision: true,
                context_window: 128_000,
                ..ProviderCapabilities::default()
            },
        },
        ProviderPreset {
            id: "openai_responses",
            display_name: "OpenAI Responses (Codex / GPT-5)",
            kind: ProviderKind::OpenAiResponses,
            default_base_url: "https://api.openai.com/v1",
            default_model: "gpt-5.2-codex",
            suggested_models: &["gpt-5.2-codex", "gpt-5", "o3", "o4-mini"],
            api_key_env: "OPENAI_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities {
                supports_vision: true,
                supports_reasoning: true,
                supports_prompt_cache: true,
                context_window: 200_000,
                ..ProviderCapabilities::default()
            },
        },
        ProviderPreset {
            id: "gemini",
            display_name: "Google Gemini",
            kind: ProviderKind::GeminiNative,
            default_base_url: "https://generativelanguage.googleapis.com",
            default_model: "gemini-2.5-pro",
            suggested_models: &["gemini-2.5-pro", "gemini-2.5-flash"],
            api_key_env: "GEMINI_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities {
                supports_vision: true,
                supports_reasoning: true,
                supports_prompt_cache: true,
                context_window: 1_000_000,
                ..ProviderCapabilities::default()
            },
        },
        ProviderPreset {
            id: "qwen",
            display_name: "通义千问 DashScope",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
            default_model: "qwen-coder-plus",
            suggested_models: &["qwen-coder-plus", "qwen-max", "qwq-plus"],
            api_key_env: "DASHSCOPE_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        },
        ProviderPreset {
            id: "glm",
            display_name: "智谱 GLM",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://open.bigmodel.cn/api/paas/v4",
            default_model: "glm-4-plus",
            suggested_models: &["glm-4-plus", "glm-z1-air"],
            api_key_env: "ZHIPU_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        },
        ProviderPreset {
            id: "kimi",
            display_name: "Moonshot Kimi",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://api.moonshot.cn/v1",
            default_model: "moonshot-v1-128k",
            suggested_models: &["moonshot-v1-128k", "kimi-latest"],
            api_key_env: "MOONSHOT_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        },
        ProviderPreset {
            id: "minimax",
            display_name: "MiniMax",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://api.minimax.chat/v1",
            default_model: "MiniMax-Text-01",
            suggested_models: &["MiniMax-Text-01"],
            api_key_env: "MINIMAX_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        },
        ProviderPreset {
            id: "doubao",
            display_name: "豆包 Ark",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://ark.cn-beijing.volces.com/api/v3",
            default_model: "doubao-pro-128k",
            suggested_models: &["doubao-pro-128k"],
            api_key_env: "ARK_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        },
        ProviderPreset {
            id: "custom",
            display_name: "自定义 OpenAI 兼容接口",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://api.openai.com/v1",
            default_model: "gpt-4.1",
            suggested_models: &["gpt-4.1"],
            api_key_env: "OPENAI_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        },
        ProviderPreset {
            id: "ollama",
            display_name: "Ollama (本机)",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "http://127.0.0.1:11434/v1",
            default_model: "qwen2.5-coder:7b",
            suggested_models: &["qwen2.5-coder:7b"],
            api_key_env: "",
            is_local: true,
            default_caps: ProviderCapabilities {
                supports_prompt_cache: false,
                context_window: 32_768,
                ..ProviderCapabilities::default()
            },
        },
        ProviderPreset {
            id: "vllm",
            display_name: "vLLM (本机)",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "http://127.0.0.1:8000/v1",
            default_model: "Qwen/Qwen2.5-Coder-7B-Instruct",
            suggested_models: &["Qwen/Qwen2.5-Coder-7B-Instruct"],
            api_key_env: "",
            is_local: true,
            default_caps: ProviderCapabilities::default(),
        },
        ProviderPreset {
            id: "lmstudio",
            display_name: "LM Studio (本机)",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "http://127.0.0.1:1234/v1",
            default_model: "local-model",
            suggested_models: &["local-model"],
            api_key_env: "",
            is_local: true,
            default_caps: ProviderCapabilities::default(),
        },
    ]
}

/// API Key 解析结果（仅服务端内存使用，向前端只暴露来源标签而不回传明文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCredential {
    pub api_key: String,
    pub source: String,
}

/// 按优先级解析服务商 API Key：`显式输入 > 环境变量 > 0600 凭据文件`。
pub fn resolve_api_key(
    provider_id: &str,
    explicit_key: &str,
    credentials_path: Option<&Path>,
) -> ResolvedCredential {
    let trimmed = explicit_key.trim();
    if !trimmed.is_empty() {
        return ResolvedCredential {
            api_key: trimmed.to_string(),
            source: "explicit".to_string(),
        };
    }

    if let Some(preset) = find_preset(provider_id)
        && !preset.api_key_env.is_empty()
        && let Ok(val) = std::env::var(preset.api_key_env)
        && !val.trim().is_empty()
    {
        return ResolvedCredential {
            api_key: val.trim().to_string(),
            source: format!("env:{}", preset.api_key_env),
        };
    }

    if let Some(path) = credentials_path
        && path.is_file()
        && let Ok(raw) = fs::read_to_string(path)
        && let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(&raw)
    {
        let pid = provider_id.trim().to_ascii_lowercase();
        if let Some(val) = map.get(&pid)
            && !val.trim().is_empty()
        {
            return ResolvedCredential {
                api_key: val.trim().to_string(),
                source: "credentials".to_string(),
            };
        }
    }

    ResolvedCredential {
        api_key: String::new(),
        source: "none".to_string(),
    }
}

/// 查询当前服务商是否存在可用凭据（不返回明文内容）。
pub fn credential_status(provider_id: &str, credentials_path: Option<&Path>) -> (bool, String) {
    let res = resolve_api_key(provider_id, "", credentials_path);
    (!res.api_key.is_empty(), res.source)
}

/// 将用户输入的 API Key 原子保存到 `0600` 凭据文件（`credentials.json`）。
pub fn save_provider_credential(
    credentials_path: &Path,
    provider_id: &str,
    api_key: &str,
) -> io::Result<()> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Some(parent) = credentials_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut map: BTreeMap<String, String> = if credentials_path.is_file() {
        fs::read_to_string(credentials_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    map.insert(provider_id.trim().to_ascii_lowercase(), trimmed.to_string());
    let body = serde_json::to_vec_pretty(&map)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = credentials_path.with_extension("json.tmp");
    fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, credentials_path)?;
    Ok(())
}

/// 从 `credentials.json` 原子删除指定服务商保存的 API Key，并保持 Unix `0600` 权限。
pub fn delete_provider_credential(credentials_path: &Path, provider_id: &str) -> io::Result<bool> {
    if !credentials_path.is_file() {
        return Ok(false);
    }
    let mut map: BTreeMap<String, String> = fs::read_to_string(credentials_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let key = provider_id.trim().to_ascii_lowercase();
    let removed = map.remove(&key).is_some();
    if !removed {
        return Ok(false);
    }
    let body = serde_json::to_vec_pretty(&map)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = credentials_path.with_extension("json.tmp");
    fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, credentials_path)?;
    Ok(true)
}

/// 判断模型名是否默认具备较强推理能力。
pub fn model_supports_reasoning(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return false;
    }
    if matches!(m.as_str(), "o1" | "o3" | "o4" | "r1")
        || m.starts_with("o1-")
        || m.starts_with("o3-")
        || m.starts_with("o4-")
    {
        return true;
    }
    const PATTERNS: &[&str] = &[
        "reasoner",
        "-r1",
        "r1-",
        "thinking",
        "qwq",
        "glm-z1",
        "opus-4",
        "sonnet-4",
        "claude-3-7",
        "gpt-5",
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-3",
        "k1.5",
        "k2",
    ];
    PATTERNS.iter().any(|p| m.contains(p))
}

/// 过滤掉明显非对话/编程用途的模型（如 embedding、语音、生图、审校）。
pub fn is_chat_capable_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return false;
    }
    const EXCLUDE: &[&str] = &[
        "embedding",
        "bge-",
        "rerank",
        "whisper",
        "transcribe",
        "tts-",
        "-tts",
        "dall-e",
        "gpt-image",
        "imagen",
        "flux",
        "sdxl",
        "moderation",
        "omni-moderation",
        "realtime",
        "audio-preview",
        "sora",
        "veo-",
    ];
    !EXCLUDE.iter().any(|p| m.contains(p))
}

/// 从服务商发现或预设回退得到的单个可用模型条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub provider: String,
    pub provider_name: String,
    pub id: String,
    pub display_name: String,
    pub provider_kind: String,
    pub supports_reasoning_effort: bool,
    pub supports_vision: bool,
    pub supports_reasoning: bool,
    pub context_window: u32,
    /// `"live"` 表示接口实时拉取，`"preset"` 表示预设兜底。
    pub source: String,
}

/// 单个服务商一次模型拉取结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModelsResult {
    pub provider: String,
    pub provider_name: String,
    pub base_url: String,
    pub models: Vec<DiscoveredModel>,
    pub fetched_live: bool,
    pub error: Option<String>,
}

/// 按服务商标识查找预设配置。
pub fn find_preset(id: &str) -> Option<ProviderPreset> {
    let lower = id.trim().to_ascii_lowercase();
    preset_providers().into_iter().find(|p| p.id == lower)
}

/// 运行时服务商连接配置（手写 `Debug` 确保永不打印 `api_key`）。
#[derive(Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    /// 供应商类型（预设 id），与连接编号 `id` 分开。
    pub preset_id: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub egress_mode: DataEgressMode,
    pub capabilities: ProviderCapabilities,
    pub max_retries: u32,
    pub retry_base_delay_ms: u64,
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &format!("[REDACTED len={}]", self.api_key.len()))
            .field("egress_mode", &self.egress_mode)
            .field("capabilities", &self.capabilities)
            .finish()
    }
}

/// 按模型名判断是否默认支持视觉/图片输入。
pub fn model_supports_vision(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return false;
    }
    const PATTERNS: &[&str] = &[
        "deepseek-flash",
        "-vl",
        "vision",
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "claude-3",
        "claude-4",
        "claude-sonnet",
        "claude-opus",
        "claude-haiku",
        "gemini",
        "glm-4v",
        "kimi-latest",
        "llava",
        "minicpm-v",
    ];
    PATTERNS.iter().any(|p| m.contains(p))
}

impl ProviderConfig {
    pub fn from_preset_or_default(
        provider_id: &str,
        model_override: Option<&str>,
        base_url_override: Option<&str>,
        api_key: String,
        egress_mode: DataEgressMode,
    ) -> Self {
        let preset = find_preset(provider_id).unwrap_or_else(|| ProviderPreset {
            id: "custom",
            display_name: "自定义 OpenAI 兼容接口",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://api.openai.com/v1",
            default_model: "gpt-4.1",
            suggested_models: &["gpt-4.1"],
            api_key_env: "OPENAI_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        });
        let resolved_model = model_override
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(preset.default_model)
            .to_string();
        let mut capabilities = preset.default_caps;
        capabilities.supports_vision =
            capabilities.supports_vision || model_supports_vision(&resolved_model);
        Self {
            id: provider_id.trim().to_string(),
            preset_id: preset.id.to_string(),
            kind: preset.kind,
            base_url: base_url_override
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(preset.default_base_url)
                .trim_end_matches('/')
                .to_string(),
            model: resolved_model,
            api_key,
            egress_mode,
            capabilities,
            max_retries: 3,
            retry_base_delay_ms: 250,
        }
    }

    /// 按连接构造运行时配置：地址、类型和能力只取连接配置。
    pub fn from_connection(
        conn: &harnix_workspace::config::ProviderConnectionConfig,
        model: &str,
        api_key: String,
        egress_mode: DataEgressMode,
    ) -> Self {
        let preset = find_preset(&conn.kind).unwrap_or_else(|| ProviderPreset {
            id: "custom",
            display_name: "自定义 OpenAI 兼容接口",
            kind: ProviderKind::OpenAiCompat,
            default_base_url: "https://api.openai.com/v1",
            default_model: "gpt-4.1",
            suggested_models: &["gpt-4.1"],
            api_key_env: "OPENAI_API_KEY",
            is_local: false,
            default_caps: ProviderCapabilities::default(),
        });
        let resolved_model = if model.trim().is_empty() {
            preset.default_model.to_string()
        } else {
            model.trim().to_string()
        };
        let mut capabilities = preset.default_caps;
        capabilities.supports_vision =
            capabilities.supports_vision || model_supports_vision(&resolved_model);
        Self {
            id: conn.id.clone(),
            preset_id: preset.id.to_string(),
            kind: preset.kind,
            base_url: crate::connections::effective_base_url(conn),
            model: resolved_model,
            api_key,
            egress_mode,
            capabilities,
            max_retries: 3,
            retry_base_delay_ms: 250,
        }
    }
}

/// 推理等级支持按实际发送逻辑判断：Anthropic 映射 thinking budget，OpenAI/自定义支持，DeepSeek/Ollama 不发。
pub fn model_supports_reasoning_effort(kind: &str, model: &str) -> bool {
    match kind.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "openai_responses" | "gemini" => true,
        "deepseek" | "ollama" => false,
        "openai" | "custom" => true,
        _ => {
            let m = model.to_ascii_lowercase();
            m.starts_with("o1")
                || m.starts_with("o3")
                || m.starts_with("o4")
                || m.starts_with("gpt-5")
                || m.contains("codex")
        }
    }
}

/// D60 数据出境检查：`LocalOnly` 模式下仅允许 loopback 地址通信。
pub fn check_egress_allowed(base_url: &str, mode: DataEgressMode) -> Result<(), ProviderError> {
    let parsed = Url::parse(base_url).map_err(|err| ProviderError::Fatal {
        code: "INVALID_BASE_URL".to_string(),
        message: format!("服务商 URL 非法 ({base_url}): {err}"),
    })?;
    let host = parsed.host_str().unwrap_or("");
    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    if mode == DataEgressMode::LocalOnly && !is_loopback {
        return Err(ProviderError::Fatal {
            code: "DATA_EGRESS_BLOCKED".to_string(),
            message: format!(
                "当前处于 D60 local_only（零外发）模式，已阻止向非本机端点 {host} 发送上下文；请改用本机端点或显式开启 client_proxy / cloud_direct"
            ),
        });
    }
    Ok(())
}

/// 统一语义中间层：消息角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

/// 工具结果附带的多模态附件（如 `fs_read` 读取的工作区截图/图片）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolAttachment {
    Image {
        #[serde(default)]
        path: String,
        mime: String,
        url_or_data: String,
    },
}

/// 统一语义中间层：结构化内容块（FR-F1/F2）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    RedactedReasoning {
        data: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolResult {
        tool_call_id: String,
        content: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<ToolAttachment>,
    },
    ImageRef {
        mime: String,
        url_or_data: String,
    },
}

/// 统一语义消息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: Vec<ContentBlock>,
}

impl ChatMessage {
    pub fn text(role: ChatRole, text: impl Into<String>) -> Self {
        Self {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }
}

/// 工具模式定义。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// 推理强度 / 思考预算档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    #[default]
    Auto,
    Low,
    Medium,
    High,
}

impl ReasoningEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "default" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// 统一推理请求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub stream: bool,
    #[serde(default)]
    pub reasoning_effort: ReasoningEffort,
}

/// 用量统计（含未定型厂商扩展字段保留）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub raw: Option<Value>,
}

/// 能力降级提示（FR-F3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DegradationNotice {
    pub capability: String,
    pub message: String,
}

/// 流式增量事件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StreamDelta {
    Text(String),
    Reasoning(String),
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    Usage(Usage),
    Done,
}

/// 统一完整响应。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatResponse {
    pub provider_id: String,
    pub model: String,
    pub content: Vec<ContentBlock>,
    pub usage: Usage,
    pub stop_reason: String,
    pub degradations: Vec<DegradationNotice>,
}

impl ChatResponse {
    pub fn text_concat(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn reasoning_concat(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Reasoning { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn tool_calls(&self) -> Vec<(&str, &str, &Value)> {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                } => Some((id.as_str(), name.as_str(), arguments)),
                _ => None,
            })
            .collect()
    }
}

/// 运行时三类错误模型（`docs/design/agent.md` 第 3 节）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    Retryable {
        status: Option<u16>,
        retry_after_ms: Option<u64>,
        message: String,
    },
    ContextTooLong {
        message: String,
    },
    Fatal {
        code: String,
        message: String,
    },
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retryable {
                status,
                retry_after_ms,
                message,
            } => write!(
                f,
                "可重试错误 (status={status:?}, retry_after_ms={retry_after_ms:?}): {message}"
            ),
            Self::ContextTooLong { message } => write!(f, "上下文过长: {message}"),
            Self::Fatal { code, message } => write!(f, "不可恢复错误 [{code}]: {message}"),
        }
    }
}

impl std::error::Error for ProviderError {}

pub type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// 统一 Provider 适配器接口。
pub trait ProviderAdapter: Send + Sync {
    fn adapter_name(&self) -> &'static str;
    fn complete<'a>(
        &'a self,
        cfg: &'a ProviderConfig,
        req: &'a ChatRequest,
        stream_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    ) -> BoxFuture<'a, Result<ChatResponse, ProviderError>>;
}

/// 返回对应的内置适配器。
pub fn adapter_for_kind(kind: ProviderKind) -> Arc<dyn ProviderAdapter> {
    match kind {
        ProviderKind::OpenAiCompat => Arc::new(OpenAiCompatAdapter),
        ProviderKind::AnthropicNative => Arc::new(AnthropicNativeAdapter),
        ProviderKind::OpenAiResponses => {
            Arc::new(crate::provider_protocols::OpenAiResponsesAdapter)
        }
        ProviderKind::GeminiNative => Arc::new(crate::provider_protocols::GeminiNativeAdapter),
    }
}

/// 根据能力清单预先对齐请求，并记录所有显式降级条目（FR-F3）。
pub fn negotiate_capabilities(
    cfg: &ProviderConfig,
    req: &ChatRequest,
) -> (ChatRequest, Vec<DegradationNotice>) {
    let mut adjusted = req.clone();
    let mut degradations = Vec::new();

    if adjusted.stream && !cfg.capabilities.supports_streaming {
        adjusted.stream = false;
        degradations.push(DegradationNotice {
            capability: "streaming".to_string(),
            message: format!("模型 {} 不支持流式输出，已显式降级为整包响应", cfg.model),
        });
    }

    if !adjusted.tools.is_empty() && !cfg.capabilities.supports_tools {
        let tool_summary = adjusted
            .tools
            .iter()
            .map(|t| format!("- {}: {}", t.name, t.description))
            .collect::<Vec<_>>()
            .join("\n");
        adjusted.tools.clear();
        adjusted.messages.insert(
            0,
            ChatMessage::text(
                ChatRole::System,
                format!(
                    "当前模型未声明原生工具调用支持，以下工具清单仅供分析建议：\n{tool_summary}"
                ),
            ),
        );
        degradations.push(DegradationNotice {
            capability: "tools".to_string(),
            message: format!(
                "模型 {} 未开启 tools 能力，已降级为纯文本顾问建议模式",
                cfg.model
            ),
        });
    }

    if !cfg.capabilities.supports_vision {
        let mut stripped = false;
        for msg in &mut adjusted.messages {
            let before = msg.content.len();
            msg.content
                .retain(|b| !matches!(b, ContentBlock::ImageRef { .. }));
            if msg.content.len() != before {
                stripped = true;
                msg.content.push(ContentBlock::Text {
                    text: "[图片输入已省略：当前模型未声明视觉支持]".to_string(),
                });
            }
            for blk in &mut msg.content {
                if let ContentBlock::ToolResult {
                    attachments,
                    content,
                    ..
                } = blk
                    && !attachments.is_empty()
                {
                    attachments.clear();
                    stripped = true;
                    if !content.contains("不支持视觉") {
                        content.push_str("\n[图片附件已省略：当前模型未声明视觉支持]");
                    }
                }
            }
        }
        if stripped {
            degradations.push(DegradationNotice {
                capability: "vision".to_string(),
                message: format!("模型 {} 不支持图像输入，已降级为文本占位说明", cfg.model),
            });
        }
    }

    (adjusted, degradations)
}

/// OpenAI 兼容适配器：覆盖 OpenAI、国内兼容端点与本机 Ollama / vLLM / LM Studio。
pub struct OpenAiCompatAdapter;

impl ProviderAdapter for OpenAiCompatAdapter {
    fn adapter_name(&self) -> &'static str {
        "openai_compat"
    }

    fn complete<'a>(
        &'a self,
        cfg: &'a ProviderConfig,
        req: &'a ChatRequest,
        stream_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    ) -> BoxFuture<'a, Result<ChatResponse, ProviderError>> {
        Box::pin(async move {
            check_egress_allowed(&cfg.base_url, cfg.egress_mode)?;
            let (eff_req, degradations) = negotiate_capabilities(cfg, req);

            let endpoint = if cfg.base_url.ends_with("/chat/completions") {
                cfg.base_url.clone()
            } else {
                format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'))
            };

            let mut headers = Vec::new();
            if !cfg.api_key.trim().is_empty() {
                headers.push((
                    "Authorization".to_string(),
                    format!("Bearer {}", cfg.api_key.trim()),
                ));
            }

            let body = build_openai_payload(cfg, &eff_req);
            let body_bytes = serde_json::to_vec(&body).map_err(|e| ProviderError::Fatal {
                code: "SERIALIZE_FAILED".to_string(),
                message: e.to_string(),
            })?;

            if eff_req.stream {
                let mut acc = OpenAiStreamAccumulator::new(&cfg.id, &cfg.model, degradations);
                post_json_stream(&endpoint, &headers, body_bytes, |ev_name, data| {
                    acc.feed_sse(ev_name, data, stream_tx.as_ref())
                })
                .await?;
                acc.finish(stream_tx.as_ref())
            } else {
                let resp_bytes = post_json_bytes(&endpoint, &headers, body_bytes).await?;
                parse_openai_non_stream(&cfg.id, &cfg.model, &resp_bytes, degradations)
            }
        })
    }
}

/// Anthropic 原生适配器：适配 `/v1/messages`、top-level system、thinking 与 tool_use/tool_result。
pub struct AnthropicNativeAdapter;

impl ProviderAdapter for AnthropicNativeAdapter {
    fn adapter_name(&self) -> &'static str {
        "anthropic_native"
    }

    fn complete<'a>(
        &'a self,
        cfg: &'a ProviderConfig,
        req: &'a ChatRequest,
        stream_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    ) -> BoxFuture<'a, Result<ChatResponse, ProviderError>> {
        Box::pin(async move {
            check_egress_allowed(&cfg.base_url, cfg.egress_mode)?;
            let (eff_req, degradations) = negotiate_capabilities(cfg, req);

            let endpoint = if cfg.base_url.ends_with("/v1/messages") {
                cfg.base_url.clone()
            } else if cfg.base_url.ends_with("/v1") {
                format!("{}/messages", cfg.base_url.trim_end_matches('/'))
            } else {
                format!("{}/v1/messages", cfg.base_url.trim_end_matches('/'))
            };

            let mut headers = vec![("anthropic-version".to_string(), "2023-06-01".to_string())];
            if !cfg.api_key.trim().is_empty() {
                headers.push(("x-api-key".to_string(), cfg.api_key.trim().to_string()));
            }

            let body = build_anthropic_payload(cfg, &eff_req);
            let body_bytes = serde_json::to_vec(&body).map_err(|e| ProviderError::Fatal {
                code: "SERIALIZE_FAILED".to_string(),
                message: e.to_string(),
            })?;

            if eff_req.stream {
                let mut acc = AnthropicStreamAccumulator::new(&cfg.id, &cfg.model, degradations);
                post_json_stream(&endpoint, &headers, body_bytes, |ev_name, data| {
                    acc.feed_sse(ev_name, data, stream_tx.as_ref())
                })
                .await?;
                acc.finish(stream_tx.as_ref())
            } else {
                let resp_bytes = post_json_bytes(&endpoint, &headers, body_bytes).await?;
                parse_anthropic_non_stream(&cfg.id, &cfg.model, &resp_bytes, degradations)
            }
        })
    }
}

/// 韧性调用包装器：三类错误退避重试。
pub struct ResilientProvider {
    pub config: ProviderConfig,
}

impl ResilientProvider {
    pub fn new(config: ProviderConfig) -> Self {
        Self { config }
    }

    pub async fn complete(
        &mut self,
        req: &ChatRequest,
        stream_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<ChatResponse, ProviderError> {
        let adapter = adapter_for_kind(self.config.kind);
        let max_attempts = self.config.max_retries.saturating_add(1).max(1);
        let mut last_err = None;

        for attempt in 0..max_attempts {
            match adapter.complete(&self.config, req, stream_tx.clone()).await {
                Ok(resp) => return Ok(resp),
                Err(ProviderError::Retryable {
                    retry_after_ms,
                    message,
                    status,
                }) => {
                    last_err = Some(ProviderError::Retryable {
                        status,
                        retry_after_ms,
                        message,
                    });
                    if attempt + 1 < max_attempts {
                        let exp = self
                            .config
                            .retry_base_delay_ms
                            .saturating_mul(1u64 << attempt.min(5));
                        let delay_ms = retry_after_ms.unwrap_or(exp).min(15_000);
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                }
                Err(other) => return Err(other),
            }
        }

        Err(last_err.unwrap_or_else(|| ProviderError::Fatal {
            code: "RETRY_EXHAUSTED".to_string(),
            message: "重试次数已用尽".to_string(),
        }))
    }
}

/// 零额外依赖 Base64 编码（供多模态图片内联传输使用）。
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 基于文件魔数识别常见图片 MIME 类型（拒绝伪造扩展名）。
pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn format_image_data_url(mime: &str, url_or_data: &str) -> String {
    if url_or_data.starts_with("data:")
        || url_or_data.starts_with("http://")
        || url_or_data.starts_with("https://")
    {
        url_or_data.to_string()
    } else {
        format!("data:{mime};base64,{url_or_data}")
    }
}

pub(crate) fn split_base64_image<'a>(mime: &'a str, url_or_data: &'a str) -> (&'a str, &'a str) {
    if let Some(rest) = url_or_data.strip_prefix("data:")
        && let Some((media_part, data_part)) = rest.split_once(";base64,")
    {
        let media = if media_part.trim().is_empty() {
            mime
        } else {
            media_part.trim()
        };
        return (media, data_part);
    }
    (mime, url_or_data)
}

// ---------------- OpenAI 兼容载荷编解码 ----------------

fn build_openai_payload(cfg: &ProviderConfig, req: &ChatRequest) -> Value {
    let last_user_idx = req.messages.iter().rposition(|m| m.role == ChatRole::User);
    let is_reasoner = cfg.model.to_ascii_lowercase().contains("reasoner");
    let mut msgs = Vec::new();
    for (msg_idx, msg) in req.messages.iter().enumerate() {
        match msg.role {
            ChatRole::System => {
                let mut text_parts = Vec::new();
                for block in &msg.content {
                    if let ContentBlock::Text { text } = block {
                        text_parts.push(text.clone());
                    }
                }
                msgs.push(json!({
                    "role": "system",
                    "content": text_parts.join("\n"),
                }));
            }
            ChatRole::User => {
                let has_image = msg
                    .content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ImageRef { .. }));
                if !has_image {
                    let mut text_parts = Vec::new();
                    for block in &msg.content {
                        if let ContentBlock::Text { text } = block {
                            text_parts.push(text.clone());
                        }
                    }
                    msgs.push(json!({
                        "role": "user",
                        "content": text_parts.join("\n"),
                    }));
                } else {
                    let mut parts = Vec::new();
                    for block in &msg.content {
                        match block {
                            ContentBlock::Text { text } => {
                                parts.push(json!({ "type": "text", "text": text }));
                            }
                            ContentBlock::ImageRef { mime, url_or_data } => {
                                parts.push(json!({
                                    "type": "image_url",
                                    "image_url": {
                                        "url": format_image_data_url(mime, url_or_data),
                                    }
                                }));
                            }
                            _ => {}
                        }
                    }
                    msgs.push(json!({
                        "role": "user",
                        "content": parts,
                    }));
                }
            }
            ChatRole::Assistant => {
                let mut text_parts = Vec::new();
                let mut reasoning_parts = Vec::new();
                let mut tool_calls = Vec::new();
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => text_parts.push(text.clone()),
                        ContentBlock::Reasoning { text, .. } => reasoning_parts.push(text.clone()),
                        ContentBlock::RedactedReasoning { .. } => {}
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            let arg_str = serde_json::to_string(arguments)
                                .unwrap_or_else(|_| "{}".to_string());
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": arg_str,
                                }
                            }));
                        }
                        ContentBlock::ToolResult { .. } | ContentBlock::ImageRef { .. } => {}
                    }
                }
                let mut obj = serde_json::Map::new();
                obj.insert("role".to_string(), Value::String("assistant".to_string()));
                if !text_parts.is_empty() || tool_calls.is_empty() {
                    obj.insert("content".to_string(), Value::String(text_parts.join("\n")));
                } else {
                    obj.insert("content".to_string(), Value::Null);
                }
                if !tool_calls.is_empty() {
                    obj.insert("tool_calls".to_string(), Value::Array(tool_calls));
                }
                if last_user_idx.is_none_or(|u| msg_idx > u) {
                    if !reasoning_parts.is_empty() {
                        obj.insert(
                            "reasoning_content".to_string(),
                            Value::String(reasoning_parts.join("\n")),
                        );
                    } else if obj.contains_key("tool_calls") && is_reasoner {
                        obj.insert(
                            "reasoning_content".to_string(),
                            Value::String(String::new()),
                        );
                    }
                }
                msgs.push(Value::Object(obj));
            }
            ChatRole::Tool => {
                let mut pending_images: Vec<(String, String)> = Vec::new();
                for block in &msg.content {
                    if let ContentBlock::ToolResult {
                        tool_call_id,
                        content,
                        attachments,
                        ..
                    } = block
                    {
                        msgs.push(json!({
                            "role": "tool",
                            "tool_call_id": tool_call_id,
                            "content": content,
                        }));
                        for att in attachments {
                            let ToolAttachment::Image {
                                path, url_or_data, ..
                            } = att;
                            pending_images.push((path.clone(), url_or_data.clone()));
                        }
                    }
                }
                // OpenAI Chat Completions 的 role="tool" 不支持 image_url，紧跟一条 user 视觉附件消息供模型观察
                if !pending_images.is_empty() {
                    let mut parts = Vec::with_capacity(pending_images.len() * 2);
                    for (path, url_or_data) in pending_images {
                        let label = if path.is_empty() {
                            "[工具读取的图片附件]".to_string()
                        } else {
                            format!("[工具读取的工作区图片：{path}]")
                        };
                        parts.push(json!({ "type": "text", "text": label }));
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": url_or_data }
                        }));
                    }
                    msgs.push(json!({
                        "role": "user",
                        "content": parts,
                    }));
                }
            }
        }
    }

    let mut payload = serde_json::Map::new();
    payload.insert("model".to_string(), Value::String(cfg.model.clone()));
    payload.insert("messages".to_string(), Value::Array(msgs));
    payload.insert(
        "max_tokens".to_string(),
        Value::Number(req.max_tokens.into()),
    );
    payload.insert("stream".to_string(), Value::Bool(req.stream));
    if req.stream && cfg.preset_id != "ollama" {
        payload.insert(
            "stream_options".to_string(),
            json!({ "include_usage": true }),
        );
    }
    if let Some(temp) = req.temperature {
        payload.insert("temperature".to_string(), json!(temp));
    }
    if req.reasoning_effort != ReasoningEffort::Auto && supports_openai_reasoning_effort(cfg) {
        payload.insert(
            "reasoning_effort".to_string(),
            Value::String(req.reasoning_effort.as_str().to_string()),
        );
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }
                })
            })
            .collect();
        payload.insert("tools".to_string(), Value::Array(tools));
    }
    Value::Object(payload)
}

fn supports_openai_reasoning_effort(cfg: &ProviderConfig) -> bool {
    model_supports_reasoning_effort(&cfg.preset_id, &cfg.model)
}

pub(crate) fn response_error(code: &str, message: &str) -> ProviderError {
    ProviderError::Fatal {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

fn parse_response_json(bytes: &[u8]) -> Result<Value, ProviderError> {
    let val: Value = serde_json::from_slice(bytes)
        .map_err(|_| response_error("INVALID_JSON", "模型响应中的 JSON 不完整或格式错误"))?;
    if !val.is_object() {
        return Err(response_error("INVALID_RESPONSE", "模型响应应为 JSON 对象"));
    }
    // 服务端可能在 HTTP 200 的响应中报告错误。错误正文可能含密钥或请求内容。
    if !val["error"].is_null() || val["type"] == "error" {
        return Err(model_error());
    }
    Ok(val)
}

fn model_error() -> ProviderError {
    response_error("PROVIDER_ERROR", "模型服务返回了错误事件")
}

pub(crate) fn incomplete_response() -> ProviderError {
    response_error("INCOMPLETE_RESPONSE", "模型回复缺少结束信号")
}

pub(crate) fn refused_response() -> ProviderError {
    response_error("RESPONSE_REFUSED", "模型拒绝回答或回复被过滤")
}

fn check_stop_reason(kind: ProviderKind, value: &Value) -> Result<Option<&str>, ProviderError> {
    if value.is_null() {
        return Ok(None);
    }
    match (kind, value.as_str()) {
        (
            ProviderKind::OpenAiCompat | ProviderKind::OpenAiResponses,
            Some("stop" | "tool_calls"),
        )
        | (ProviderKind::AnthropicNative, Some("end_turn" | "stop_sequence" | "tool_use"))
        | (ProviderKind::GeminiNative, Some("STOP" | "stop" | "tool_calls")) => Ok(value.as_str()),
        (_, Some("length" | "max_tokens" | "MAX_TOKENS" | "model_context_window_exceeded")) => Err(
            response_error("RESPONSE_TRUNCATED", "模型达到长度限制，回复已截断"),
        ),
        (_, Some("refusal" | "content_filter" | "SAFETY" | "RECITATION")) => {
            Err(refused_response())
        }
        (_, Some("pause_turn")) => Err(response_error("RESPONSE_PAUSED", "模型暂停了本轮回复")),
        _ => Err(response_error(
            "INVALID_STOP_REASON",
            "无法识别模型的结束原因",
        )),
    }
}

fn invalid_tool_call() -> ProviderError {
    response_error(
        "INVALID_TOOL_CALL",
        "工具调用不完整、编号重复或与结束原因不符",
    )
}

pub(crate) fn invalid_tool_arguments() -> ProviderError {
    response_error("INVALID_TOOL_ARGUMENTS", "工具参数必须是完整的 JSON 对象")
}

pub(crate) fn parse_tool_arguments(raw: &str) -> Result<Value, ProviderError> {
    serde_json::from_str(raw).map_err(|_| invalid_tool_arguments())
}

// 先检查本轮的全部工具，避免前几个调用已经执行才发现后面的参数残缺。
pub(crate) fn checked_response(
    response: ChatResponse,
    tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
) -> Result<ChatResponse, ProviderError> {
    let mut ids = BTreeSet::new();
    let mut has_text = false;
    for block in &response.content {
        match block {
            ContentBlock::Text { text } => has_text |= !text.trim().is_empty(),
            ContentBlock::ToolCall {
                id,
                name,
                arguments,
            } => {
                if id.trim().is_empty() || name.trim().is_empty() || !ids.insert(id) {
                    return Err(invalid_tool_call());
                }
                if !arguments.is_object() {
                    return Err(invalid_tool_arguments());
                }
            }
            _ => {}
        }
    }
    let has_tools = !ids.is_empty();
    let expects_tools = matches!(response.stop_reason.as_str(), "tool_calls" | "tool_use");
    if expects_tools != has_tools {
        return Err(invalid_tool_call());
    }
    if !has_text && !has_tools {
        return Err(response_error(
            "EMPTY_RESPONSE",
            "模型没有返回正文或工具调用",
        ));
    }
    if let Some(sender) = tx {
        let _ = sender.send(StreamDelta::Done);
    }
    Ok(response)
}

fn openai_tools<'a>(choice: &Value, msg: &'a Value) -> Result<&'a [Value], ProviderError> {
    if !choice["error"].is_null() || !msg["error"].is_null() {
        return Err(model_error());
    }
    if !msg["refusal"].is_null() && msg["refusal"] != "" {
        return Err(refused_response());
    }
    if !msg["content"].is_null() && !msg["content"].is_string() {
        return Err(response_error("INVALID_RESPONSE", "模型回复的正文格式错误"));
    }
    let calls = match &msg["tool_calls"] {
        Value::Null => return Ok(&[]),
        Value::Array(calls) => calls,
        _ => return Err(invalid_tool_call()),
    };
    for call in calls {
        let func = &call["function"];
        if (call["id"].is_null() && !func.is_object())
            || (!call["type"].is_null() && call["type"] != "function")
            || (!call["id"].is_null() && !call["id"].is_string())
            || (!func.is_null() && !func.is_object())
            || (!func["name"].is_null() && !func["name"].is_string())
        {
            return Err(invalid_tool_call());
        }
    }
    Ok(calls)
}

fn parse_openai_non_stream(
    provider_id: &str,
    model: &str,
    bytes: &[u8],
    degradations: Vec<DegradationNotice>,
) -> Result<ChatResponse, ProviderError> {
    let val = parse_response_json(bytes)?;
    let mut blocks = Vec::new();
    let choice = val
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .ok_or_else(|| ProviderError::Fatal {
            code: "MISSING_CHOICES".to_string(),
            message: "响应缺少 choices 数组".to_string(),
        })?;
    let msg = choice.get("message").unwrap_or(&Value::Null);
    let stop_reason = check_stop_reason(ProviderKind::OpenAiCompat, &choice["finish_reason"])?;
    let tools = openai_tools(choice, msg)?;
    if let Some(reasoning) = msg
        .get("reasoning_content")
        .or_else(|| msg.get("reasoning"))
        .and_then(Value::as_str)
        && !reasoning.is_empty()
    {
        blocks.push(ContentBlock::Reasoning {
            text: reasoning.to_string(),
            signature: None,
        });
    }
    if let Some(text) = msg.get("content").and_then(Value::as_str)
        && !text.is_empty()
    {
        blocks.push(ContentBlock::Text {
            text: text.to_string(),
        });
    }
    for tc in tools {
        let func = &tc["function"];
        let args_raw = func["arguments"]
            .as_str()
            .ok_or_else(invalid_tool_arguments)?;
        blocks.push(ContentBlock::ToolCall {
            id: tc["id"].as_str().unwrap_or_default().to_owned(),
            name: func["name"].as_str().unwrap_or_default().to_owned(),
            arguments: parse_tool_arguments(args_raw)?,
        });
    }

    let usage_val = val.get("usage");
    let usage = Usage {
        input_tokens: usage_val
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        output_tokens: usage_val
            .and_then(|u| u.get("completion_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_read_tokens: usage_val
            .and_then(|u| {
                u.get("prompt_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
                    .or_else(|| u.get("prompt_cache_hit_tokens"))
            })
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write_tokens: 0,
        raw: usage_val.cloned(),
    };
    checked_response(
        ChatResponse {
            provider_id: provider_id.to_string(),
            model: model.to_string(),
            content: blocks,
            usage,
            stop_reason: stop_reason.unwrap_or("stop").to_owned(),
            degradations,
        },
        None,
    )
}

#[derive(Default)]
struct OpenAiPartialTool {
    id: String,
    name: String,
    arguments: String,
}

struct OpenAiStreamAccumulator {
    provider_id: String,
    model: String,
    degradations: Vec<DegradationNotice>,
    reasoning: String,
    text: String,
    tools: BTreeMap<usize, OpenAiPartialTool>,
    usage: Usage,
    stop_reason: Option<String>,
    done: bool,
}

impl OpenAiStreamAccumulator {
    fn new(provider_id: &str, model: &str, degradations: Vec<DegradationNotice>) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            model: model.to_string(),
            degradations,
            reasoning: String::new(),
            text: String::new(),
            tools: BTreeMap::new(),
            usage: Usage::default(),
            stop_reason: None,
            done: false,
        }
    }

    fn feed_sse(
        &mut self,
        event: Option<&str>,
        data: &str,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<(), ProviderError> {
        if event == Some("error") {
            return Err(model_error());
        }
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let val = parse_response_json(trimmed.as_bytes())?;
        if let Some(usage_val) = val.get("usage")
            && !usage_val.is_null()
        {
            self.usage = Usage {
                input_tokens: usage_val
                    .get("prompt_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.usage.input_tokens),
                output_tokens: usage_val
                    .get("completion_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.usage.output_tokens),
                cache_read_tokens: usage_val
                    .get("prompt_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
                    .or_else(|| usage_val.get("prompt_cache_hit_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(self.usage.cache_read_tokens),
                cache_write_tokens: 0,
                raw: Some(usage_val.clone()),
            };
            if let Some(sender) = tx {
                let _ = sender.send(StreamDelta::Usage(self.usage.clone()));
            }
        }
        let Some(choice) = val["choices"].get(0) else {
            if val["choices"].is_array() || val["usage"].is_object() {
                return Ok(());
            }
            return Err(response_error(
                "INVALID_RESPONSE",
                "模型响应缺少 choices 数组",
            ));
        };
        if self.done || self.stop_reason.is_some() {
            return Err(response_error(
                "INVALID_RESPONSE",
                "模型在结束后继续发送内容",
            ));
        }
        self.stop_reason = check_stop_reason(ProviderKind::OpenAiCompat, &choice["finish_reason"])?
            .map(str::to_owned);
        let delta = &choice["delta"];
        let tools = openai_tools(choice, delta)?;
        if !delta.is_object() && (!delta.is_null() || self.stop_reason.is_none()) {
            return Err(response_error("INVALID_RESPONSE", "模型响应缺少增量内容"));
        }
        if let Some(r) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
            && !r.is_empty()
        {
            self.reasoning.push_str(r);
            if let Some(sender) = tx {
                let _ = sender.send(StreamDelta::Reasoning(r.to_string()));
            }
        }
        if let Some(t) = delta.get("content").and_then(Value::as_str)
            && !t.is_empty()
        {
            self.text.push_str(t);
            if let Some(sender) = tx {
                let _ = sender.send(StreamDelta::Text(t.to_string()));
            }
        }
        for (fallback_idx, tc) in tools.iter().enumerate() {
            let idx = match tc.get("index") {
                Some(index) => index.as_u64().ok_or_else(invalid_tool_call)? as usize,
                None => fallback_idx,
            };
            let entry = self.tools.entry(idx).or_default();
            if let Some(id) = tc["id"].as_str() {
                if !entry.id.is_empty() && entry.id != id {
                    return Err(invalid_tool_call());
                }
                id.clone_into(&mut entry.id);
            }
            let func = &tc["function"];
            if let Some(name) = func["name"].as_str() {
                entry.name.push_str(name);
            }
            if let Some(args) = func.get("arguments") {
                entry
                    .arguments
                    .push_str(args.as_str().ok_or_else(invalid_tool_arguments)?);
            }
        }
        Ok(())
    }

    fn finish(
        self,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<ChatResponse, ProviderError> {
        // 有些兼容端点只发 [DONE]，也有端点只给 finish_reason。
        if !self.done && self.stop_reason.is_none() {
            return Err(incomplete_response());
        }
        let stop_reason = self.stop_reason.unwrap_or_else(|| {
            if self.tools.is_empty() {
                "stop"
            } else {
                "tool_calls"
            }
            .to_owned()
        });
        let mut blocks = Vec::new();
        if !self.reasoning.is_empty() {
            blocks.push(ContentBlock::Reasoning {
                text: self.reasoning,
                signature: None,
            });
        }
        if !self.text.is_empty() {
            blocks.push(ContentBlock::Text { text: self.text });
        }
        for tc in self.tools.into_values() {
            blocks.push(ContentBlock::ToolCall {
                id: tc.id,
                name: tc.name,
                arguments: parse_tool_arguments(&tc.arguments)?,
            });
        }
        checked_response(
            ChatResponse {
                provider_id: self.provider_id,
                model: self.model,
                content: blocks,
                usage: self.usage,
                stop_reason,
                degradations: self.degradations,
            },
            tx,
        )
    }
}

// ---------------- Anthropic 原生载荷编解码 ----------------

fn push_anthropic_message(messages: &mut Vec<Value>, role: &str, mut content: Vec<Value>) {
    if content.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        arr.append(&mut content);
        return;
    }
    messages.push(json!({ "role": role, "content": content }));
}

fn build_anthropic_tool_result_block(
    tool_call_id: &str,
    res: &str,
    is_error: bool,
    attachments: &[ToolAttachment],
) -> Value {
    if attachments.is_empty() {
        return json!({
            "type": "tool_result",
            "tool_use_id": tool_call_id,
            "content": res,
            "is_error": is_error,
        });
    }
    let mut blocks = vec![json!({ "type": "text", "text": res })];
    for att in attachments {
        let ToolAttachment::Image {
            mime, url_or_data, ..
        } = att;
        let (media_type, b64_data) = split_base64_image(mime, url_or_data);
        blocks.push(json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": media_type,
                "data": b64_data,
            }
        }));
    }
    json!({
        "type": "tool_result",
        "tool_use_id": tool_call_id,
        "content": blocks,
        "is_error": is_error,
    })
}

fn build_anthropic_payload(cfg: &ProviderConfig, req: &ChatRequest) -> Value {
    let mut system_blocks = Vec::new();
    let mut messages = Vec::new();

    for msg in &req.messages {
        match msg.role {
            ChatRole::System => {
                for b in &msg.content {
                    if let ContentBlock::Text { text } = b {
                        system_blocks.push(json!({ "type": "text", "text": text }));
                    }
                }
            }
            ChatRole::User => {
                let mut content = Vec::new();
                for b in &msg.content {
                    match b {
                        ContentBlock::Text { text } => {
                            content.push(json!({ "type": "text", "text": text }));
                        }
                        ContentBlock::ImageRef { mime, url_or_data } => {
                            let (media_type, b64_data) = split_base64_image(mime, url_or_data);
                            content.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": media_type,
                                    "data": b64_data,
                                }
                            }));
                        }
                        ContentBlock::ToolResult {
                            tool_call_id,
                            content: res,
                            is_error,
                            attachments,
                        } => {
                            content.push(build_anthropic_tool_result_block(
                                tool_call_id,
                                res,
                                *is_error,
                                attachments,
                            ));
                        }
                        _ => {}
                    }
                }
                push_anthropic_message(&mut messages, "user", content);
            }
            ChatRole::Assistant => {
                let mut content = Vec::new();
                for b in &msg.content {
                    match b {
                        ContentBlock::Reasoning {
                            text,
                            signature: Some(sig),
                        } if !sig.is_empty() => {
                            // Anthropic 多轮工具调用要求原样回传带有效签名的 thinking 块，不能改动或重排。
                            content.push(json!({
                                "type": "thinking",
                                "thinking": text,
                                "signature": sig,
                            }));
                        }
                        ContentBlock::RedactedReasoning { data } => {
                            content.push(json!({
                                "type": "redacted_thinking",
                                "data": data,
                            }));
                        }
                        ContentBlock::Text { text } => {
                            content.push(json!({ "type": "text", "text": text }));
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            content.push(json!({
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": arguments,
                            }));
                        }
                        _ => {}
                    }
                }
                push_anthropic_message(&mut messages, "assistant", content);
            }
            ChatRole::Tool => {
                let mut content = Vec::new();
                for b in &msg.content {
                    if let ContentBlock::ToolResult {
                        tool_call_id,
                        content: res,
                        is_error,
                        attachments,
                    } = b
                    {
                        content.push(build_anthropic_tool_result_block(
                            tool_call_id,
                            res,
                            *is_error,
                            attachments,
                        ));
                    }
                }
                push_anthropic_message(&mut messages, "user", content);
            }
        }
    }

    let use_prompt_cache = cfg.capabilities.supports_prompt_cache;
    if use_prompt_cache
        && let Some(last_sys) = system_blocks.last_mut().and_then(Value::as_object_mut)
    {
        last_sys.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
    }
    if use_prompt_cache
        && let Some(last_user) = messages
            .iter_mut()
            .rev()
            .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        && let Some(last_blk) = last_user
            .get_mut("content")
            .and_then(Value::as_array_mut)
            .and_then(|arr| arr.last_mut())
        && let Some(obj) = last_blk.as_object_mut()
    {
        obj.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
    }

    let mut payload = serde_json::Map::new();
    payload.insert("model".to_string(), Value::String(cfg.model.clone()));
    let thinking_budget = match req.reasoning_effort {
        ReasoningEffort::Auto => None,
        ReasoningEffort::Low => Some(2048u32),
        ReasoningEffort::Medium => Some(6144u32),
        ReasoningEffort::High => Some(12288u32),
    };
    let effective_max_tokens = match thinking_budget {
        Some(budget) => req.max_tokens.max(budget + 2048),
        None => req.max_tokens,
    };
    payload.insert(
        "max_tokens".to_string(),
        Value::Number(effective_max_tokens.into()),
    );
    payload.insert("messages".to_string(), Value::Array(messages));
    payload.insert("stream".to_string(), Value::Bool(req.stream));
    if !system_blocks.is_empty() {
        payload.insert("system".to_string(), Value::Array(system_blocks));
    }
    if let Some(budget) = thinking_budget {
        payload.insert(
            "thinking".to_string(),
            json!({ "type": "enabled", "budget_tokens": budget }),
        );
    } else if let Some(temp) = req.temperature {
        payload.insert("temperature".to_string(), json!(temp));
    }
    if !req.tools.is_empty() {
        let mut tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect();
        if use_prompt_cache && let Some(last_tool) = tools.last_mut().and_then(Value::as_object_mut)
        {
            last_tool.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
        }
        payload.insert("tools".to_string(), Value::Array(tools));
    }
    Value::Object(payload)
}

fn parse_anthropic_non_stream(
    provider_id: &str,
    model: &str,
    bytes: &[u8],
    degradations: Vec<DegradationNotice>,
) -> Result<ChatResponse, ProviderError> {
    let val = parse_response_json(bytes)?;
    let stop_reason = check_stop_reason(ProviderKind::AnthropicNative, &val["stop_reason"])?
        .ok_or_else(incomplete_response)?;
    let mut blocks = Vec::new();
    if let Some(arr) = val.get("content").and_then(Value::as_array) {
        for item in arr {
            match item.get("type").and_then(Value::as_str) {
                Some("thinking") => {
                    let t = item
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let signature = item
                        .get("signature")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if !t.is_empty() || signature.is_some() {
                        blocks.push(ContentBlock::Reasoning { text: t, signature });
                    }
                }
                Some("redacted_thinking") => {
                    if let Some(data) = item
                        .get("data")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        blocks.push(ContentBlock::RedactedReasoning {
                            data: data.to_string(),
                        });
                    }
                }
                Some("text") => {
                    if let Some(t) = item.get("text").and_then(Value::as_str) {
                        blocks.push(ContentBlock::Text {
                            text: t.to_string(),
                        });
                    }
                }
                Some("tool_use") => {
                    blocks.push(ContentBlock::ToolCall {
                        id: item["id"].as_str().unwrap_or_default().to_owned(),
                        name: item["name"].as_str().unwrap_or_default().to_owned(),
                        arguments: item["input"].clone(),
                    });
                }
                _ => {}
            }
        }
    }

    let u = val.get("usage");
    let usage = Usage {
        input_tokens: u
            .and_then(|x| x.get("input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        output_tokens: u
            .and_then(|x| x.get("output_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_read_tokens: u
            .and_then(|x| x.get("cache_read_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write_tokens: u
            .and_then(|x| x.get("cache_creation_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        raw: u.cloned(),
    };
    checked_response(
        ChatResponse {
            provider_id: provider_id.to_string(),
            model: model.to_string(),
            content: blocks,
            usage,
            stop_reason: stop_reason.to_owned(),
            degradations,
        },
        None,
    )
}

enum AnthropicBlockInProgress {
    Text(String),
    Thinking {
        text: String,
        signature: Option<String>,
    },
    RedactedThinking(String),
    ToolUse {
        id: String,
        name: String,
        input: Option<Value>,
        input_json: Option<String>,
    },
}

fn invalid_content_block() -> ProviderError {
    response_error("INVALID_RESPONSE", "Anthropic 内容块的编号、类型或数据有误")
}

struct AnthropicStreamAccumulator {
    provider_id: String,
    model: String,
    degradations: Vec<DegradationNotice>,
    blocks: BTreeMap<usize, AnthropicBlockInProgress>,
    usage: Usage,
    stop_reason: Option<String>,
    done: bool,
}

impl AnthropicStreamAccumulator {
    fn new(provider_id: &str, model: &str, degradations: Vec<DegradationNotice>) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            model: model.to_string(),
            degradations,
            blocks: BTreeMap::new(),
            usage: Usage::default(),
            stop_reason: None,
            done: false,
        }
    }

    fn feed_sse(
        &mut self,
        event: Option<&str>,
        data: &str,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<(), ProviderError> {
        if event == Some("error") {
            return Err(model_error());
        }
        if data.trim().is_empty() {
            return Ok(());
        }
        let val = parse_response_json(data.as_bytes())?;
        let ev_type = val["type"]
            .as_str()
            .ok_or_else(|| response_error("INVALID_RESPONSE", "Anthropic 事件缺少类型"))?;
        if self.done || (self.stop_reason.is_some() && ev_type.starts_with("content_block_")) {
            return Err(response_error(
                "INVALID_RESPONSE",
                "模型在结束后继续发送内容",
            ));
        }
        match ev_type {
            "message_start" => {
                if let Some(u) = val.get("message").and_then(|m| m.get("usage")) {
                    self.usage.input_tokens = u
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.input_tokens);
                    self.usage.cache_read_tokens = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.cache_read_tokens);
                    self.usage.cache_write_tokens = u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.cache_write_tokens);
                }
            }
            "content_block_start" => {
                let idx = val["index"].as_u64().ok_or_else(invalid_content_block)? as usize;
                if self.blocks.contains_key(&idx) {
                    return Err(invalid_content_block());
                }
                let cb = val.get("content_block").unwrap_or(&Value::Null);
                match cb.get("type").and_then(Value::as_str) {
                    Some("thinking") => {
                        let initial = cb
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let signature = cb
                            .get("signature")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        self.blocks.insert(
                            idx,
                            AnthropicBlockInProgress::Thinking {
                                text: initial,
                                signature,
                            },
                        );
                    }
                    Some("redacted_thinking") => {
                        let data = cb
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        self.blocks
                            .insert(idx, AnthropicBlockInProgress::RedactedThinking(data));
                    }
                    Some("tool_use") => {
                        self.blocks.insert(
                            idx,
                            AnthropicBlockInProgress::ToolUse {
                                id: cb["id"].as_str().unwrap_or_default().to_owned(),
                                name: cb["name"].as_str().unwrap_or_default().to_owned(),
                                input: cb.get("input").cloned(),
                                input_json: None,
                            },
                        );
                    }
                    Some("text") => {
                        let initial = cb
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        self.blocks
                            .insert(idx, AnthropicBlockInProgress::Text(initial));
                    }
                    None => return Err(invalid_content_block()),
                    _ => {}
                }
            }
            "content_block_delta" => {
                let idx = val["index"].as_u64().ok_or_else(invalid_content_block)? as usize;
                let delta = &val["delta"];
                let kind = delta["type"].as_str().ok_or_else(invalid_content_block)?;
                if let Some(AnthropicBlockInProgress::ToolUse { input_json, .. }) =
                    self.blocks.get_mut(&idx)
                {
                    if kind != "input_json_delta" {
                        return Err(invalid_tool_arguments());
                    }
                    let part = delta["partial_json"]
                        .as_str()
                        .ok_or_else(invalid_tool_arguments)?;
                    input_json.get_or_insert_with(String::new).push_str(part);
                    return Ok(());
                }
                match kind {
                    "text_delta" => {
                        let t = delta["text"].as_str().ok_or_else(invalid_content_block)?;
                        let entry = self
                            .blocks
                            .entry(idx)
                            .or_insert_with(|| AnthropicBlockInProgress::Text(String::new()));
                        let AnthropicBlockInProgress::Text(buf) = entry else {
                            return Err(invalid_content_block());
                        };
                        buf.push_str(t);
                        if let Some(sender) = tx {
                            let _ = sender.send(StreamDelta::Text(t.to_string()));
                        }
                    }
                    "thinking_delta" => {
                        let t = delta["thinking"]
                            .as_str()
                            .ok_or_else(invalid_content_block)?;
                        let entry = self.blocks.entry(idx).or_insert_with(|| {
                            AnthropicBlockInProgress::Thinking {
                                text: String::new(),
                                signature: None,
                            }
                        });
                        let AnthropicBlockInProgress::Thinking { text: buf, .. } = entry else {
                            return Err(invalid_content_block());
                        };
                        buf.push_str(t);
                        if let Some(sender) = tx {
                            let _ = sender.send(StreamDelta::Reasoning(t.to_string()));
                        }
                    }
                    "signature_delta" => {
                        let sig_part = delta["signature"]
                            .as_str()
                            .ok_or_else(invalid_content_block)?;
                        let entry = self.blocks.entry(idx).or_insert_with(|| {
                            AnthropicBlockInProgress::Thinking {
                                text: String::new(),
                                signature: None,
                            }
                        });
                        let AnthropicBlockInProgress::Thinking { signature, .. } = entry else {
                            return Err(invalid_content_block());
                        };
                        signature.get_or_insert_with(String::new).push_str(sig_part);
                    }
                    "input_json_delta" => return Err(invalid_tool_call()),
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(sr) =
                    check_stop_reason(ProviderKind::AnthropicNative, &val["delta"]["stop_reason"])?
                {
                    if self.stop_reason.is_some() {
                        return Err(response_error("INVALID_RESPONSE", "模型重复发送结束原因"));
                    }
                    self.stop_reason = Some(sr.to_owned());
                }
                if let Some(u) = val.get("usage") {
                    self.usage.output_tokens = u
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.output_tokens);
                    self.usage.cache_read_tokens = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.cache_read_tokens);
                    self.usage.cache_write_tokens = u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.cache_write_tokens);
                    self.usage.raw = Some(u.clone());
                    if let Some(sender) = tx {
                        let _ = sender.send(StreamDelta::Usage(self.usage.clone()));
                    }
                }
            }
            "message_stop" => self.done = true,
            _ => {}
        }
        Ok(())
    }

    fn finish(
        self,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<ChatResponse, ProviderError> {
        if !self.done {
            return Err(incomplete_response());
        }
        let stop_reason = self.stop_reason.ok_or_else(incomplete_response)?;
        let mut content = Vec::new();
        for blk in self.blocks.into_values() {
            match blk {
                AnthropicBlockInProgress::Thinking { text: t, signature } => {
                    let sig = signature.filter(|s| !s.is_empty());
                    if !t.is_empty() || sig.is_some() {
                        content.push(ContentBlock::Reasoning {
                            text: t,
                            signature: sig,
                        });
                    }
                }
                AnthropicBlockInProgress::RedactedThinking(data) => {
                    if !data.is_empty() {
                        content.push(ContentBlock::RedactedReasoning { data });
                    }
                }
                AnthropicBlockInProgress::Text(t) => {
                    if !t.is_empty() {
                        content.push(ContentBlock::Text { text: t });
                    }
                }
                AnthropicBlockInProgress::ToolUse {
                    id,
                    name,
                    input,
                    input_json,
                } => {
                    let arguments = match (input, input_json) {
                        (Some(input), None) => input,
                        (None, Some(raw)) => parse_tool_arguments(&raw)?,
                        (Some(Value::Object(obj)), Some(raw)) if obj.is_empty() => {
                            parse_tool_arguments(&raw)?
                        }
                        _ => return Err(invalid_tool_arguments()),
                    };
                    content.push(ContentBlock::ToolCall {
                        id,
                        name,
                        arguments,
                    });
                }
            }
        }
        checked_response(
            ChatResponse {
                provider_id: self.provider_id,
                model: self.model,
                content,
                usage: self.usage,
                stop_reason,
                degradations: self.degradations,
            },
            tx,
        )
    }
}

// ---------------- 原生 HTTP/HTTPS 持久连接池 + SSE 传输 ----------------

fn shared_http_client() -> Result<&'static reqwest::Client, ProviderError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    let res = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(300))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .tcp_keepalive(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())
    });
    res.as_ref().map_err(|e| ProviderError::Fatal {
        code: "HTTP_CLIENT_INIT_FAILED".to_string(),
        message: format!("初始化 HTTP 连接池失败: {e}"),
    })
}

fn build_post_request(
    client: &reqwest::Client,
    url_str: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> Result<reqwest::RequestBuilder, ProviderError> {
    Url::parse(url_str).map_err(|e| ProviderError::Fatal {
        code: "INVALID_URL".to_string(),
        message: e.to_string(),
    })?;
    let mut rb = client
        .post(url_str)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(body);
    for (k, v) in headers {
        let safe_k = k.replace(['\r', '\n'], "");
        let safe_v = v.replace(['\r', '\n'], "");
        rb = rb.header(safe_k, safe_v);
    }
    Ok(rb)
}

fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|secs| secs.saturating_mul(1000))
}

fn map_reqwest_err(err: reqwest::Error) -> ProviderError {
    ProviderError::Retryable {
        status: err.status().map(|s| s.as_u16()),
        retry_after_ms: None,
        message: err.to_string(),
    }
}

fn map_http_error(status: u16, retry_after_ms: Option<u64>, body: &str) -> ProviderError {
    let lower = body.to_ascii_lowercase();
    if status == 413
        || lower.contains("context_length_exceeded")
        || lower.contains("maximum context length")
        || lower.contains("too many tokens")
    {
        return ProviderError::ContextTooLong {
            message: format!("HTTP {status}: {body}"),
        };
    }
    if status == 429 || status == 408 || (500..600).contains(&status) {
        return ProviderError::Retryable {
            status: Some(status),
            retry_after_ms,
            message: format!("HTTP {status}: {body}"),
        };
    }
    ProviderError::Fatal {
        code: format!("HTTP_{status}"),
        message: format!("HTTP {status}: {body}"),
    }
}

struct SseParser<F> {
    line_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
    on_event: F,
}

impl<F: FnMut(Option<&str>, &str) -> Result<(), ProviderError>> SseParser<F> {
    fn new(on_event: F) -> Self {
        Self {
            line_buf: Vec::new(),
            event_name: None,
            data_lines: Vec::new(),
            on_event,
        }
    }

    fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), ProviderError> {
        // 网络分片可能切在汉字中间，按行收齐后再解码，避免改坏工具参数。
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            if let Some(tail) = part.strip_suffix(b"\n") {
                self.line_buf.extend_from_slice(tail);
                self.process_line()?;
            } else {
                self.line_buf.extend_from_slice(part);
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), ProviderError> {
        if !self.line_buf.is_empty() {
            self.process_line()?;
        }
        self.dispatch_pending()
    }

    fn process_line(&mut self) -> Result<(), ProviderError> {
        let line = std::str::from_utf8(&self.line_buf)
            .map_err(|_| response_error("INVALID_UTF8", "模型响应包含无效的 UTF-8 字符"))?
            .trim_end_matches('\r');
        if line.is_empty() {
            self.dispatch_pending()?;
        } else if let Some(ev) = line.strip_prefix("event:") {
            self.event_name = Some(ev.trim().to_string());
        } else if let Some(data) = line.strip_prefix("data:") {
            let val = data.strip_prefix(' ').unwrap_or(data);
            self.data_lines.push(val.to_string());
        } else if line.trim_start().starts_with('{') {
            // 有的端点在流中直接返回一行 JSON 错误，不能让后续 [DONE] 把它盖掉。
            parse_response_json(line.as_bytes())?;
            return Err(response_error("INVALID_RESPONSE", "模型事件缺少 data 字段"));
        }
        self.line_buf.clear();
        Ok(())
    }

    fn dispatch_pending(&mut self) -> Result<(), ProviderError> {
        let ev = self.event_name.take();
        if self.data_lines.is_empty() && ev.as_deref() != Some("error") {
            return Ok(());
        }
        let joined = self.data_lines.join("\n");
        self.data_lines.clear();
        (self.on_event)(ev.as_deref(), &joined)
    }
}

pub(crate) async fn post_json_bytes(
    url_str: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> Result<Vec<u8>, ProviderError> {
    let client = shared_http_client()?;
    let resp = build_post_request(client, url_str, headers, body)?
        .send()
        .await
        .map_err(map_reqwest_err)?;
    let status = resp.status().as_u16();
    let retry_after_ms = parse_retry_after_ms(resp.headers());
    let bytes = resp.bytes().await.map_err(map_reqwest_err)?;
    if !(200..300).contains(&status) {
        return Err(map_http_error(
            status,
            retry_after_ms,
            &String::from_utf8_lossy(&bytes),
        ));
    }
    Ok(bytes.to_vec())
}

pub(crate) async fn post_json_stream<F>(
    url_str: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    on_event: F,
) -> Result<(), ProviderError>
where
    F: FnMut(Option<&str>, &str) -> Result<(), ProviderError>,
{
    let client = shared_http_client()?;
    let resp = build_post_request(client, url_str, headers, body)?
        .send()
        .await
        .map_err(map_reqwest_err)?;
    let status = resp.status().as_u16();
    let retry_after_ms = parse_retry_after_ms(resp.headers());
    if !(200..300).contains(&status) {
        let err_bytes = resp.bytes().await.unwrap_or_default();
        return Err(map_http_error(
            status,
            retry_after_ms,
            &String::from_utf8_lossy(&err_bytes),
        ));
    }

    let mut sse = SseParser::new(on_event);
    let mut stream = resp.bytes_stream();
    while let Some(item) = stream.next().await {
        let chunk = item.map_err(map_reqwest_err)?;
        sse.feed_bytes(&chunk)?;
    }
    sse.finish()
}

/// 按服务商协议族拼装拉取可用模型列表的端点 URL。
pub fn build_models_endpoint_url(kind: ProviderKind, base_url: &str) -> String {
    let mut trimmed = base_url.trim().trim_end_matches('/').to_string();
    match kind {
        ProviderKind::OpenAiCompat | ProviderKind::OpenAiResponses => {
            if let Some(prefix) = trimmed
                .strip_suffix("/chat/completions")
                .or_else(|| trimmed.strip_suffix("/responses"))
            {
                trimmed = prefix.trim_end_matches('/').to_string();
            }
            if trimmed.ends_with("/models") {
                trimmed
            } else {
                format!("{trimmed}/models")
            }
        }
        ProviderKind::AnthropicNative => {
            if let Some(prefix) = trimmed.strip_suffix("/messages") {
                trimmed = prefix.trim_end_matches('/').to_string();
            }
            if trimmed.ends_with("/models") {
                trimmed
            } else if trimmed.ends_with("/v1") {
                format!("{trimmed}/models")
            } else {
                format!("{trimmed}/v1/models")
            }
        }
        ProviderKind::GeminiNative => {
            if trimmed.ends_with("/models") {
                trimmed
            } else if trimmed.ends_with("/v1beta") || trimmed.ends_with("/v1") {
                format!("{trimmed}/models")
            } else {
                format!("{trimmed}/v1beta/models")
            }
        }
    }
}

fn parse_model_ids_from_json(raw: &str) -> Vec<String> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let collect = |arr: &[Value], out: &mut Vec<String>| {
        for item in arr {
            if let Some(methods) = item
                .get("supportedGenerationMethods")
                .and_then(Value::as_array)
                && !methods
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|m| m == "generateContent")
            {
                continue;
            }
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| item.get("name").and_then(Value::as_str))
                .map(str::trim)
                .unwrap_or("");
            if !id.is_empty() && is_chat_capable_model(id) {
                let cleaned = id.strip_prefix("models/").unwrap_or(id).to_string();
                if !cleaned.is_empty() && !out.contains(&cleaned) {
                    out.push(cleaned);
                }
            }
        }
    };
    if let Some(arr) = val.get("data").and_then(Value::as_array) {
        collect(arr, &mut out);
    } else if let Some(arr) = val.get("models").and_then(Value::as_array) {
        collect(arr, &mut out);
    } else if let Some(arr) = val.as_array() {
        collect(arr, &mut out);
    }
    out
}

fn build_discovered_model(
    preset: &ProviderPreset,
    provider_id: &str,
    provider_name: &str,
    model_id: String,
    source: &str,
) -> DiscoveredModel {
    let supports_vision = preset.default_caps.supports_vision || model_supports_vision(&model_id);
    let supports_reasoning = model_supports_reasoning(&model_id);
    DiscoveredModel {
        provider: provider_id.to_string(),
        provider_name: provider_name.to_string(),
        provider_kind: preset.id.to_string(),
        supports_reasoning_effort: model_supports_reasoning_effort(preset.id, &model_id),
        display_name: model_id.clone(),
        id: model_id,
        supports_vision,
        supports_reasoning,
        context_window: preset.default_caps.context_window,
        source: source.to_string(),
    }
}

fn custom_fallback_preset() -> ProviderPreset {
    ProviderPreset {
        id: "custom",
        display_name: "自定义 OpenAI 兼容接口",
        kind: ProviderKind::OpenAiCompat,
        default_base_url: "https://api.openai.com/v1",
        default_model: "gpt-4.1",
        suggested_models: &["gpt-4.1"],
        api_key_env: "OPENAI_API_KEY",
        is_local: false,
        default_caps: ProviderCapabilities::default(),
    }
}

fn preset_fallback_models_for_identity(
    preset: &ProviderPreset,
    provider_id: &str,
    provider_name: &str,
    base_url: &str,
    error: Option<String>,
) -> ProviderModelsResult {
    let models = preset
        .suggested_models
        .iter()
        .map(|m| {
            build_discovered_model(
                preset,
                provider_id,
                provider_name,
                (*m).to_string(),
                "preset",
            )
        })
        .collect();
    ProviderModelsResult {
        provider: provider_id.to_string(),
        provider_name: provider_name.to_string(),
        base_url: base_url.to_string(),
        models,
        fetched_live: false,
        error,
    }
}

fn preset_fallback_models(
    provider_id: &str,
    base_url: &str,
    error: Option<String>,
) -> ProviderModelsResult {
    let preset = find_preset(provider_id).unwrap_or_else(custom_fallback_preset);
    let name = preset.display_name.to_string();
    preset_fallback_models_for_identity(&preset, provider_id, &name, base_url, error)
}

async fn fetch_models_with_identity(
    preset: &ProviderPreset,
    provider_id: &str,
    provider_name: &str,
    base_url: &str,
    api_key: &str,
    egress_mode: DataEgressMode,
) -> ProviderModelsResult {
    let eff_base = if base_url.trim().is_empty() {
        preset.default_base_url.to_string()
    } else {
        base_url.trim().trim_end_matches('/').to_string()
    };
    if let Err(err) = check_egress_allowed(&eff_base, egress_mode) {
        return preset_fallback_models_for_identity(
            preset,
            provider_id,
            provider_name,
            &eff_base,
            Some(err.to_string()),
        );
    }
    let endpoint = build_models_endpoint_url(preset.kind, &eff_base);
    let client = match shared_http_client() {
        Ok(c) => c,
        Err(err) => {
            return preset_fallback_models_for_identity(
                preset,
                provider_id,
                provider_name,
                &eff_base,
                Some(err.to_string()),
            );
        }
    };
    let timeout_secs = if preset.is_local { 2 } else { 8 };
    let mut rb = client
        .get(&endpoint)
        .timeout(Duration::from_secs(timeout_secs))
        .header("Accept", "application/json");
    match preset.kind {
        ProviderKind::OpenAiCompat | ProviderKind::OpenAiResponses => {
            if !api_key.trim().is_empty() {
                rb = rb.header("Authorization", format!("Bearer {}", api_key.trim()));
            }
        }
        ProviderKind::AnthropicNative => {
            if !api_key.trim().is_empty() {
                rb = rb.header("x-api-key", api_key.trim());
            }
            rb = rb.header("anthropic-version", "2023-06-01");
        }
        ProviderKind::GeminiNative => {
            if !api_key.trim().is_empty() {
                rb = rb.header("x-goog-api-key", api_key.trim());
            }
        }
    }
    let resp = match rb.send().await {
        Ok(r) => r,
        Err(err) => {
            return preset_fallback_models_for_identity(
                preset,
                provider_id,
                provider_name,
                &eff_base,
                Some(format!("拉取模型列表失败: {err}")),
            );
        }
    };
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return preset_fallback_models_for_identity(
            preset,
            provider_id,
            provider_name,
            &eff_base,
            Some(format!("拉取模型列表返回 HTTP {status}")),
        );
    }
    let body = match resp.text().await {
        Ok(t) => t,
        Err(err) => {
            return preset_fallback_models_for_identity(
                preset,
                provider_id,
                provider_name,
                &eff_base,
                Some(format!("读取模型列表响应失败: {err}")),
            );
        }
    };
    let mut ids = parse_model_ids_from_json(&body);
    if ids.is_empty() {
        return preset_fallback_models_for_identity(
            preset,
            provider_id,
            provider_name,
            &eff_base,
            Some("接口返回为空，已回退到推荐模型列表".to_string()),
        );
    }
    ids.sort_by(|a, b| {
        let pos_a = preset.suggested_models.iter().position(|s| s == a);
        let pos_b = preset.suggested_models.iter().position(|s| s == b);
        match (pos_a, pos_b) {
            (Some(ia), Some(ib)) => ia.cmp(&ib),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.cmp(b),
        }
    });
    let models = ids
        .into_iter()
        .map(|id| build_discovered_model(preset, provider_id, provider_name, id, "live"))
        .collect();
    ProviderModelsResult {
        provider: provider_id.to_string(),
        provider_name: provider_name.to_string(),
        base_url: eff_base,
        models,
        fetched_live: true,
        error: None,
    }
}

/// 实时拉取单个已配置供应商的可用模型列表；遵守 D60 出境检查，失败时平滑回退到预设列表。
pub async fn fetch_provider_models(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    egress_mode: DataEgressMode,
) -> ProviderModelsResult {
    let pid = provider_id.trim().to_ascii_lowercase();
    let preset = find_preset(&pid).unwrap_or_else(custom_fallback_preset);
    let name = preset.display_name.to_string();
    fetch_models_with_identity(&preset, &pid, &name, base_url, api_key, egress_mode).await
}

fn connection_in_catalog(
    conn: &harnix_workspace::config::ProviderConnectionConfig,
    preset: &ProviderPreset,
    creds: &crate::connections::CredentialSnapshot,
) -> bool {
    let (has_cred, _) = crate::connections::connection_credential_status(conn, creds);
    has_cred
        || conn
            .base_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || preset.is_local
}

fn preset_for_connection(
    conn: &harnix_workspace::config::ProviderConnectionConfig,
) -> ProviderPreset {
    find_preset(&conn.kind).unwrap_or_else(custom_fallback_preset)
}

/// 按所有连接生成模型目录的回退版本，供无实时目录和自动选型使用。
pub fn fallback_models_for_connections(
    connections: &[harnix_workspace::config::ProviderConnectionConfig],
    creds: &crate::connections::CredentialSnapshot,
) -> Vec<ProviderModelsResult> {
    connections
        .iter()
        .filter_map(|conn| {
            let preset = preset_for_connection(conn);
            if !connection_in_catalog(conn, &preset, creds) {
                return None;
            }
            let url = crate::connections::effective_base_url(conn);
            Some(preset_fallback_models_for_identity(
                &preset,
                &conn.id,
                &conn.display_name,
                &url,
                None,
            ))
        })
        .collect()
}

/// 按连接并发拉取全部可用连接的模型目录；每条连接只使用自己解析出的密钥。
pub async fn fetch_models_for_connections(
    connections: &[harnix_workspace::config::ProviderConnectionConfig],
    creds: &crate::connections::CredentialSnapshot,
    egress_mode: DataEgressMode,
) -> Vec<ProviderModelsResult> {
    let futs = connections.iter().filter_map(|conn| {
        let preset = preset_for_connection(conn);
        if !connection_in_catalog(conn, &preset, creds) {
            return None;
        }
        let cred = crate::connections::resolve_connection_credential(conn, creds);
        let url = crate::connections::effective_base_url(conn);
        Some(async move {
            fetch_models_with_identity(
                &preset,
                &conn.id,
                &conn.display_name,
                &url,
                &cred.api_key,
                egress_mode,
            )
            .await
        })
    });
    futures::future::join_all(futs).await
}

/// 收集全部已配置供应商（有密钥的云端/自定义供应商，或显式配置地址/作为默认的本机供应商）的目标列表。
fn collect_configured_provider_targets(
    credentials_path: Option<&Path>,
    provider_base_urls: &BTreeMap<String, String>,
    default_provider: &str,
    default_base_url: Option<&str>,
) -> Vec<(String, String, String)> {
    let default_pid = default_provider.trim().to_ascii_lowercase();
    let mut targets: Vec<(String, String, String)> = Vec::new();
    for preset in preset_providers() {
        let pid = preset.id.to_string();
        let cred = resolve_api_key(&pid, "", credentials_path);
        let has_cred = !cred.api_key.is_empty();
        let configured_url = provider_base_urls
            .get(&pid)
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                (pid == default_pid)
                    .then_some(default_base_url)
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
                    .map(ToOwned::to_owned)
            });
        let include = if preset.is_local {
            configured_url.is_some() || pid == default_pid
        } else {
            has_cred || (pid == "custom" && configured_url.is_some())
        };
        if include {
            let eff_url = configured_url.unwrap_or_else(|| preset.default_base_url.to_string());
            targets.push((pid, eff_url, cred.api_key));
        }
    }
    targets
}

/// 纯本地返回所有已配置供应商的推荐模型列表，不发起任何网络请求。
pub fn configured_provider_preset_models(
    credentials_path: Option<&Path>,
    provider_base_urls: &BTreeMap<String, String>,
    default_provider: &str,
    default_base_url: Option<&str>,
) -> Vec<ProviderModelsResult> {
    collect_configured_provider_targets(
        credentials_path,
        provider_base_urls,
        default_provider,
        default_base_url,
    )
    .into_iter()
    .map(|(pid, url, _)| preset_fallback_models(&pid, &url, None))
    .collect()
}

/// 并发拉取所有已配置供应商的可用模型列表（有密钥的云端供应商 + 显式配置地址或作为默认的本机供应商）。
pub async fn fetch_all_configured_provider_models(
    credentials_path: Option<&Path>,
    provider_base_urls: &BTreeMap<String, String>,
    default_provider: &str,
    default_base_url: Option<&str>,
    egress_mode: DataEgressMode,
) -> Vec<ProviderModelsResult> {
    let targets = collect_configured_provider_targets(
        credentials_path,
        provider_base_urls,
        default_provider,
        default_base_url,
    );
    let futs = targets.into_iter().map(|(pid, url, key)| async move {
        fetch_provider_models(&pid, &url, &key, egress_mode).await
    });
    futures::future::join_all(futs).await
}

#[cfg(test)]
#[derive(Default)]
struct HttpHead {
    status: u16,
    retry_after_ms: Option<u64>,
    content_length: Option<usize>,
    chunked: bool,
    is_connect_established: bool,
}

#[cfg(test)]
async fn read_http_head<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> io::Result<HttpHead> {
    use tokio::io::AsyncBufReadExt;
    let mut head = HttpHead::default();
    let mut status_line = String::new();
    let n = reader.read_line(&mut status_line).await?;
    if n == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "空 HTTP 响应"));
    }
    head.status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    head.is_connect_established = head.status == 200
        && status_line
            .to_ascii_lowercase()
            .contains("connection established");

    loop {
        let mut line = String::new();
        let hn = reader.read_line(&mut line).await?;
        if hn == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "content-length" => head.content_length = val.parse::<usize>().ok(),
                "transfer-encoding" => {
                    if val.to_ascii_lowercase().contains("chunked") {
                        head.chunked = true;
                    }
                }
                "retry-after" => {
                    if let Ok(secs) = val.parse::<u64>() {
                        head.retry_after_ms = Some(secs.saturating_mul(1000));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(head)
}

#[cfg(test)]
async fn read_chunked_body<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> io::Result<Vec<u8>> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line).await?;
        if n == 0 {
            break;
        }
        let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "chunked 长度非法"))?;
        if chunk_len == 0 {
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer).await;
            break;
        }
        let mut buf = vec![0u8; chunk_len];
        reader.read_exact(&mut buf).await?;
        out.extend_from_slice(&buf);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).await?;
    }
    Ok(out)
}

#[cfg(test)]
async fn read_body_bytes<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    head: &HttpHead,
) -> io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    if head.chunked {
        read_chunked_body(reader).await
    } else if let Some(len) = head.content_length {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).await?;
        Ok(buf)
    } else {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).await?;
        Ok(buf)
    }
}

#[cfg(test)]
async fn consume_http_sse_stream<R, F>(reader: &mut R, on_event: F) -> Result<(), ProviderError>
where
    R: tokio::io::AsyncBufRead + Unpin,
    F: FnMut(Option<&str>, &str) -> Result<(), ProviderError>,
{
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};
    let head = read_http_head(reader)
        .await
        .map_err(|e| ProviderError::Retryable {
            status: None,
            retry_after_ms: None,
            message: e.to_string(),
        })?;
    if !(200..300).contains(&head.status) {
        let err_bytes = read_body_bytes(reader, &head).await.unwrap_or_default();
        return Err(map_http_error(
            head.status,
            head.retry_after_ms,
            &String::from_utf8_lossy(&err_bytes),
        ));
    }
    let mut sse = SseParser::new(on_event);
    if head.chunked {
        loop {
            let mut size_line = String::new();
            let n = reader.read_line(&mut size_line).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
                break;
            };
            if chunk_len == 0 {
                break;
            }
            let mut chunk = vec![0u8; chunk_len];
            if reader.read_exact(&mut chunk).await.is_err() {
                break;
            }
            sse.feed_bytes(&chunk)?;
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf).await;
        }
    } else {
        let mut buf = [0u8; 4096];
        let mut remaining = head.content_length.unwrap_or(usize::MAX);
        while remaining > 0 {
            let to_read = buf.len().min(remaining);
            let n =
                reader
                    .read(&mut buf[..to_read])
                    .await
                    .map_err(|e| ProviderError::Retryable {
                        status: None,
                        retry_after_ms: None,
                        message: e.to_string(),
                    })?;
            if n == 0 {
                break;
            }
            remaining = remaining.saturating_sub(n);
            sse.feed_bytes(&buf[..n])?;
        }
    }
    sse.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn shared_conformance_openai_and_anthropic_over_duplex_stream() {
        // 1. 验证 HTTP 429 Retry-After 解析为 Retryable 错误
        let raw_429 = b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 2\r\nContent-Length: 12\r\n\r\nrate limited";
        let mut cursor_429 = BufReader::new(&raw_429[..]);
        let err_429 = consume_http_sse_stream(&mut cursor_429, |_, _| Ok(()))
            .await
            .expect_err("429 must map to Retryable");
        assert!(matches!(
            err_429,
            ProviderError::Retryable {
                status: Some(429),
                retry_after_ms: Some(2000),
                ..
            }
        ));

        let req = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::System, "sys"),
                ChatMessage::text(ChatRole::User, "hello"),
            ],
            tools: vec![ToolSpec {
                name: "fs_read".to_string(),
                description: "read file".to_string(),
                input_schema: json!({"type":"object"}),
            }],
            max_tokens: 512,
            temperature: Some(0.0),
            stream: true,
            reasoning_effort: ReasoningEffort::Auto,
        };

        // 2. 验证 OpenAI 兼容请求构造 + 流式思考/文本/工具调用聚合
        let oa_cfg = ProviderConfig::from_preset_or_default(
            "ollama",
            Some("mock-oa"),
            None,
            "sk-secret-value".to_string(),
            DataEgressMode::LocalOnly,
        );
        assert!(!format!("{oa_cfg:?}").contains("sk-secret-value"));
        let oa_body = build_openai_payload(&oa_cfg, &req);
        assert_eq!(oa_body["messages"][0]["role"], "system");
        assert_eq!(oa_body["tools"][0]["type"], "function");

        let openai_sse = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think-1 \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"fs_read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Cargo.toml\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        );
        let (mut client_oa, mut server_oa) = tokio::io::duplex(64 * 1024);
        server_oa.write_all(openai_sse.as_bytes()).await.unwrap();
        drop(server_oa);
        let mut oa_reader = BufReader::new(&mut client_oa);
        let mut oa_acc = OpenAiStreamAccumulator::new(&oa_cfg.id, &oa_cfg.model, Vec::new());
        let (tx1, mut rx1) = mpsc::unbounded_channel();
        consume_http_sse_stream(&mut oa_reader, |ev, data| {
            oa_acc.feed_sse(ev, data, Some(&tx1))
        })
        .await
        .unwrap();
        let oa_resp = oa_acc.finish(Some(&tx1)).unwrap();
        assert_eq!(oa_resp.reasoning_concat(), "think-1 ");
        assert_eq!(oa_resp.text_concat(), "hi ");
        assert_eq!(oa_resp.tool_calls().len(), 1);
        assert_eq!(oa_resp.tool_calls()[0].1, "fs_read");
        assert!(rx1.try_recv().is_ok());

        // 3. 验证 Anthropic 原生请求构造（top-level system + cache_control）+ SSE 事件聚合
        let an_cfg = ProviderConfig::from_preset_or_default(
            "anthropic",
            Some("claude-sonnet"),
            None,
            "sk-ant-secret".to_string(),
            DataEgressMode::ClientProxy,
        );
        let an_body = build_anthropic_payload(&an_cfg, &req);
        assert_eq!(an_body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(an_body["tools"][0]["name"], "fs_read");

        let anthropic_sse = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"think-1 \"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi \"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"fs_read\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"Cargo.toml\\\"}\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":7}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let (mut client_an, mut server_an) = tokio::io::duplex(64 * 1024);
        server_an.write_all(anthropic_sse.as_bytes()).await.unwrap();
        drop(server_an);
        let mut an_reader = BufReader::new(&mut client_an);
        let mut an_acc = AnthropicStreamAccumulator::new(&an_cfg.id, &an_cfg.model, Vec::new());
        consume_http_sse_stream(&mut an_reader, |ev, data| an_acc.feed_sse(ev, data, None))
            .await
            .unwrap();
        let an_resp = an_acc.finish(None).unwrap();
        assert_eq!(an_resp.reasoning_concat(), "think-1 ");
        assert_eq!(an_resp.text_concat(), "hi ");
        assert_eq!(an_resp.tool_calls().len(), 1);
        assert_eq!(an_resp.tool_calls()[0].1, "fs_read");
        assert_eq!(an_resp.usage.input_tokens, 12);
        assert_eq!(an_resp.usage.output_tokens, 7);
    }

    #[test]
    fn egress_gate_and_capability_degradation() {
        let err = check_egress_allowed("https://api.openai.com/v1", DataEgressMode::LocalOnly)
            .expect_err("must block remote egress in LocalOnly");
        assert!(matches!(err, ProviderError::Fatal { .. }));
        check_egress_allowed("http://127.0.0.1:11434/v1", DataEgressMode::LocalOnly).unwrap();
        check_egress_allowed("https://api.openai.com/v1", DataEgressMode::CloudDirect).unwrap();

        let mut cfg = ProviderConfig::from_preset_or_default(
            "ollama",
            None,
            None,
            String::new(),
            DataEgressMode::LocalOnly,
        );
        cfg.capabilities.supports_tools = false;
        cfg.capabilities.supports_streaming = false;
        let req = ChatRequest {
            messages: vec![ChatMessage::text(ChatRole::User, "test")],
            tools: vec![ToolSpec {
                name: "proc_exec".to_string(),
                description: "run cmd".to_string(),
                input_schema: json!({}),
            }],
            max_tokens: 100,
            temperature: None,
            stream: true,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let (adj, degs) = negotiate_capabilities(&cfg, &req);
        assert!(!adj.stream);
        assert!(adj.tools.is_empty());
        assert_eq!(degs.len(), 2);
    }

    #[tokio::test]
    async fn curl_proxy_connection_established_and_credential_storage() {
        // 1. 验证 HTTP 代理 `200 Connection established` 双响应头正确穿透到真实响应头
        let proxied_stream = concat!(
            "HTTP/1.1 200 Connection established\r\nProxy-Agent: test\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"proxied\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut cursor = BufReader::new(proxied_stream.as_bytes());
        let mut head = read_http_head(&mut cursor).await.unwrap();
        assert!(head.is_connect_established);
        while head.status == 100 || head.is_connect_established {
            head = read_http_head(&mut cursor).await.unwrap();
        }
        assert_eq!(head.status, 200);
        assert!(!head.is_connect_established);

        // 2. 验证 0600 凭据存储与读取优先级（explicit > env > credentials）
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let cred_path = std::env::temp_dir().join(format!("harnix-cred-{uniq}.json"));
        save_provider_credential(&cred_path, "deepseek", "sk-stored-ds-123").unwrap();
        let resolved = resolve_api_key("deepseek", "", Some(&cred_path));
        if resolved.source == "credentials" {
            assert_eq!(resolved.api_key, "sk-stored-ds-123");
        }
        let exp = resolve_api_key("deepseek", "sk-explicit-456", Some(&cred_path));
        assert_eq!(exp.source, "explicit");
        assert_eq!(exp.api_key, "sk-explicit-456");
        let _ = fs::remove_file(&cred_path);
    }

    #[test]
    fn anthropic_payload_merges_consecutive_same_role_messages() {
        let cfg = ProviderConfig::from_preset_or_default(
            "anthropic",
            None,
            None,
            "sk-ant-test".to_string(),
            DataEgressMode::CloudDirect,
        );
        let req = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::System, "sys"),
                ChatMessage::text(ChatRole::User, "summary"),
                ChatMessage::text(ChatRole::User, "next question"),
                ChatMessage::text(ChatRole::Assistant, "ok"),
            ],
            tools: Vec::new(),
            max_tokens: 256,
            temperature: None,
            stream: false,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let body = build_anthropic_payload(&cfg, &req);
        let msgs = body["messages"].as_array().expect("messages array");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"].as_array().unwrap().len(), 2);
        assert_eq!(msgs[1]["role"], "assistant");
    }

    #[test]
    fn openai_payload_forwards_reasoning_only_in_active_turn() {
        let reasoner_cfg = ProviderConfig::from_preset_or_default(
            "deepseek",
            Some("deepseek-reasoner"),
            None,
            "sk-test".to_string(),
            DataEgressMode::CloudDirect,
        );
        let req = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::User, "old turn"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![
                        ContentBlock::Reasoning {
                            text: "old thought".to_string(),
                            signature: None,
                        },
                        ContentBlock::Text {
                            text: "old reply".to_string(),
                        },
                    ],
                },
                ChatMessage::text(ChatRole::User, "current turn"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![
                        ContentBlock::Reasoning {
                            text: "active thought".to_string(),
                            signature: None,
                        },
                        ContentBlock::ToolCall {
                            id: "call_1".to_string(),
                            name: "fs_read".to_string(),
                            arguments: json!({"path": "src/lib.rs"}),
                        },
                    ],
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: vec![ContentBlock::ToolResult {
                        tool_call_id: "call_1".to_string(),
                        content: "fn main() {}".to_string(),
                        is_error: false,
                        attachments: Vec::new(),
                    }],
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![ContentBlock::ToolCall {
                        id: "call_2".to_string(),
                        name: "fs_list".to_string(),
                        arguments: json!({}),
                    }],
                },
            ],
            tools: Vec::new(),
            max_tokens: 256,
            temperature: None,
            stream: false,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let body = build_openai_payload(&reasoner_cfg, &req);
        let msgs = body["messages"].as_array().expect("messages array");
        assert!(msgs[1].get("reasoning_content").is_none());
        assert_eq!(msgs[3]["reasoning_content"], "active thought");
        assert_eq!(msgs[5]["reasoning_content"], "");

        let chat_cfg = ProviderConfig::from_preset_or_default(
            "deepseek",
            Some("deepseek-chat"),
            None,
            "sk-test".to_string(),
            DataEgressMode::CloudDirect,
        );
        let chat_req = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::User, "hi"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![ContentBlock::ToolCall {
                        id: "call_1".to_string(),
                        name: "fs_list".to_string(),
                        arguments: json!({}),
                    }],
                },
            ],
            tools: Vec::new(),
            max_tokens: 128,
            temperature: None,
            stream: false,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let chat_body = build_openai_payload(&chat_cfg, &chat_req);
        assert!(chat_body["messages"][1].get("reasoning_content").is_none());
    }

    #[test]
    fn prompt_cache_breakpoints_and_usage_fields_are_wired() {
        let an_cfg = ProviderConfig::from_preset_or_default(
            "anthropic",
            Some("claude-sonnet-4-20250514"),
            None,
            "sk-ant".to_string(),
            DataEgressMode::CloudDirect,
        );
        let req = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::System, "sys1"),
                ChatMessage::text(ChatRole::System, "sys2"),
                ChatMessage::text(ChatRole::User, "first"),
                ChatMessage::text(ChatRole::Assistant, "ok"),
                ChatMessage::text(ChatRole::User, "second"),
            ],
            tools: vec![
                ToolSpec {
                    name: "fs_read".to_string(),
                    description: "read".to_string(),
                    input_schema: json!({"type":"object"}),
                },
                ToolSpec {
                    name: "fs_search".to_string(),
                    description: "search".to_string(),
                    input_schema: json!({"type":"object"}),
                },
            ],
            max_tokens: 256,
            temperature: None,
            stream: true,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let an_body = build_anthropic_payload(&an_cfg, &req);
        assert!(an_body["system"][0].get("cache_control").is_none());
        assert_eq!(an_body["system"][1]["cache_control"]["type"], "ephemeral");
        assert!(an_body["tools"][0].get("cache_control").is_none());
        assert_eq!(an_body["tools"][1]["cache_control"]["type"], "ephemeral");
        assert!(
            an_body["messages"][0]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert_eq!(
            an_body["messages"][2]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );

        let mut an_acc = AnthropicStreamAccumulator::new(&an_cfg.id, &an_cfg.model, Vec::new());
        an_acc.feed_sse(
            Some("message_start"),
            r#"{"type":"message_start","message":{"usage":{"input_tokens":100,"cache_read_input_tokens":80,"cache_creation_input_tokens":20}}}"#,
            None,
        ).unwrap();
        an_acc.feed_sse(
            None,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"ok"}}"#,
            None,
        ).unwrap();
        an_acc.feed_sse(
            Some("message_delta"),
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}"#,
            None,
        ).unwrap();
        an_acc
            .feed_sse(None, r#"{"type":"message_stop"}"#, None)
            .unwrap();
        let an_resp = an_acc.finish(None).unwrap();
        assert_eq!(an_resp.usage.input_tokens, 100);
        assert_eq!(an_resp.usage.cache_read_tokens, 80);
        assert_eq!(an_resp.usage.cache_write_tokens, 20);
        assert_eq!(an_resp.usage.output_tokens, 12);

        let ds_cfg = ProviderConfig::from_preset_or_default(
            "deepseek",
            Some("deepseek-reasoner"),
            None,
            "sk-ds".to_string(),
            DataEgressMode::CloudDirect,
        );
        let oa_body = build_openai_payload(&ds_cfg, &req);
        assert_eq!(oa_body["stream_options"]["include_usage"], true);

        let ollama_cfg = ProviderConfig::from_preset_or_default(
            "ollama",
            Some("qwen2.5-coder:7b"),
            None,
            String::new(),
            DataEgressMode::LocalOnly,
        );
        let ollama_body = build_openai_payload(&ollama_cfg, &req);
        assert!(ollama_body.get("stream_options").is_none());

        let mut oa_acc = OpenAiStreamAccumulator::new(&ds_cfg.id, &ds_cfg.model, Vec::new());
        oa_acc
            .feed_sse(
                None,
                r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#,
                None,
            )
            .unwrap();
        oa_acc.feed_sse(
            None,
            r#"{"choices":[],"usage":{"prompt_tokens":200,"completion_tokens":30,"prompt_cache_hit_tokens":150,"prompt_cache_miss_tokens":50}}"#,
            None,
        ).unwrap();
        let oa_resp = oa_acc.finish(None).unwrap();
        assert_eq!(oa_resp.usage.cache_read_tokens, 150);

        let ds_non_stream = br#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"prompt_cache_hit_tokens":64}}"#;
        let parsed = parse_openai_non_stream("deepseek", "deepseek-chat", ds_non_stream, vec![])
            .expect("parse deepseek usage");
        assert_eq!(parsed.usage.cache_read_tokens, 64);

        let oa_details_non_stream = br#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"prompt_tokens_details":{"cached_tokens":72},"prompt_cache_hit_tokens":10}}"#;
        let parsed_oa = parse_openai_non_stream("openai", "gpt-4.1", oa_details_non_stream, vec![])
            .expect("parse openai usage");
        assert_eq!(parsed_oa.usage.cache_read_tokens, 72);
    }

    #[tokio::test]
    async fn native_http_pool_reuses_keepalive_connection_for_bytes_and_sse() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accept_count_srv = Arc::clone(&accept_count);

        let srv = tokio::spawn(async move {
            let mut req_idx = 0usize;
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                accept_count_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = vec![0u8; 64 * 1024];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                    let header_end = req_str.find("\r\n\r\n").unwrap_or(req_str.len());
                    let cl = req_str[..header_end]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let mut have = n.saturating_sub(header_end + 4);
                    while have < cl {
                        let Ok(more) = sock.read(&mut buf).await else {
                            break;
                        };
                        if more == 0 {
                            break;
                        }
                        have += more;
                    }
                    req_idx += 1;
                    let resp = match req_idx {
                        1 => {
                            let body = r#"{"choices":[{"message":{"content":"non-stream-ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":3}}"#;
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        2 => {
                            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"sse-ok\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        3 => {
                            let body = r#"{"error":{"message":"rate limited"}}"#;
                            format!(
                                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 2\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        _ => {
                            let body = r#"{"error":{"message":"context length exceeded"}}"#;
                            format!(
                                "HTTP/1.1 413 Payload Too Large\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                                body.len()
                            )
                        }
                    };
                    if sock.write_all(resp.as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
        });

        let mut cfg = ProviderConfig::from_preset_or_default(
            "custom",
            Some("mock-model"),
            Some(&format!("http://{addr}/v1")),
            String::new(),
            DataEgressMode::LocalOnly,
        );
        cfg.max_retries = 0;
        let adapter = OpenAiCompatAdapter;

        let req_plain = ChatRequest {
            messages: vec![ChatMessage::text(ChatRole::User, "hello")],
            tools: vec![],
            max_tokens: 64,
            temperature: Some(0.0),
            stream: false,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let resp1 = adapter
            .complete(&cfg, &req_plain, None)
            .await
            .expect("non-stream ok");
        assert!(matches!(
            resp1.content.first(),
            Some(ContentBlock::Text { text }) if text == "non-stream-ok"
        ));

        let mut req_sse = req_plain.clone();
        req_sse.stream = true;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let resp2 = adapter
            .complete(&cfg, &req_sse, Some(tx))
            .await
            .expect("sse ok");
        assert!(matches!(
            resp2.content.first(),
            Some(ContentBlock::Text { text }) if text == "sse-ok"
        ));
        assert!(rx.try_recv().is_ok());

        let err_429 = adapter
            .complete(&cfg, &req_plain, None)
            .await
            .expect_err("expect 429");
        assert!(matches!(
            err_429,
            ProviderError::Retryable {
                status: Some(429),
                retry_after_ms: Some(2000),
                ..
            }
        ));

        let err_413 = adapter
            .complete(&cfg, &req_plain, None)
            .await
            .expect_err("expect 413");
        assert!(matches!(err_413, ProviderError::ContextTooLong { .. }));

        assert_eq!(
            accept_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "expected reqwest keep-alive pool to reuse a single TCP connection"
        );
        srv.abort();
    }

    #[test]
    fn unfinished_non_stream_replies_are_errors() {
        let oa = |choice: Value| {
            parse_openai_non_stream(
                "test",
                "mock",
                &serde_json::to_vec(&json!({"choices":[choice]})).unwrap(),
                vec![],
            )
        };
        assert_eq!(
            oa(json!({"message":{"content":"ok"}}))
                .unwrap()
                .text_concat(),
            "ok"
        );
        for reason in ["length", "content_filter", "tool_calls", "unknown"] {
            assert!(
                oa(json!({"message":{"content":"partial"},"finish_reason":reason})).is_err(),
                "{reason}"
            );
        }
        for message in [
            json!({"content":""}),
            json!({"content":" ","reasoning_content":"thinking"}),
            json!({"content":"partial","refusal":"declined"}),
        ] {
            assert!(oa(json!({"message":message,"finish_reason":"stop"})).is_err());
        }
        for args in ["{", "null", "[]", "\"{}\""] {
            let message = json!({"tool_calls":[
                {"id":"1","function":{"name":"fs_write","arguments":"{}"}},
                {"id":"2","function":{"name":"fs_write","arguments":args}}
            ]});
            assert!(matches!(
                oa(json!({"message":message,"finish_reason":"tool_calls"})),
                Err(ProviderError::Fatal { code, .. }) if code == "INVALID_TOOL_ARGUMENTS"
            ));
        }
        for reason in ["max_tokens", "refusal", "pause_turn"] {
            let body = json!({"content":[{"type":"text","text":"partial"}],"stop_reason":reason});
            assert!(
                parse_anthropic_non_stream(
                    "test",
                    "mock",
                    &serde_json::to_vec(&body).unwrap(),
                    vec![]
                )
                .is_err()
            );
        }
        for input in [json!("{}"), Value::Null, json!([]), json!({})] {
            let body = json!({"content":[{"type":"tool_use","id":"a","name":"git_status","input":input}],"stop_reason":"tool_use"});
            let parsed = parse_anthropic_non_stream(
                "test",
                "mock",
                &serde_json::to_vec(&body).unwrap(),
                vec![],
            );
            assert_eq!(parsed.is_ok(), input.is_object());
        }
    }

    #[tokio::test]
    async fn unfinished_sse_replies_never_complete() {
        let req = ChatRequest {
            messages: vec![ChatMessage::text(ChatRole::User, "hello")],
            tools: vec![],
            max_tokens: 64,
            temperature: None,
            stream: true,
            reasoning_effort: ReasoningEffort::Auto,
        };
        for (preset, expected_code, body) in [
            (
                "custom",
                "INCOMPLETE_RESPONSE",
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            ),
            (
                "custom",
                "RESPONSE_TRUNCATED",
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n",
            ),
            (
                "custom",
                "PROVIDER_ERROR",
                "data: {\"error\":{\"message\":\"sk-secret-value\"}}\n\ndata: [DONE]\n\n",
            ),
            (
                "custom",
                "PROVIDER_ERROR",
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\nevent: error\n\ndata: [DONE]\n\n",
            ),
            (
                "custom",
                "PROVIDER_ERROR",
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n{\"error\":\"failed\"}\n\ndata: [DONE]\n\n",
            ),
            (
                "custom",
                "INVALID_JSON",
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {broken\n\ndata: [DONE]\n\n",
            ),
            (
                "custom",
                "RESPONSE_REFUSED",
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\",\"refusal\":\"no\"}}]}\n\ndata: [DONE]\n\n",
            ),
            ("custom", "EMPTY_RESPONSE", "data: [DONE]\n\n"),
            (
                "custom",
                "INVALID_TOOL_ARGUMENTS",
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
                    "{\"id\":\"1\",\"function\":{\"name\":\"fs_write\",\"arguments\":\"{}\"}},",
                    "{\"id\":\"2\",\"function\":{\"name\":\"fs_write\",\"arguments\":\"{\"}}",
                    "]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
                ),
            ),
            (
                "anthropic",
                "PROVIDER_ERROR",
                "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n",
            ),
            (
                "anthropic",
                "INCOMPLETE_RESPONSE",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
            ),
            (
                "anthropic",
                "INCOMPLETE_RESPONSE",
                concat!(
                    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"a\",\"name\":\"git_status\",\"input\":{}}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
                ),
            ),
            (
                "anthropic",
                "RESPONSE_TRUNCATED",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
            ),
            (
                "anthropic",
                "INVALID_TOOL_ARGUMENTS",
                concat!(
                    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"a\",\"name\":\"fs_write\",\"input\":{}}}\n\n",
                    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\"}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
                ),
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(raw.as_bytes()).await.unwrap();
            });
            let cfg = ProviderConfig::from_preset_or_default(
                preset,
                Some("mock"),
                Some(&url),
                String::new(),
                DataEgressMode::LocalOnly,
            );
            let (tx, mut rx) = mpsc::unbounded_channel();
            let result = adapter_for_kind(cfg.kind)
                .complete(&cfg, &req, Some(tx))
                .await;
            server.await.unwrap();
            assert!(
                matches!(&result, Err(ProviderError::Fatal { code, message }) if code == expected_code && !message.contains("sk-secret-value")),
                "{body}: {result:?}"
            );
            while let Ok(event) = rx.try_recv() {
                assert!(!matches!(
                    event,
                    StreamDelta::Done | StreamDelta::ToolCall { .. }
                ));
            }
        }
    }

    #[test]
    fn openai_done_only_preserves_tool_arguments_split_across_utf8_bytes() {
        let mut acc = OpenAiStreamAccumulator::new("custom", "mock", vec![]);
        let mut sse = SseParser::new(|event, data| acc.feed_sse(event, data, None));
        let function = json!({"name":"fs_read","arguments":json!({"path":"源码.rs"}).to_string()});
        let payload =
            json!({"choices":[{"delta":{"tool_calls":[{"id":"a","function":function}]}}]});
        let raw = format!("data: {payload}\r\n\r\ndata: [DONE]");
        for byte in raw.as_bytes().chunks(1) {
            sse.feed_bytes(byte).unwrap();
        }
        sse.finish().unwrap();
        let reply = acc.finish(None).unwrap();
        assert_eq!(reply.stop_reason, "tool_calls");
        assert_eq!(reply.tool_calls()[0].2["path"], "源码.rs");
    }

    #[test]
    fn multimodal_image_encoding_openai_anthropic_and_vision_degradation() {
        let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        let b64 = encode_base64(png_bytes);
        assert_eq!(detect_image_mime(png_bytes), Some("image/png"));
        assert_eq!(detect_image_mime(b"not an image"), None);

        let req_plain = ChatRequest {
            messages: vec![ChatMessage::text(ChatRole::User, "text only")],
            tools: vec![],
            max_tokens: 64,
            temperature: None,
            stream: false,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let oa_cfg = ProviderConfig::from_preset_or_default(
            "openai",
            Some("gpt-4.1"),
            None,
            "sk-oa".to_string(),
            DataEgressMode::CloudDirect,
        );
        let oa_plain = build_openai_payload(&oa_cfg, &req_plain);
        assert_eq!(oa_plain["messages"][0]["content"], "text only");

        let req_img = ChatRequest {
            messages: vec![ChatMessage {
                role: ChatRole::User,
                content: vec![
                    ContentBlock::Text {
                        text: "look at this".to_string(),
                    },
                    ContentBlock::ImageRef {
                        mime: "image/png".to_string(),
                        url_or_data: b64.clone(),
                    },
                ],
            }],
            tools: vec![],
            max_tokens: 64,
            temperature: None,
            stream: false,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let oa_img = build_openai_payload(&oa_cfg, &req_img);
        assert!(oa_img["messages"][0]["content"].is_array());
        assert_eq!(oa_img["messages"][0]["content"][0]["type"], "text");
        assert_eq!(oa_img["messages"][0]["content"][1]["type"], "image_url");
        assert_eq!(
            oa_img["messages"][0]["content"][1]["image_url"]["url"],
            format!("data:image/png;base64,{b64}")
        );

        let an_cfg = ProviderConfig::from_preset_or_default(
            "anthropic",
            Some("claude-sonnet-4-5"),
            None,
            "sk-an".to_string(),
            DataEgressMode::CloudDirect,
        );
        let an_img = build_anthropic_payload(&an_cfg, &req_img);
        assert_eq!(an_img["messages"][0]["content"][0]["type"], "text");
        assert_eq!(an_img["messages"][0]["content"][1]["type"], "image");
        assert_eq!(
            an_img["messages"][0]["content"][1]["source"]["type"],
            "base64"
        );
        assert_eq!(
            an_img["messages"][0]["content"][1]["source"]["media_type"],
            "image/png"
        );
        assert_eq!(an_img["messages"][0]["content"][1]["source"]["data"], b64);

        let mut no_vision_cfg = oa_cfg.clone();
        no_vision_cfg.capabilities.supports_vision = false;
        let (degraded, notices) = negotiate_capabilities(&no_vision_cfg, &req_img);
        assert!(notices.iter().any(|n| n.capability == "vision"));
        assert!(
            degraded.messages[0]
                .content
                .iter()
                .all(|b| !matches!(b, ContentBlock::ImageRef { .. }))
        );
    }

    #[test]
    fn reasoning_effort_maps_anthropic_thinking_and_openai_safely() {
        let oa_cfg = ProviderConfig::from_preset_or_default(
            "openai",
            Some("gpt-5"),
            None,
            String::new(),
            DataEgressMode::CloudDirect,
        );
        let ds_cfg = ProviderConfig::from_preset_or_default(
            "deepseek",
            Some("deepseek-chat"),
            None,
            String::new(),
            DataEgressMode::CloudDirect,
        );
        let ollama_cfg = ProviderConfig::from_preset_or_default(
            "ollama",
            Some("qwen2.5-coder:7b"),
            None,
            String::new(),
            DataEgressMode::LocalOnly,
        );
        let an_cfg = ProviderConfig::from_preset_or_default(
            "anthropic",
            Some("claude-sonnet-4-20250514"),
            None,
            String::new(),
            DataEgressMode::CloudDirect,
        );

        let req_auto = ChatRequest {
            messages: vec![ChatMessage::text(ChatRole::User, "hi")],
            tools: vec![],
            max_tokens: 1024,
            temperature: Some(0.5),
            stream: false,
            reasoning_effort: ReasoningEffort::Auto,
        };
        assert!(
            build_openai_payload(&oa_cfg, &req_auto)
                .get("reasoning_effort")
                .is_none()
        );
        let an_auto = build_anthropic_payload(&an_cfg, &req_auto);
        assert!(an_auto.get("thinking").is_none());
        assert_eq!(an_auto["temperature"], json!(0.5));

        let req_high = ChatRequest {
            reasoning_effort: ReasoningEffort::High,
            ..req_auto
        };
        assert_eq!(
            build_openai_payload(&oa_cfg, &req_high)["reasoning_effort"],
            json!("high")
        );
        assert!(
            build_openai_payload(&ds_cfg, &req_high)
                .get("reasoning_effort")
                .is_none()
        );
        assert!(
            build_openai_payload(&ollama_cfg, &req_high)
                .get("reasoning_effort")
                .is_none()
        );

        let an_high = build_anthropic_payload(&an_cfg, &req_high);
        assert_eq!(an_high["thinking"]["type"], "enabled");
        assert_eq!(an_high["thinking"]["budget_tokens"], 12288);
        assert!(an_high["max_tokens"].as_u64().unwrap() >= 12288 + 2048);
        assert!(an_high.get("temperature").is_none());
    }

    #[test]
    fn model_supports_vision_detects_deepseek_flash_and_keeps_chat_text_only() {
        let ds_chat = ProviderConfig::from_preset_or_default(
            "deepseek",
            Some("deepseek-chat"),
            None,
            String::new(),
            DataEgressMode::CloudDirect,
        );
        let ds_flash = ProviderConfig::from_preset_or_default(
            "deepseek",
            Some("deepseek-flash"),
            None,
            String::new(),
            DataEgressMode::CloudDirect,
        );
        let custom_flash = ProviderConfig::from_preset_or_default(
            "custom",
            Some("deepseek-flash"),
            Some("https://api.example.com/v1"),
            String::new(),
            DataEgressMode::CloudDirect,
        );
        assert!(!ds_chat.capabilities.supports_vision);
        assert!(ds_flash.capabilities.supports_vision);
        assert!(custom_flash.capabilities.supports_vision);
    }

    #[tokio::test]
    async fn fetch_provider_models_live_filters_non_chat_and_blocks_local_only() {
        let openai_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let openai_addr = openai_listener.local_addr().unwrap();
        let openai_srv = tokio::spawn(async move {
            let (mut sock, _) = openai_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("GET /v1/models HTTP/1.1"), "{req}");
            assert!(
                req.to_ascii_lowercase()
                    .contains("authorization: bearer sk-test-oa")
            );
            let body = r#"{"data":[{"id":"text-embedding-3-large"},{"id":"whisper-1"},{"id":"gpt-4.1"},{"id":"o3-mini"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let oa_res = fetch_provider_models(
            "openai",
            &format!("http://{openai_addr}/v1"),
            "sk-test-oa",
            DataEgressMode::CloudDirect,
        )
        .await;
        openai_srv.await.unwrap();
        assert!(oa_res.fetched_live);
        let ids: Vec<&str> = oa_res.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["gpt-4.1", "o3-mini"]);
        assert!(oa_res.models[0].supports_vision);
        assert!(oa_res.models[1].supports_reasoning);

        let ant_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ant_addr = ant_listener.local_addr().unwrap();
        let ant_srv = tokio::spawn(async move {
            let (mut sock, _) = ant_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("GET /v1/models HTTP/1.1"), "{req}");
            assert!(req.to_ascii_lowercase().contains("x-api-key: sk-ant-test"));
            let body =
                r#"{"data":[{"id":"claude-sonnet-4-20250514"},{"id":"claude-opus-4-20250514"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let ant_res = fetch_provider_models(
            "anthropic",
            &format!("http://{ant_addr}"),
            "sk-ant-test",
            DataEgressMode::CloudDirect,
        )
        .await;
        ant_srv.await.unwrap();
        assert!(ant_res.fetched_live);
        assert_eq!(ant_res.models.len(), 2);

        // D60 local_only 阻止访问非 loopback 地址并回退预设
        let blocked = fetch_provider_models(
            "openai",
            "https://api.openai.com/v1",
            "sk-blocked",
            DataEgressMode::LocalOnly,
        )
        .await;
        assert!(!blocked.fetched_live);
        assert!(!blocked.models.is_empty());
        assert!(blocked.error.unwrap_or_default().contains("local_only"));

        // delete_provider_credential 原子删除指定供应商密钥
        let dir = tempfile::tempdir().unwrap();
        let cred_path = dir.path().join("credentials.json");
        save_provider_credential(&cred_path, "deepseek", "sk-ds").unwrap();
        save_provider_credential(&cred_path, "openai", "sk-oa").unwrap();
        assert!(delete_provider_credential(&cred_path, "deepseek").unwrap());
        assert!(!credential_status("deepseek", Some(&cred_path)).0);
        assert!(credential_status("openai", Some(&cred_path)).0);
    }

    #[test]
    fn catalog_uses_connection_identity_and_effort_metadata() {
        use harnix_workspace::config::ProviderConnectionConfig;
        let conns = vec![
            ProviderConnectionConfig {
                id: "deepseek".into(),
                kind: "deepseek".into(),
                display_name: "DeepSeek".into(),
                base_url: None,
                credential_base_url: Some("https://api.deepseek.com".into()),
            },
            ProviderConnectionConfig {
                id: "openai-2".into(),
                kind: "openai".into(),
                display_name: "第二个 OpenAI".into(),
                base_url: None,
                credential_base_url: Some("https://api.openai.com/v1".into()),
            },
            ProviderConnectionConfig {
                id: "anthropic-1".into(),
                kind: "anthropic".into(),
                display_name: "Claude".into(),
                base_url: None,
                credential_base_url: Some("https://api.anthropic.com".into()),
            },
        ];
        let creds = crate::connections::CredentialSnapshot::with_values(
            BTreeMap::from([
                ("deepseek".into(), "sk-ds".into()),
                ("openai-2".into(), "sk-oa".into()),
                ("anthropic-1".into(), "sk-an".into()),
            ]),
            BTreeMap::new(),
        );
        let out = fallback_models_for_connections(&conns, &creds);
        assert_eq!(out[0].provider, "deepseek");
        assert_eq!(out[1].provider, "openai-2");
        assert_eq!(out[1].provider_name, "第二个 OpenAI");
        assert_eq!(out[1].models[0].provider_kind, "openai");
        assert!(!out[0].models[0].supports_reasoning_effort);
        assert!(out[1].models[0].supports_reasoning_effort);
        assert!(out[2].models[0].supports_reasoning_effort);
    }

    #[tokio::test]
    async fn fetch_for_connections_never_uses_another_connections_key() {
        use harnix_workspace::config::ProviderConnectionConfig;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut headers = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Some(line) = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                {
                    headers.push(line.trim().to_string());
                }
                let body = r#"{"data":[{"id":"gpt-4.1"}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            headers
        });
        let url = format!("http://{addr}/v1");
        let conns = vec![
            ProviderConnectionConfig {
                id: "openai-a".into(),
                kind: "openai".into(),
                display_name: "A".into(),
                base_url: Some(url.clone()),
                credential_base_url: Some(format!("http://{addr}/v1")),
            },
            ProviderConnectionConfig {
                id: "openai-b".into(),
                kind: "openai".into(),
                display_name: "B".into(),
                base_url: Some(url),
                credential_base_url: Some(format!("http://{addr}/v1")),
            },
        ];
        let creds = crate::connections::CredentialSnapshot::with_values(
            BTreeMap::from([
                ("openai-a".into(), "sk-a".into()),
                ("openai-b".into(), "sk-b".into()),
            ]),
            BTreeMap::new(),
        );
        let out = fetch_models_for_connections(&conns, &creds, DataEgressMode::CloudDirect).await;
        let headers = server.await.unwrap();
        assert_eq!(out.len(), 2);
        assert!(headers.iter().any(|h| h.contains("sk-a")));
        assert!(headers.iter().any(|h| h.contains("sk-b")));

        let remote = vec![ProviderConnectionConfig {
            id: "openai-r".into(),
            kind: "openai".into(),
            display_name: "R".into(),
            base_url: Some("https://api.openai.com/v1".into()),
            credential_base_url: None,
        }];
        let blocked =
            fetch_models_for_connections(&remote, &creds, DataEgressMode::LocalOnly).await;
        assert!(!blocked[0].fetched_live);
        assert!(
            blocked[0]
                .error
                .as_deref()
                .unwrap_or("")
                .contains("local_only")
        );
    }

    #[test]
    fn anthropic_thinking_signature_and_redacted_blocks_roundtrip_verbatim() {
        // 1. 流式解析 thinking_delta + signature_delta + redacted_thinking + tool_use
        let mut acc = AnthropicStreamAccumulator::new("anthropic", "claude-sonnet-4-6", Vec::new());
        acc.feed_sse(
            Some("message_start"),
            r#"{"type":"message_start","message":{"usage":{"input_tokens":120}}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"step 1"}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig_part_1"}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"_part_2"}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"ENC_DATA_XYZ"}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"fs_read","input":{}}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"src/lib.rs\"}"}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("message_delta"),
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":40}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(Some("message_stop"), r#"{"type":"message_stop"}"#, None)
            .unwrap();

        let resp = acc.finish(None).unwrap();
        assert_eq!(resp.content.len(), 3);
        assert_eq!(
            resp.content[0],
            ContentBlock::Reasoning {
                text: "step 1".to_string(),
                signature: Some("sig_part_1_part_2".to_string()),
            }
        );
        assert_eq!(
            resp.content[1],
            ContentBlock::RedactedReasoning {
                data: "ENC_DATA_XYZ".to_string(),
            }
        );

        // 2. 多轮工具回传必须原样按序携带 thinking+signature 与 redacted_thinking，且跳过无签名的跨厂商推理块
        let an_cfg = ProviderConfig::from_preset_or_default(
            "anthropic",
            Some("claude-sonnet-4-6"),
            None,
            "sk-ant-test".to_string(),
            DataEgressMode::CloudDirect,
        );
        let req = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::User, "read lib"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![
                        ContentBlock::Reasoning {
                            text: "unsigned from deepseek".into(),
                            signature: None,
                        },
                        resp.content[0].clone(),
                        resp.content[1].clone(),
                        resp.content[2].clone(),
                    ],
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: vec![ContentBlock::ToolResult {
                        tool_call_id: "toolu_1".into(),
                        content: "pub fn ok() {}".into(),
                        is_error: false,
                        attachments: Vec::new(),
                    }],
                },
            ],
            tools: Vec::new(),
            max_tokens: 4096,
            temperature: None,
            stream: true,
            reasoning_effort: ReasoningEffort::Medium,
        };
        let payload = build_anthropic_payload(&an_cfg, &req);
        let asst_content = payload["messages"][1]["content"].as_array().unwrap();
        assert_eq!(asst_content.len(), 3);
        assert_eq!(asst_content[0]["type"], "thinking");
        assert_eq!(asst_content[0]["thinking"], "step 1");
        assert_eq!(asst_content[0]["signature"], "sig_part_1_part_2");
        assert_eq!(asst_content[1]["type"], "redacted_thinking");
        assert_eq!(asst_content[1]["data"], "ENC_DATA_XYZ");
        assert_eq!(asst_content[2]["type"], "tool_use");
    }

    #[test]
    fn multimodal_tool_result_encodes_for_anthropic_openai_and_strips_without_vision() {
        let img = ToolAttachment::Image {
            path: "ui/shot.png".into(),
            mime: "image/png".into(),
            url_or_data: "data:image/png;base64,AAAA".into(),
        };
        let req = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::User, "看下 ui/shot.png"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![ContentBlock::ToolCall {
                        id: "c1".into(),
                        name: "fs_read".into(),
                        arguments: json!({ "path": "ui/shot.png" }),
                    }],
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: vec![ContentBlock::ToolResult {
                        tool_call_id: "c1".into(),
                        content: "[已读取图片 ui/shot.png]".into(),
                        is_error: false,
                        attachments: vec![img],
                    }],
                },
            ],
            tools: Vec::new(),
            max_tokens: 1024,
            temperature: None,
            stream: false,
            reasoning_effort: ReasoningEffort::Auto,
        };

        let an_cfg = ProviderConfig {
            id: "anthropic".into(),
            preset_id: "anthropic".into(),
            kind: ProviderKind::AnthropicNative,
            base_url: "https://api.anthropic.com".into(),
            model: "claude-sonnet-4-6".into(),
            api_key: "sk-ant".into(),
            egress_mode: DataEgressMode::CloudDirect,
            capabilities: ProviderCapabilities {
                supports_vision: true,
                ..Default::default()
            },
            max_retries: 0,
            retry_base_delay_ms: 0,
        };
        let an_payload = build_anthropic_payload(&an_cfg, &req);
        let an_str = an_payload.to_string();
        assert!(an_str.contains("\"type\":\"tool_result\""), "an={an_str}");
        assert!(an_str.contains("\"type\":\"image\""), "an={an_str}");
        assert!(an_str.contains("\"data\":\"AAAA\""), "an={an_str}");

        let oai_cfg = ProviderConfig {
            kind: ProviderKind::OpenAiCompat,
            model: "gpt-4o".into(),
            ..an_cfg.clone()
        };
        let oai_payload = build_openai_payload(&oai_cfg, &req);
        let oai_msgs = oai_payload["messages"].as_array().unwrap();
        assert_eq!(oai_msgs.last().unwrap()["role"], "user");
        assert!(
            oai_payload
                .to_string()
                .contains("data:image/png;base64,AAAA"),
            "oai={oai_payload}"
        );

        let no_vis_cfg = ProviderConfig {
            capabilities: ProviderCapabilities {
                supports_vision: false,
                ..Default::default()
            },
            ..oai_cfg
        };
        let (degraded, notices) = negotiate_capabilities(&no_vis_cfg, &req);
        assert!(!notices.is_empty());
        let deg_payload = build_openai_payload(&no_vis_cfg, &degraded);
        assert!(!deg_payload.to_string().contains("image_url"));
    }
}
