//! L3 独立进程双协议纯数据编解码：`protobuf-v1` 与 `jsonrpc-2.0`（`Content-Length` / `NDJSON`）。
//!
//! 严格按清单声明的协议模式分帧，绝不靠内容猜测切换格式。本模块无磁盘、网络和渲染依赖。

use std::fmt;

use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// L3 单条消息默认上限（4 MiB）。
pub const MAX_L3_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
/// 当前 L3 协议版本号。
pub const L3_PROTOCOL_VERSION: u32 = 1;

/// 清单显式选择的 L3 传输与分帧模式（两端不得猜测切换）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum L3Protocol {
    ProtobufV1,
    JsonRpc20ContentLength,
    JsonRpc20Ndjson,
}

impl L3Protocol {
    /// 严格解析清单中的协议字段。
    pub fn parse(raw: &str) -> Result<Self, L3CodecError> {
        match raw.trim() {
            "protobuf-v1" => Ok(Self::ProtobufV1),
            "jsonrpc-2.0" | "jsonrpc-2.0:content-length" => Ok(Self::JsonRpc20ContentLength),
            "jsonrpc-2.0:ndjson" => Ok(Self::JsonRpc20Ndjson),
            other => Err(L3CodecError::UnsupportedProtocol(other.to_owned())),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProtobufV1 => "protobuf-v1",
            Self::JsonRpc20ContentLength => "jsonrpc-2.0:content-length",
            Self::JsonRpc20Ndjson => "jsonrpc-2.0:ndjson",
        }
    }
}

/// 编解码错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum L3CodecError {
    UnsupportedProtocol(String),
    MessageTooLarge { bytes: usize, limit: usize },
    Framing(String),
    InvalidPayload(String),
}

impl fmt::Display for L3CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedProtocol(p) => write!(f, "不支持的 L3 协议：{p}"),
            Self::MessageTooLarge { bytes, limit } => {
                write!(f, "L3 消息过大：{bytes} 字节，上限 {limit} 字节")
            }
            Self::Framing(m) => write!(f, "L3 分帧错误：{m}"),
            Self::InvalidPayload(m) => write!(f, "L3 载荷无效：{m}"),
        }
    }
}

impl std::error::Error for L3CodecError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3HandshakeReq {
    pub protocol_version: u32,
    pub host_api_version: String,
    pub workspace_id: String,
    pub plugin_id: String,
    pub instance_id: String,
    pub generation: u64,
    pub max_message_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3HandshakeResp {
    pub accepted: bool,
    pub protocol_version: u32,
    pub api_version: String,
    pub interfaces: Vec<String>,
    pub max_message_bytes: u32,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3Request {
    pub id: u64,
    pub method: String,
    pub params_json: String,
    pub deadline_ms: u64,
    pub side_effectful: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3Response {
    pub id: u64,
    pub ok: bool,
    pub result_json: String,
    pub error_code: String,
    pub error_message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3Cancel {
    pub target_id: u64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3Chunk {
    pub request_id: u64,
    pub seq: u32,
    pub is_last: bool,
    pub payload: Vec<u8>,
}

/// 两种协议共享的统一 L3 领域消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum L3Message {
    HandshakeReq(L3HandshakeReq),
    HandshakeResp(L3HandshakeResp),
    Request(L3Request),
    Response(L3Response),
    Cancel(L3Cancel),
    Chunk(L3Chunk),
    HealthPing(u64),
    HealthPong(u64),
}

// --- Protobuf v1 wire 结构体 ---

#[derive(Clone, PartialEq, Message)]
struct ProtoHandshakeReq {
    #[prost(uint32, tag = "1")]
    protocol_version: u32,
    #[prost(string, tag = "2")]
    host_api_version: String,
    #[prost(string, tag = "3")]
    workspace_id: String,
    #[prost(string, tag = "4")]
    plugin_id: String,
    #[prost(string, tag = "5")]
    instance_id: String,
    #[prost(uint64, tag = "6")]
    generation: u64,
    #[prost(uint32, tag = "7")]
    max_message_bytes: u32,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoHandshakeResp {
    #[prost(bool, tag = "1")]
    accepted: bool,
    #[prost(uint32, tag = "2")]
    protocol_version: u32,
    #[prost(string, tag = "3")]
    api_version: String,
    #[prost(string, repeated, tag = "4")]
    interfaces: Vec<String>,
    #[prost(uint32, tag = "5")]
    max_message_bytes: u32,
    #[prost(string, tag = "6")]
    error: String,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoRequest {
    #[prost(uint64, tag = "1")]
    id: u64,
    #[prost(string, tag = "2")]
    method: String,
    #[prost(string, tag = "3")]
    params_json: String,
    #[prost(uint64, tag = "4")]
    deadline_ms: u64,
    #[prost(bool, tag = "5")]
    side_effectful: bool,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoResponse {
    #[prost(uint64, tag = "1")]
    id: u64,
    #[prost(bool, tag = "2")]
    ok: bool,
    #[prost(string, tag = "3")]
    result_json: String,
    #[prost(string, tag = "4")]
    error_code: String,
    #[prost(string, tag = "5")]
    error_message: String,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoCancel {
    #[prost(uint64, tag = "1")]
    target_id: u64,
    #[prost(string, tag = "2")]
    reason: String,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoChunk {
    #[prost(uint64, tag = "1")]
    request_id: u64,
    #[prost(uint32, tag = "2")]
    seq: u32,
    #[prost(bool, tag = "3")]
    is_last: bool,
    #[prost(bytes = "vec", tag = "4")]
    payload: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoEnvelope {
    #[prost(oneof = "ProtoPayload", tags = "1, 2, 3, 4, 5, 6, 7, 8")]
    payload: Option<ProtoPayload>,
}

#[derive(Clone, PartialEq, ::prost::Oneof)]
enum ProtoPayload {
    #[prost(message, tag = "1")]
    HandshakeReq(ProtoHandshakeReq),
    #[prost(message, tag = "2")]
    HandshakeResp(ProtoHandshakeResp),
    #[prost(message, tag = "3")]
    Request(ProtoRequest),
    #[prost(message, tag = "4")]
    Response(ProtoResponse),
    #[prost(message, tag = "5")]
    Cancel(ProtoCancel),
    #[prost(message, tag = "6")]
    Chunk(ProtoChunk),
    #[prost(uint64, tag = "7")]
    HealthPing(u64),
    #[prost(uint64, tag = "8")]
    HealthPong(u64),
}

fn to_proto(msg: &L3Message) -> ProtoEnvelope {
    let payload = match msg {
        L3Message::HandshakeReq(r) => ProtoPayload::HandshakeReq(ProtoHandshakeReq {
            protocol_version: r.protocol_version,
            host_api_version: r.host_api_version.clone(),
            workspace_id: r.workspace_id.clone(),
            plugin_id: r.plugin_id.clone(),
            instance_id: r.instance_id.clone(),
            generation: r.generation,
            max_message_bytes: r.max_message_bytes,
        }),
        L3Message::HandshakeResp(r) => ProtoPayload::HandshakeResp(ProtoHandshakeResp {
            accepted: r.accepted,
            protocol_version: r.protocol_version,
            api_version: r.api_version.clone(),
            interfaces: r.interfaces.clone(),
            max_message_bytes: r.max_message_bytes,
            error: r.error.clone(),
        }),
        L3Message::Request(r) => ProtoPayload::Request(ProtoRequest {
            id: r.id,
            method: r.method.clone(),
            params_json: r.params_json.clone(),
            deadline_ms: r.deadline_ms,
            side_effectful: r.side_effectful,
        }),
        L3Message::Response(r) => ProtoPayload::Response(ProtoResponse {
            id: r.id,
            ok: r.ok,
            result_json: r.result_json.clone(),
            error_code: r.error_code.clone(),
            error_message: r.error_message.clone(),
        }),
        L3Message::Cancel(c) => ProtoPayload::Cancel(ProtoCancel {
            target_id: c.target_id,
            reason: c.reason.clone(),
        }),
        L3Message::Chunk(c) => ProtoPayload::Chunk(ProtoChunk {
            request_id: c.request_id,
            seq: c.seq,
            is_last: c.is_last,
            payload: c.payload.clone(),
        }),
        L3Message::HealthPing(seq) => ProtoPayload::HealthPing(*seq),
        L3Message::HealthPong(seq) => ProtoPayload::HealthPong(*seq),
    };
    ProtoEnvelope {
        payload: Some(payload),
    }
}

fn from_proto(env: ProtoEnvelope) -> Result<L3Message, L3CodecError> {
    let Some(payload) = env.payload else {
        return Err(L3CodecError::InvalidPayload("空 protobuf 载荷".into()));
    };
    Ok(match payload {
        ProtoPayload::HandshakeReq(r) => L3Message::HandshakeReq(L3HandshakeReq {
            protocol_version: r.protocol_version,
            host_api_version: r.host_api_version,
            workspace_id: r.workspace_id,
            plugin_id: r.plugin_id,
            instance_id: r.instance_id,
            generation: r.generation,
            max_message_bytes: r.max_message_bytes,
        }),
        ProtoPayload::HandshakeResp(r) => L3Message::HandshakeResp(L3HandshakeResp {
            accepted: r.accepted,
            protocol_version: r.protocol_version,
            api_version: r.api_version,
            interfaces: r.interfaces,
            max_message_bytes: r.max_message_bytes,
            error: r.error,
        }),
        ProtoPayload::Request(r) => L3Message::Request(L3Request {
            id: r.id,
            method: r.method,
            params_json: r.params_json,
            deadline_ms: r.deadline_ms,
            side_effectful: r.side_effectful,
        }),
        ProtoPayload::Response(r) => L3Message::Response(L3Response {
            id: r.id,
            ok: r.ok,
            result_json: r.result_json,
            error_code: r.error_code,
            error_message: r.error_message,
        }),
        ProtoPayload::Cancel(c) => L3Message::Cancel(L3Cancel {
            target_id: c.target_id,
            reason: c.reason,
        }),
        ProtoPayload::Chunk(c) => L3Message::Chunk(L3Chunk {
            request_id: c.request_id,
            seq: c.seq,
            is_last: c.is_last,
            payload: c.payload,
        }),
        ProtoPayload::HealthPing(seq) => L3Message::HealthPing(seq),
        ProtoPayload::HealthPong(seq) => L3Message::HealthPong(seq),
    })
}

// --- JSON-RPC 2.0 编码（用 hex 封装分块二进制负载，无 UTF-8 破坏） ---

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(s: &str) -> Result<Vec<u8>, L3CodecError> {
    if !s.len().is_multiple_of(2) {
        return Err(L3CodecError::InvalidPayload("chunk hex 长度非偶数".into()));
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, L3CodecError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(L3CodecError::InvalidPayload("非法 hex 字符".into())),
    }
}

fn to_jsonrpc_value(msg: &L3Message) -> Value {
    match msg {
        L3Message::HandshakeReq(r) => json!({
            "jsonrpc": "2.0",
            "method": "harnix/handshake",
            "params": r,
        }),
        L3Message::HandshakeResp(r) => json!({
            "jsonrpc": "2.0",
            "method": "harnix/handshake_resp",
            "params": r,
        }),
        L3Message::Request(r) => json!({
            "jsonrpc": "2.0",
            "id": r.id,
            "method": r.method,
            "params": {
                "params_json": r.params_json,
                "deadline_ms": r.deadline_ms,
                "side_effectful": r.side_effectful,
            }
        }),
        L3Message::Response(r) => {
            if r.ok {
                json!({
                    "jsonrpc": "2.0",
                    "id": r.id,
                    "result": { "result_json": r.result_json }
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": r.id,
                    "error": {
                        "code": -32000,
                        "message": r.error_message,
                        "data": { "error_code": r.error_code }
                    }
                })
            }
        }
        L3Message::Cancel(c) => json!({
            "jsonrpc": "2.0",
            "method": "$/cancelRequest",
            "params": c,
        }),
        L3Message::Chunk(c) => json!({
            "jsonrpc": "2.0",
            "method": "harnix/chunk",
            "params": {
                "request_id": c.request_id,
                "seq": c.seq,
                "is_last": c.is_last,
                "payload_hex": encode_hex(&c.payload),
            }
        }),
        L3Message::HealthPing(seq) => json!({
            "jsonrpc": "2.0",
            "method": "harnix/ping",
            "params": { "seq": seq }
        }),
        L3Message::HealthPong(seq) => json!({
            "jsonrpc": "2.0",
            "method": "harnix/pong",
            "params": { "seq": seq }
        }),
    }
}

fn from_jsonrpc_value(v: Value) -> Result<L3Message, L3CodecError> {
    if v.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(L3CodecError::InvalidPayload("缺少 jsonrpc: \"2.0\"".into()));
    }
    if let Some(method) = v.get("method").and_then(Value::as_str) {
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        return match method {
            "harnix/handshake" => {
                let req: L3HandshakeReq = serde_json::from_value(params)
                    .map_err(|e| L3CodecError::InvalidPayload(e.to_string()))?;
                Ok(L3Message::HandshakeReq(req))
            }
            "harnix/handshake_resp" => {
                let resp: L3HandshakeResp = serde_json::from_value(params)
                    .map_err(|e| L3CodecError::InvalidPayload(e.to_string()))?;
                Ok(L3Message::HandshakeResp(resp))
            }
            "$/cancelRequest" => {
                let c: L3Cancel = serde_json::from_value(params)
                    .map_err(|e| L3CodecError::InvalidPayload(e.to_string()))?;
                Ok(L3Message::Cancel(c))
            }
            "harnix/chunk" => {
                let request_id = params
                    .get("request_id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| L3CodecError::InvalidPayload("chunk 缺少 request_id".into()))?;
                let seq = params
                    .get("seq")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| L3CodecError::InvalidPayload("chunk 序号无效".into()))?;
                let is_last = params
                    .get("is_last")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| L3CodecError::InvalidPayload("chunk 缺少 is_last".into()))?;
                let hex = params
                    .get("payload_hex")
                    .and_then(Value::as_str)
                    .ok_or_else(|| L3CodecError::InvalidPayload("chunk 缺少 payload_hex".into()))?;
                Ok(L3Message::Chunk(L3Chunk {
                    request_id,
                    seq,
                    is_last,
                    payload: decode_hex(hex)?,
                }))
            }
            "harnix/ping" => {
                let seq = params
                    .get("seq")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| L3CodecError::InvalidPayload("ping 缺少 seq".into()))?;
                Ok(L3Message::HealthPing(seq))
            }
            "harnix/pong" => {
                let seq = params
                    .get("seq")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| L3CodecError::InvalidPayload("pong 缺少 seq".into()))?;
                Ok(L3Message::HealthPong(seq))
            }
            other => {
                let id = v
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| L3CodecError::InvalidPayload("request 缺少 id".into()))?;
                let params_json = params
                    .get("params_json")
                    .and_then(Value::as_str)
                    .ok_or_else(|| L3CodecError::InvalidPayload("请求缺少 params_json".into()))?
                    .to_owned();
                let deadline_ms = params
                    .get("deadline_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let side_effectful = params
                    .get("side_effectful")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Ok(L3Message::Request(L3Request {
                    id,
                    method: other.to_owned(),
                    params_json,
                    deadline_ms,
                    side_effectful,
                }))
            }
        };
    }

    let id = v
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| L3CodecError::InvalidPayload("response 缺少 id".into()))?;
    if let Some(err) = v.get("error") {
        let error_message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let error_code = err
            .get("data")
            .and_then(|d| d.get("error_code"))
            .and_then(Value::as_str)
            .unwrap_or("PLUGIN_ERROR")
            .to_owned();
        return Ok(L3Message::Response(L3Response {
            id,
            ok: false,
            result_json: String::new(),
            error_code,
            error_message,
        }));
    }
    if let Some(res) = v.get("result") {
        let result_json = res
            .get("result_json")
            .and_then(Value::as_str)
            .ok_or_else(|| L3CodecError::InvalidPayload("响应缺少 result_json".into()))?
            .to_owned();
        return Ok(L3Message::Response(L3Response {
            id,
            ok: true,
            result_json,
            error_code: String::new(),
            error_message: String::new(),
        }));
    }
    Err(L3CodecError::InvalidPayload("无效的 JSON-RPC 消息".into()))
}

/// 按显式协议模式编码单帧。
pub fn encode_frame(
    protocol: L3Protocol,
    msg: &L3Message,
    max_bytes: usize,
) -> Result<Vec<u8>, L3CodecError> {
    match protocol {
        L3Protocol::ProtobufV1 => {
            let body = to_proto(msg).encode_to_vec();
            if body.len() > max_bytes {
                return Err(L3CodecError::MessageTooLarge {
                    bytes: body.len(),
                    limit: max_bytes,
                });
            }
            let mut frame = Vec::with_capacity(4 + body.len());
            frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
            frame.extend_from_slice(&body);
            Ok(frame)
        }
        L3Protocol::JsonRpc20ContentLength => {
            let body = serde_json::to_vec(&to_jsonrpc_value(msg))
                .map_err(|e| L3CodecError::InvalidPayload(e.to_string()))?;
            if body.len() > max_bytes {
                return Err(L3CodecError::MessageTooLarge {
                    bytes: body.len(),
                    limit: max_bytes,
                });
            }
            let header = format!("Content-Length: {}\r\n\r\n", body.len());
            let mut frame = Vec::with_capacity(header.len() + body.len());
            frame.extend_from_slice(header.as_bytes());
            frame.extend_from_slice(&body);
            Ok(frame)
        }
        L3Protocol::JsonRpc20Ndjson => {
            let mut body = serde_json::to_vec(&to_jsonrpc_value(msg))
                .map_err(|e| L3CodecError::InvalidPayload(e.to_string()))?;
            if body.len() > max_bytes {
                return Err(L3CodecError::MessageTooLarge {
                    bytes: body.len(),
                    limit: max_bytes,
                });
            }
            body.push(b'\n');
            Ok(body)
        }
    }
}

/// 尝试从缓冲头部按显式协议模式解码一帧；数据不足时返回 `Ok(None)`，格式错配立刻报错。
pub fn try_decode_frame(
    protocol: L3Protocol,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<Option<L3Message>, L3CodecError> {
    match protocol {
        L3Protocol::ProtobufV1 => {
            if buf.len() < 4 {
                return Ok(None);
            }
            let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if len > max_bytes {
                return Err(L3CodecError::MessageTooLarge {
                    bytes: len,
                    limit: max_bytes,
                });
            }
            if buf.len() < 4 + len {
                return Ok(None);
            }
            let body: Vec<u8> = buf.drain(..4 + len).skip(4).collect();
            let env = ProtoEnvelope::decode(body.as_slice())
                .map_err(|e| L3CodecError::Framing(format!("protobuf 解码失败：{e}")))?;
            from_proto(env).map(Some)
        }
        L3Protocol::JsonRpc20ContentLength => {
            let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                if buf.len() > 1024 {
                    return Err(L3CodecError::Framing("缺少 Content-Length 头结束符".into()));
                }
                return Ok(None);
            };
            if header_end > 1024 {
                return Err(L3CodecError::Framing("消息头过长".into()));
            }
            let header = std::str::from_utf8(&buf[..header_end])
                .map_err(|_| L3CodecError::Framing("Content-Length 头非 UTF-8".into()))?;
            let mut content_len = None;
            for line in header.split("\r\n") {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    let parsed = v
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| L3CodecError::Framing("无效 Content-Length 数值".into()))?;
                    if content_len.replace(parsed).is_some() {
                        return Err(L3CodecError::Framing("Content-Length 重复".into()));
                    }
                }
            }
            let Some(len) = content_len else {
                return Err(L3CodecError::Framing("缺少 Content-Length 头".into()));
            };
            if len > max_bytes {
                return Err(L3CodecError::MessageTooLarge {
                    bytes: len,
                    limit: max_bytes,
                });
            }
            let total = (header_end + 4)
                .checked_add(len)
                .ok_or_else(|| L3CodecError::Framing("消息长度溢出".into()))?;
            if buf.len() < total {
                return Ok(None);
            }
            let body: Vec<u8> = buf.drain(..total).skip(header_end + 4).collect();
            let val: Value = serde_json::from_slice(&body)
                .map_err(|e| L3CodecError::InvalidPayload(format!("JSON 解析失败：{e}")))?;
            from_jsonrpc_value(val).map(Some)
        }
        L3Protocol::JsonRpc20Ndjson => {
            let Some(nl) = buf.iter().position(|&b| b == b'\n') else {
                if buf.len() > max_bytes {
                    return Err(L3CodecError::MessageTooLarge {
                        bytes: buf.len(),
                        limit: max_bytes,
                    });
                }
                return Ok(None);
            };
            if nl > max_bytes {
                return Err(L3CodecError::MessageTooLarge {
                    bytes: nl,
                    limit: max_bytes,
                });
            }
            let mut line: Vec<u8> = buf.drain(..=nl).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let val: Value = serde_json::from_slice(&line)
                .map_err(|e| L3CodecError::InvalidPayload(format!("NDJSON 解析失败：{e}")))?;
            from_jsonrpc_value(val).map(Some)
        }
    }
}
