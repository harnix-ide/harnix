//! OpenAI Responses API（`/v1/responses`）与 Google Gemini 原生协议（`v1beta/models/...:streamGenerateContent`）适配器。
//!
//! 关键特性：
//! - OpenAI Responses API：支持无状态 `store: false`、`include: ["reasoning.encrypted_content"]`、
//!   加密推理项跨轮原样回传、`function_call` / `function_call_output` 与 SSE 增量流。
//! - Google Gemini 原生协议：支持 `x-goog-api-key` 认证、`systemInstruction`、`thinkingConfig`、
//!   `thoughtSignature` 跨多轮工具调用原样回传、`functionDeclarations` / `functionResponse`、多模态 `inlineData` 与 `usageMetadata` 缓存统计。

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::provider::{
    BoxFuture, ChatRequest, ChatResponse, ChatRole, ContentBlock, DegradationNotice,
    ProviderAdapter, ProviderConfig, ProviderError, ReasoningEffort, StreamDelta, ToolAttachment,
    Usage, check_egress_allowed, checked_response, incomplete_response, invalid_tool_arguments,
    negotiate_capabilities, parse_tool_arguments, post_json_bytes, post_json_stream,
    refused_response, response_error, split_base64_image,
};

// ============================================================================
// 1. OpenAI Responses API (`/v1/responses`)
// ============================================================================

/// OpenAI Responses API 原生适配器（面向 GPT-5 / Codex / o3 / o4 系列）。
pub struct OpenAiResponsesAdapter;

impl ProviderAdapter for OpenAiResponsesAdapter {
    fn adapter_name(&self) -> &'static str {
        "openai_responses"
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

            let base = cfg.base_url.trim().trim_end_matches('/');
            let endpoint = if base.ends_with("/responses") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/responses")
            } else {
                format!("{base}/v1/responses")
            };

            let mut headers = Vec::new();
            if !cfg.api_key.trim().is_empty() {
                headers.push((
                    "Authorization".to_string(),
                    format!("Bearer {}", cfg.api_key.trim()),
                ));
            }

            let body = build_openai_responses_payload(cfg, &eff_req);
            let body_bytes = serde_json::to_vec(&body).map_err(|e| ProviderError::Fatal {
                code: "SERIALIZE_FAILED".to_string(),
                message: e.to_string(),
            })?;

            if eff_req.stream {
                let mut acc =
                    OpenAiResponsesStreamAccumulator::new(&cfg.id, &cfg.model, degradations);
                post_json_stream(&endpoint, &headers, body_bytes, |ev_name, data| {
                    acc.feed_sse(ev_name, data, stream_tx.as_ref())
                })
                .await?;
                acc.finish(stream_tx.as_ref())
            } else {
                let resp_bytes = post_json_bytes(&endpoint, &headers, body_bytes).await?;
                parse_openai_responses_non_stream(&cfg.id, &cfg.model, &resp_bytes, degradations)
            }
        })
    }
}

pub(crate) fn build_openai_responses_payload(cfg: &ProviderConfig, req: &ChatRequest) -> Value {
    let mut system_parts = Vec::new();
    let mut input_items = Vec::new();

    for msg in &req.messages {
        match msg.role {
            ChatRole::System => {
                for b in &msg.content {
                    if let ContentBlock::Text { text } = b
                        && !text.trim().is_empty()
                    {
                        system_parts.push(text.clone());
                    }
                }
            }
            ChatRole::User => {
                let mut parts = Vec::new();
                for b in &msg.content {
                    match b {
                        ContentBlock::Text { text } => {
                            parts.push(json!({ "type": "input_text", "text": text }));
                        }
                        ContentBlock::ImageRef { url_or_data, .. } => {
                            parts.push(json!({
                                "type": "input_image",
                                "image_url": url_or_data,
                            }));
                        }
                        _ => {}
                    }
                }
                if !parts.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": parts,
                    }));
                }
            }
            ChatRole::Assistant => {
                let mut text_parts = Vec::new();
                for b in &msg.content {
                    match b {
                        ContentBlock::Reasoning {
                            text,
                            signature: Some(enc),
                        } if !enc.is_empty() => {
                            let summary = if text.trim().is_empty() {
                                Vec::new()
                            } else {
                                vec![json!({ "type": "summary_text", "text": text })]
                            };
                            input_items.push(json!({
                                "type": "reasoning",
                                "summary": summary,
                                "encrypted_content": enc,
                            }));
                        }
                        ContentBlock::RedactedReasoning { data } if !data.is_empty() => {
                            input_items.push(json!({
                                "type": "reasoning",
                                "summary": [],
                                "encrypted_content": data,
                            }));
                        }
                        ContentBlock::Text { text } if !text.is_empty() => {
                            text_parts.push(json!({ "type": "output_text", "text": text }));
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            if !text_parts.is_empty() {
                                input_items.push(json!({
                                    "type": "message",
                                    "role": "assistant",
                                    "content": std::mem::take(&mut text_parts),
                                }));
                            }
                            let arg_str = serde_json::to_string(arguments)
                                .unwrap_or_else(|_| "{}".to_string());
                            input_items.push(json!({
                                "type": "function_call",
                                "call_id": id,
                                "name": name,
                                "arguments": arg_str,
                            }));
                        }
                        _ => {}
                    }
                }
                if !text_parts.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": text_parts,
                    }));
                }
            }
            ChatRole::Tool => {
                let mut pending_images = Vec::new();
                for b in &msg.content {
                    if let ContentBlock::ToolResult {
                        tool_call_id,
                        content,
                        attachments,
                        ..
                    } = b
                    {
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": tool_call_id,
                            "output": content,
                        }));
                        for att in attachments {
                            let ToolAttachment::Image {
                                path, url_or_data, ..
                            } = att;
                            pending_images.push((path.clone(), url_or_data.clone()));
                        }
                    }
                }
                if !pending_images.is_empty() {
                    let mut parts = Vec::with_capacity(pending_images.len() * 2);
                    for (path, url) in pending_images {
                        let label = if path.is_empty() {
                            "[工具读取的图片附件]".to_string()
                        } else {
                            format!("[工具读取的工作区图片：{path}]")
                        };
                        parts.push(json!({ "type": "input_text", "text": label }));
                        parts.push(json!({ "type": "input_image", "image_url": url }));
                    }
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": parts,
                    }));
                }
            }
        }
    }

    let mut payload = serde_json::Map::new();
    payload.insert("model".into(), Value::String(cfg.model.clone()));
    payload.insert("store".into(), Value::Bool(false));
    payload.insert("stream".into(), Value::Bool(req.stream));
    payload.insert("input".into(), Value::Array(input_items));
    payload.insert(
        "max_output_tokens".into(),
        Value::Number(req.max_tokens.into()),
    );
    if !system_parts.is_empty() {
        payload.insert(
            "instructions".into(),
            Value::String(system_parts.join("\n\n")),
        );
    }
    if let Some(temp) = req.temperature
        && !cfg.capabilities.supports_reasoning
        && req.reasoning_effort == ReasoningEffort::Auto
    {
        payload.insert("temperature".into(), json!(temp));
    }
    if cfg.capabilities.supports_reasoning || req.reasoning_effort != ReasoningEffort::Auto {
        payload.insert("include".into(), json!(["reasoning.encrypted_content"]));
        if let Some(effort) = match req.reasoning_effort {
            ReasoningEffort::Auto => None,
            ReasoningEffort::Low => Some("low"),
            ReasoningEffort::Medium => Some("medium"),
            ReasoningEffort::High => Some("high"),
        } {
            payload.insert(
                "reasoning".into(),
                json!({ "effort": effort, "summary": "auto" }),
            );
        }
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                })
            })
            .collect();
        payload.insert("tools".into(), Value::Array(tools));
        payload.insert("parallel_tool_calls".into(), Value::Bool(true));
    }
    Value::Object(payload)
}

#[derive(Default)]
struct PendingResponsesCall {
    call_id: String,
    name: String,
    arguments: String,
}

struct OpenAiResponsesStreamAccumulator {
    provider_id: String,
    model: String,
    degradations: Vec<DegradationNotice>,
    text: String,
    reasoning_summary: String,
    encrypted_reasoning: Vec<(String, String)>,
    calls: BTreeMap<usize, PendingResponsesCall>,
    usage: Usage,
    stop_reason: Option<String>,
    completed: bool,
}

impl OpenAiResponsesStreamAccumulator {
    fn new(provider_id: &str, model: &str, degradations: Vec<DegradationNotice>) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            model: model.to_string(),
            degradations,
            text: String::new(),
            reasoning_summary: String::new(),
            encrypted_reasoning: Vec::new(),
            calls: BTreeMap::new(),
            usage: Usage::default(),
            stop_reason: None,
            completed: false,
        }
    }

    fn feed_sse(
        &mut self,
        event_name: Option<&str>,
        data: &str,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<(), ProviderError> {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }
        let val: Value = serde_json::from_str(trimmed).map_err(|_| {
            response_error("INVALID_SSE_JSON", "Responses API 流事件 JSON 解析失败")
        })?;
        let ev_type = val
            .get("type")
            .and_then(Value::as_str)
            .or(event_name)
            .unwrap_or("");
        match ev_type {
            "response.output_text.delta" => {
                if let Some(delta) = val.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    self.text.push_str(delta);
                    if let Some(tx) = tx {
                        let _ = tx.send(StreamDelta::Text(delta.to_string()));
                    }
                }
            }
            "response.output_text.done" => {
                if self.text.is_empty()
                    && let Some(full) = val.get("text").and_then(Value::as_str)
                    && !full.is_empty()
                {
                    self.text.push_str(full);
                    if let Some(tx) = tx {
                        let _ = tx.send(StreamDelta::Text(full.to_string()));
                    }
                }
            }
            "response.refusal.delta" | "response.refusal.done" => {
                return Err(refused_response());
            }
            "response.reasoning_summary_text.delta" | "response.reasoning.delta" => {
                if let Some(delta) = val.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    self.reasoning_summary.push_str(delta);
                    if let Some(tx) = tx {
                        let _ = tx.send(StreamDelta::Reasoning(delta.to_string()));
                    }
                }
            }
            "response.output_item.added" => {
                let idx = val.get("output_index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(item) = val.get("item")
                    && item.get("type").and_then(Value::as_str) == Some("function_call")
                {
                    let entry = self.calls.entry(idx).or_default();
                    if let Some(cid) = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                    {
                        entry.call_id = cid.to_string();
                    }
                    if let Some(name) = item.get("name").and_then(Value::as_str) {
                        entry.name = name.to_string();
                    }
                    if let Some(args) = item.get("arguments").and_then(Value::as_str)
                        && !args.is_empty()
                    {
                        entry.arguments = args.to_string();
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let idx = val.get("output_index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                    self.calls.entry(idx).or_default().arguments.push_str(delta);
                }
            }
            "response.function_call_arguments.done" => {
                let idx = val.get("output_index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(args) = val.get("arguments").and_then(Value::as_str) {
                    self.calls.entry(idx).or_default().arguments = args.to_string();
                }
            }
            "response.output_item.done" => {
                let idx = val.get("output_index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(item) = val.get("item") {
                    match item.get("type").and_then(Value::as_str).unwrap_or("") {
                        "reasoning" => {
                            let enc = item
                                .get("encrypted_content")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let mut sum_text = String::new();
                            if let Some(arr) = item.get("summary").and_then(Value::as_array) {
                                for s in arr {
                                    if let Some(t) = s.get("text").and_then(Value::as_str) {
                                        if !sum_text.is_empty() {
                                            sum_text.push('\n');
                                        }
                                        sum_text.push_str(t);
                                    }
                                }
                            }
                            if !enc.is_empty() {
                                self.encrypted_reasoning.push((sum_text, enc));
                            }
                        }
                        "message" => {
                            if let Some(parts) = item.get("content").and_then(Value::as_array) {
                                for part in parts {
                                    if part.get("type").and_then(Value::as_str) == Some("refusal") {
                                        return Err(refused_response());
                                    }
                                }
                            }
                        }
                        "function_call" => {
                            let entry = self.calls.entry(idx).or_default();
                            if let Some(cid) = item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(Value::as_str)
                            {
                                entry.call_id = cid.to_string();
                            }
                            if let Some(name) = item.get("name").and_then(Value::as_str) {
                                entry.name = name.to_string();
                            }
                            if let Some(args) = item.get("arguments").and_then(Value::as_str)
                                && !args.is_empty()
                            {
                                entry.arguments = args.to_string();
                            }
                        }
                        _ => {}
                    }
                }
            }
            "response.completed" => {
                self.completed = true;
                let resp_obj = val.get("response").unwrap_or(&val);
                self.usage = parse_responses_usage(resp_obj.get("usage"));
                let status = resp_obj
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                if status == "incomplete" {
                    return Err(response_error(
                        "RESPONSE_TRUNCATED",
                        "Responses API 回复达到长度限制已截断",
                    ));
                }
                self.stop_reason = Some(if self.calls.is_empty() {
                    "stop".to_string()
                } else {
                    "tool_calls".to_string()
                });
            }
            "response.incomplete" => {
                return Err(response_error(
                    "RESPONSE_TRUNCATED",
                    "Responses API 回复未完整结束（max_output_tokens）",
                ));
            }
            "response.failed" | "error" => {
                let msg = val
                    .pointer("/response/error/message")
                    .or_else(|| val.pointer("/error/message"))
                    .or_else(|| val.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Responses API 返回错误");
                return Err(response_error("RESPONSES_API_ERROR", msg));
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(
        self,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<ChatResponse, ProviderError> {
        if !self.completed && self.stop_reason.is_none() {
            return Err(incomplete_response());
        }
        let mut blocks = Vec::new();
        if !self.encrypted_reasoning.is_empty() {
            for (sum, enc) in self.encrypted_reasoning {
                blocks.push(ContentBlock::Reasoning {
                    text: sum,
                    signature: Some(enc),
                });
            }
        } else if !self.reasoning_summary.is_empty() {
            blocks.push(ContentBlock::Reasoning {
                text: self.reasoning_summary,
                signature: None,
            });
        }
        if !self.text.is_empty() {
            blocks.push(ContentBlock::Text { text: self.text });
        }
        for (idx, call) in self.calls.into_iter() {
            let parsed = if call.arguments.trim().is_empty() {
                json!({})
            } else {
                parse_tool_arguments(&call.arguments)?
            };
            let call_id = if call.call_id.trim().is_empty() {
                format!("resp_call_{idx}")
            } else {
                call.call_id
            };
            blocks.push(ContentBlock::ToolCall {
                id: call_id,
                name: call.name,
                arguments: parsed,
            });
        }
        let stop_reason = self.stop_reason.unwrap_or_else(|| "stop".to_string());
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

fn parse_responses_usage(usage_val: Option<&Value>) -> Usage {
    let Some(u) = usage_val else {
        return Usage::default();
    };
    Usage {
        input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: u
            .pointer("/input_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write_tokens: 0,
        raw: Some(u.clone()),
    }
}

pub(crate) fn parse_openai_responses_non_stream(
    provider_id: &str,
    model: &str,
    bytes: &[u8],
    degradations: Vec<DegradationNotice>,
) -> Result<ChatResponse, ProviderError> {
    let val: Value = serde_json::from_slice(bytes)
        .map_err(|_| response_error("INVALID_JSON", "Responses API 返回体不是合法 JSON"))?;
    let status = val.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "incomplete" {
        return Err(response_error(
            "RESPONSE_TRUNCATED",
            "Responses API 回复达到长度限制已截断",
        ));
    }
    if status == "failed" {
        let msg = val
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("Responses API 调用失败");
        return Err(response_error("RESPONSES_API_ERROR", msg));
    }

    let mut blocks = Vec::new();
    let mut has_tools = false;
    if let Some(output_arr) = val.get("output").and_then(Value::as_array) {
        for item in output_arr {
            match item.get("type").and_then(Value::as_str).unwrap_or("") {
                "reasoning" => {
                    let enc = item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let mut sum_text = String::new();
                    if let Some(arr) = item.get("summary").and_then(Value::as_array) {
                        for s in arr {
                            if let Some(t) = s.get("text").and_then(Value::as_str) {
                                if !sum_text.is_empty() {
                                    sum_text.push('\n');
                                }
                                sum_text.push_str(t);
                            }
                        }
                    }
                    if enc.is_some() || !sum_text.is_empty() {
                        blocks.push(ContentBlock::Reasoning {
                            text: sum_text,
                            signature: enc,
                        });
                    }
                }
                "message" => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            match part.get("type").and_then(Value::as_str).unwrap_or("") {
                                "output_text" => {
                                    if let Some(t) = part.get("text").and_then(Value::as_str)
                                        && !t.is_empty()
                                    {
                                        blocks.push(ContentBlock::Text {
                                            text: t.to_string(),
                                        });
                                    }
                                }
                                "refusal" => return Err(refused_response()),
                                _ => {}
                            }
                        }
                    }
                }
                "function_call" => {
                    has_tools = true;
                    let cid = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let raw_args = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("{}");
                    let parsed = if raw_args.trim().is_empty() {
                        json!({})
                    } else {
                        parse_tool_arguments(raw_args)?
                    };
                    blocks.push(ContentBlock::ToolCall {
                        id: cid,
                        name,
                        arguments: parsed,
                    });
                }
                _ => {}
            }
        }
    }
    let usage = parse_responses_usage(val.get("usage"));
    let stop_reason = if has_tools {
        "tool_calls".to_string()
    } else {
        "stop".to_string()
    };
    checked_response(
        ChatResponse {
            provider_id: provider_id.to_string(),
            model: model.to_string(),
            content: blocks,
            usage,
            stop_reason,
            degradations,
        },
        None,
    )
}

// ============================================================================
// 2. Google Gemini 原生协议 (`v1beta/models/{model}:streamGenerateContent`)
// ============================================================================

/// Google Gemini 原生 REST/SSE 适配器（支持 `thoughtSignature` 多轮工具保真、原生视觉与思考预算）。
pub struct GeminiNativeAdapter;

impl ProviderAdapter for GeminiNativeAdapter {
    fn adapter_name(&self) -> &'static str {
        "gemini_native"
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

            let endpoint = build_gemini_endpoint_url(&cfg.base_url, &cfg.model, eff_req.stream);
            let mut headers = Vec::new();
            if !cfg.api_key.trim().is_empty() {
                headers.push(("x-goog-api-key".to_string(), cfg.api_key.trim().to_string()));
            }

            let body = build_gemini_payload(cfg, &eff_req);
            let body_bytes = serde_json::to_vec(&body).map_err(|e| ProviderError::Fatal {
                code: "SERIALIZE_FAILED".to_string(),
                message: e.to_string(),
            })?;

            if eff_req.stream {
                let mut acc = GeminiStreamAccumulator::new(&cfg.id, &cfg.model, degradations);
                post_json_stream(&endpoint, &headers, body_bytes, |ev_name, data| {
                    acc.feed_sse(ev_name, data, stream_tx.as_ref())
                })
                .await?;
                acc.finish(stream_tx.as_ref())
            } else {
                let resp_bytes = post_json_bytes(&endpoint, &headers, body_bytes).await?;
                parse_gemini_non_stream(&cfg.id, &cfg.model, &resp_bytes, degradations)
            }
        })
    }
}

pub(crate) fn build_gemini_endpoint_url(base_url: &str, model: &str, stream: bool) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let model_name = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    let root = if trimmed.ends_with("/v1beta") || trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1beta")
    };
    if stream {
        format!("{root}/models/{model_name}:streamGenerateContent?alt=sse")
    } else {
        format!("{root}/models/{model_name}:generateContent")
    }
}

fn push_gemini_turn(contents: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(last) = contents.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(arr) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        arr.append(&mut parts);
        return;
    }
    contents.push(json!({
        "role": role,
        "parts": parts,
    }));
}

fn sanitize_gemini_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if matches!(k.as_str(), "$schema" | "additionalProperties" | "default") {
                    continue;
                }
                if k == "type" {
                    // Gemini 接受数组 type 的首选非 null 类型
                    if let Some(arr) = v.as_array() {
                        if let Some(first) =
                            arr.iter().filter_map(Value::as_str).find(|s| *s != "null")
                        {
                            out.insert(k.clone(), Value::String(first.to_string()));
                        }
                        continue;
                    }
                }
                out.insert(k.clone(), sanitize_gemini_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_gemini_schema).collect()),
        other => other.clone(),
    }
}

pub(crate) fn build_gemini_payload(cfg: &ProviderConfig, req: &ChatRequest) -> Value {
    let mut system_parts = Vec::new();
    let mut contents = Vec::new();
    let mut call_id_to_name: HashMap<String, String> = HashMap::new();

    for msg in &req.messages {
        match msg.role {
            ChatRole::System => {
                for b in &msg.content {
                    if let ContentBlock::Text { text } = b
                        && !text.trim().is_empty()
                    {
                        system_parts.push(json!({ "text": text }));
                    }
                }
            }
            ChatRole::User => {
                let mut parts = Vec::new();
                for b in &msg.content {
                    match b {
                        ContentBlock::Text { text } => {
                            parts.push(json!({ "text": text }));
                        }
                        ContentBlock::ImageRef { mime, url_or_data } => {
                            let (media_type, b64) = split_base64_image(mime, url_or_data);
                            parts.push(json!({
                                "inlineData": {
                                    "mimeType": media_type,
                                    "data": b64,
                                }
                            }));
                        }
                        _ => {}
                    }
                }
                push_gemini_turn(&mut contents, "user", parts);
            }
            ChatRole::Assistant => {
                let mut parts = Vec::new();
                let mut pending_sig: Option<String> = None;
                // Gemini 2.5/3 要求在含工具调用的轮次把 thoughtSignature 挂在首个 functionCall 上，
                // 避免被前置文本块消耗导致后续轮次 HTTP 400。
                let has_tool_call = msg
                    .content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ToolCall { .. }));
                for b in &msg.content {
                    match b {
                        ContentBlock::Reasoning { text, signature } => {
                            if let Some(sig) = signature.as_ref().filter(|s| !s.is_empty()) {
                                pending_sig = Some(sig.clone());
                            }
                            if !text.is_empty() {
                                let mut obj = serde_json::Map::new();
                                obj.insert("thought".into(), Value::Bool(true));
                                obj.insert("text".into(), Value::String(text.clone()));
                                parts.push(Value::Object(obj));
                            }
                        }
                        ContentBlock::RedactedReasoning { data } if !data.is_empty() => {
                            pending_sig = Some(data.clone());
                        }
                        ContentBlock::Text { text } if !text.is_empty() => {
                            let mut obj = serde_json::Map::new();
                            obj.insert("text".into(), Value::String(text.clone()));
                            if !has_tool_call && let Some(sig) = pending_sig.take() {
                                obj.insert("thoughtSignature".into(), Value::String(sig));
                            }
                            parts.push(Value::Object(obj));
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            call_id_to_name.insert(id.clone(), name.clone());
                            let mut obj = serde_json::Map::new();
                            obj.insert(
                                "functionCall".into(),
                                json!({
                                    "name": name,
                                    "args": arguments,
                                }),
                            );
                            if let Some(sig) = pending_sig.take() {
                                obj.insert("thoughtSignature".into(), Value::String(sig));
                            }
                            parts.push(Value::Object(obj));
                        }
                        _ => {}
                    }
                }
                push_gemini_turn(&mut contents, "model", parts);
            }
            ChatRole::Tool => {
                let mut parts = Vec::new();
                for b in &msg.content {
                    if let ContentBlock::ToolResult {
                        tool_call_id,
                        content,
                        is_error,
                        attachments,
                    } = b
                    {
                        let name = call_id_to_name
                            .get(tool_call_id)
                            .cloned()
                            .unwrap_or_else(|| "tool".to_string());
                        parts.push(json!({
                            "functionResponse": {
                                "name": name,
                                "response": {
                                    "output": content,
                                    "is_error": is_error,
                                }
                            }
                        }));
                        for att in attachments {
                            let ToolAttachment::Image {
                                mime, url_or_data, ..
                            } = att;
                            let (media_type, b64) = split_base64_image(mime, url_or_data);
                            parts.push(json!({
                                "inlineData": {
                                    "mimeType": media_type,
                                    "data": b64,
                                }
                            }));
                        }
                    }
                }
                push_gemini_turn(&mut contents, "user", parts);
            }
        }
    }

    let mut payload = serde_json::Map::new();
    payload.insert("contents".into(), Value::Array(contents));
    if !system_parts.is_empty() {
        payload.insert("systemInstruction".into(), json!({ "parts": system_parts }));
    }
    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": sanitize_gemini_schema(&t.input_schema),
                })
            })
            .collect();
        payload.insert("tools".into(), json!([{ "functionDeclarations": decls }]));
    }
    let mut gen_cfg = serde_json::Map::new();
    gen_cfg.insert(
        "maxOutputTokens".into(),
        Value::Number(req.max_tokens.into()),
    );
    if let Some(temp) = req.temperature {
        gen_cfg.insert("temperature".into(), json!(temp));
    }
    if let Some(budget) = match req.reasoning_effort {
        ReasoningEffort::Auto => None,
        ReasoningEffort::Low => Some(2048u32),
        ReasoningEffort::Medium => Some(6144u32),
        ReasoningEffort::High => Some(12288u32),
    } {
        gen_cfg.insert(
            "thinkingConfig".into(),
            json!({
                "includeThoughts": true,
                "thinkingBudget": budget,
            }),
        );
    } else if cfg.capabilities.supports_reasoning {
        gen_cfg.insert("thinkingConfig".into(), json!({ "includeThoughts": true }));
    }
    payload.insert("generationConfig".into(), Value::Object(gen_cfg));
    Value::Object(payload)
}

struct GeminiStreamAccumulator {
    provider_id: String,
    model: String,
    degradations: Vec<DegradationNotice>,
    text: String,
    reasoning: String,
    thought_signature: Option<String>,
    calls: Vec<(String, String, Value)>,
    usage: Usage,
    finish_reason: Option<String>,
}

impl GeminiStreamAccumulator {
    fn new(provider_id: &str, model: &str, degradations: Vec<DegradationNotice>) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            model: model.to_string(),
            degradations,
            text: String::new(),
            reasoning: String::new(),
            thought_signature: None,
            calls: Vec::new(),
            usage: Usage::default(),
            finish_reason: None,
        }
    }

    fn feed_sse(
        &mut self,
        _event_name: Option<&str>,
        data: &str,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<(), ProviderError> {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|_| response_error("INVALID_SSE_JSON", "Gemini 流事件 JSON 解析失败"))?;
        self.ingest_chunk(&val, tx)
    }

    fn ingest_chunk(
        &mut self,
        val: &Value,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<(), ProviderError> {
        if let Some(err_msg) = val.pointer("/error/message").and_then(Value::as_str) {
            return Err(response_error("GEMINI_API_ERROR", err_msg));
        }
        if let Some(u) = val.get("usageMetadata") {
            self.usage = parse_gemini_usage(u);
        }
        if let Some(cand) = val
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        {
            if let Some(parts) = cand.pointer("/content/parts").and_then(Value::as_array) {
                for part in parts {
                    if let Some(sig) = part
                        .get("thoughtSignature")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        self.thought_signature = Some(sig.to_string());
                    }
                    let is_thought = part
                        .get("thought")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if let Some(t) = part.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        if is_thought {
                            self.reasoning.push_str(t);
                            if let Some(tx) = tx {
                                let _ = tx.send(StreamDelta::Reasoning(t.to_string()));
                            }
                        } else {
                            self.text.push_str(t);
                            if let Some(tx) = tx {
                                let _ = tx.send(StreamDelta::Text(t.to_string()));
                            }
                        }
                    }
                    if let Some(fc) = part.get("functionCall") {
                        let name = fc
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                        if !args.is_object() {
                            return Err(invalid_tool_arguments());
                        }
                        let id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("gemini_call_{}", self.calls.len() + 1));
                        self.calls.push((id, name, args));
                    }
                }
            }
            if let Some(reason) = cand.get("finishReason").and_then(Value::as_str) {
                match reason {
                    "STOP" | "FINISH_REASON_UNSPECIFIED" => {
                        self.finish_reason = Some("stop".to_string());
                    }
                    "MAX_TOKENS" => {
                        return Err(response_error(
                            "RESPONSE_TRUNCATED",
                            "Gemini 回复达到最大长度限制已截断",
                        ));
                    }
                    "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST" => {
                        return Err(refused_response());
                    }
                    other => {
                        self.finish_reason = Some(other.to_ascii_lowercase());
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(
        self,
        tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<ChatResponse, ProviderError> {
        if self.finish_reason.is_none() && self.calls.is_empty() && self.text.is_empty() {
            return Err(incomplete_response());
        }
        let mut blocks = Vec::new();
        if !self.reasoning.is_empty() || self.thought_signature.is_some() {
            blocks.push(ContentBlock::Reasoning {
                text: self.reasoning,
                signature: self.thought_signature,
            });
        }
        if !self.text.is_empty() {
            blocks.push(ContentBlock::Text { text: self.text });
        }
        let has_calls = !self.calls.is_empty();
        for (id, name, arguments) in self.calls {
            blocks.push(ContentBlock::ToolCall {
                id,
                name,
                arguments,
            });
        }
        let stop_reason = if has_calls {
            "tool_calls".to_string()
        } else {
            self.finish_reason.unwrap_or_else(|| "stop".to_string())
        };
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

fn parse_gemini_usage(u: &Value) -> Usage {
    let prompt = u
        .get("promptTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cand = u
        .get("candidatesTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let thoughts = u
        .get("thoughtsTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = u
        .get("cachedContentTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Usage {
        input_tokens: prompt,
        output_tokens: cand.saturating_add(thoughts),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        raw: Some(u.clone()),
    }
}

pub(crate) fn parse_gemini_non_stream(
    provider_id: &str,
    model: &str,
    bytes: &[u8],
    degradations: Vec<DegradationNotice>,
) -> Result<ChatResponse, ProviderError> {
    let val: Value = serde_json::from_slice(bytes)
        .map_err(|_| response_error("INVALID_JSON", "Gemini 返回体不是合法 JSON"))?;
    let mut acc = GeminiStreamAccumulator::new(provider_id, model, degradations);
    acc.ingest_chunk(&val, None)?;
    acc.finish(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderKind;
    use crate::provider::{ChatMessage, DataEgressMode, ProviderCapabilities, ToolSpec};

    #[test]
    fn openai_responses_sse_and_encrypted_reasoning_roundtrip() {
        let cfg = ProviderConfig {
            id: "openai-resp".into(),
            preset_id: "openai_responses".into(),
            kind: ProviderKind::OpenAiResponses,
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-5.3-codex".into(),
            api_key: "sk-test".into(),
            egress_mode: DataEgressMode::CloudDirect,
            capabilities: ProviderCapabilities {
                supports_reasoning: true,
                supports_vision: true,
                ..Default::default()
            },
            max_retries: 0,
            retry_base_delay_ms: 0,
        };
        let mut acc = OpenAiResponsesStreamAccumulator::new(&cfg.id, &cfg.model, Vec::new());
        acc.feed_sse(
            Some("response.reasoning_summary_text.delta"),
            r#"{"type":"response.reasoning_summary_text.delta","delta":"先检查文件"}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("response.output_item.done"),
            r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","summary":[{"type":"summary_text","text":"先检查文件"}],"encrypted_content":"ENC_REASON_99"}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("response.output_item.added"),
            r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call_r1","name":"fs_read","arguments":""}}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("response.function_call_arguments.delta"),
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\"path\":\"src/lib.rs\"}"}"#,
            None,
        )
        .unwrap();
        acc.feed_sse(
            Some("response.completed"),
            r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":200,"output_tokens":40,"input_tokens_details":{"cached_tokens":120}}}}"#,
            None,
        )
        .unwrap();
        let resp = acc.finish(None).unwrap();
        assert_eq!(resp.usage.cache_read_tokens, 120);
        assert_eq!(resp.tool_calls().len(), 1);

        // 下一轮请求必须把 encrypted_content + function_call + function_call_output 完整回传
        let req2 = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::System, "You are Harnix."),
                ChatMessage::text(ChatRole::User, "读 src/lib.rs"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: resp.content,
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: vec![ContentBlock::ToolResult {
                        tool_call_id: "call_r1".into(),
                        content: "pub fn ok() {}".into(),
                        is_error: false,
                        attachments: Vec::new(),
                    }],
                },
            ],
            tools: vec![ToolSpec {
                name: "fs_read".into(),
                description: "Read file".into(),
                input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
            }],
            max_tokens: 4096,
            temperature: None,
            stream: true,
            reasoning_effort: ReasoningEffort::High,
        };
        let payload = build_openai_responses_payload(&cfg, &req2);
        let pstr = payload.to_string();
        assert!(pstr.contains("ENC_REASON_99"), "payload={pstr}");
        assert!(
            pstr.contains("\"type\":\"function_call_output\""),
            "payload={pstr}"
        );
        assert!(pstr.contains("\"call_id\":\"call_r1\""), "payload={pstr}");
        assert_eq!(payload["reasoning"]["effort"], "high");
    }

    #[test]
    fn gemini_native_sse_and_thought_signature_roundtrip() {
        let cfg = ProviderConfig {
            id: "gemini".into(),
            preset_id: "gemini".into(),
            kind: ProviderKind::GeminiNative,
            base_url: "https://generativelanguage.googleapis.com".into(),
            model: "gemini-2.5-pro".into(),
            api_key: "AIza-test".into(),
            egress_mode: DataEgressMode::CloudDirect,
            capabilities: ProviderCapabilities {
                supports_reasoning: true,
                supports_vision: true,
                ..Default::default()
            },
            max_retries: 0,
            retry_base_delay_ms: 0,
        };
        let mut acc = GeminiStreamAccumulator::new(&cfg.id, &cfg.model, Vec::new());
        acc.feed_sse(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"thought":true,"text":"分析调用链"},{"thoughtSignature":"SIG_GEM_777","functionCall":{"name":"fs_read","args":{"path":"Cargo.toml"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":300,"candidatesTokenCount":35,"thoughtsTokenCount":15,"cachedContentTokenCount":100}}"#,
            None,
        )
        .unwrap();
        let resp = acc.finish(None).unwrap();
        assert_eq!(resp.usage.input_tokens, 300);
        assert_eq!(resp.usage.output_tokens, 50);
        assert_eq!(resp.usage.cache_read_tokens, 100);
        let calls = resp.tool_calls();
        assert_eq!(calls.len(), 1);
        let call_id = calls[0].0.to_string();

        let req2 = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::System, "系统指令"),
                ChatMessage::text(ChatRole::User, "看 Cargo.toml"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: resp.content,
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: vec![ContentBlock::ToolResult {
                        tool_call_id: call_id,
                        content: "[workspace]".into(),
                        is_error: false,
                        attachments: Vec::new(),
                    }],
                },
            ],
            tools: vec![ToolSpec {
                name: "fs_read".into(),
                description: "Read file".into(),
                input_schema: json!({"type":"object","additionalProperties":false,"properties":{"path":{"type":"string"}}}),
            }],
            max_tokens: 4096,
            temperature: Some(0.1),
            stream: true,
            reasoning_effort: ReasoningEffort::Medium,
        };
        let payload = build_gemini_payload(&cfg, &req2);
        let pstr = payload.to_string();
        assert!(
            pstr.contains("\"thoughtSignature\":\"SIG_GEM_777\""),
            "payload={pstr}"
        );
        assert!(pstr.contains("\"functionResponse\""), "payload={pstr}");
        assert!(pstr.contains("\"name\":\"fs_read\""), "payload={pstr}");
        assert!(
            !pstr.contains("additionalProperties"),
            "should strip unsupported schema key"
        );
        assert_eq!(
            payload["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            6144
        );
    }

    #[test]
    fn gemini_attaches_thought_signature_to_function_call_not_preceding_text_and_responses_omits_temp_on_reasoning()
     {
        let gem_cfg = ProviderConfig {
            id: "gem".into(),
            preset_id: "gemini".into(),
            kind: ProviderKind::GeminiNative,
            base_url: "https://generativelanguage.googleapis.com".into(),
            model: "gemini-2.5-pro".into(),
            api_key: "AIza-test".into(),
            egress_mode: DataEgressMode::CloudDirect,
            capabilities: ProviderCapabilities {
                supports_reasoning: true,
                ..Default::default()
            },
            max_retries: 0,
            retry_base_delay_ms: 0,
        };
        let req = ChatRequest {
            messages: vec![
                ChatMessage::text(ChatRole::User, "检查 Cargo.toml"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![
                        ContentBlock::Reasoning {
                            text: "思考".into(),
                            signature: Some("SIG_MUST_ON_FC".into()),
                        },
                        ContentBlock::Text {
                            text: "我先读取 Cargo.toml".into(),
                        },
                        ContentBlock::ToolCall {
                            id: "gc1".into(),
                            name: "fs_read".into(),
                            arguments: json!({"path": "Cargo.toml"}),
                        },
                    ],
                },
            ],
            tools: Vec::new(),
            max_tokens: 1024,
            temperature: Some(0.2),
            stream: true,
            reasoning_effort: ReasoningEffort::Auto,
        };
        let gem_payload = build_gemini_payload(&gem_cfg, &req);
        let model_parts = gem_payload["contents"][1]["parts"].as_array().unwrap();
        let text_part = model_parts
            .iter()
            .find(|p| p.get("text").and_then(Value::as_str) == Some("我先读取 Cargo.toml"))
            .unwrap();
        let fc_part = model_parts
            .iter()
            .find(|p| p.get("functionCall").is_some())
            .unwrap();
        assert!(
            text_part.get("thoughtSignature").is_none(),
            "text part must not steal thoughtSignature from functionCall"
        );
        assert_eq!(
            fc_part.get("thoughtSignature").and_then(Value::as_str),
            Some("SIG_MUST_ON_FC")
        );

        // OpenAI Responses reasoning model must omit `temperature` even when effort == Auto, and reject refusal SSE
        let resp_cfg = ProviderConfig {
            id: "oai-r".into(),
            preset_id: "openai_responses".into(),
            kind: ProviderKind::OpenAiResponses,
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-5.2-codex".into(),
            api_key: "sk-test".into(),
            egress_mode: DataEgressMode::CloudDirect,
            capabilities: ProviderCapabilities {
                supports_reasoning: true,
                ..Default::default()
            },
            max_retries: 0,
            retry_base_delay_ms: 0,
        };
        let resp_payload = build_openai_responses_payload(&resp_cfg, &req);
        assert!(
            resp_payload.get("temperature").is_none(),
            "reasoning models on Responses API must not send temperature"
        );
        let mut acc =
            OpenAiResponsesStreamAccumulator::new(&resp_cfg.id, &resp_cfg.model, Vec::new());
        let refusal_err = acc
            .feed_sse(
                Some("response.refusal.delta"),
                r#"{"type":"response.refusal.delta","delta":"cannot comply"}"#,
                None,
            )
            .unwrap_err();
        assert!(refusal_err.to_string().contains("RESPONSE_REFUSED"));
    }
}
