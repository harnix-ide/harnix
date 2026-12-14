//! Harnix 协议 v1 protobuf 消息定义与版本协商辅助函数。

use prost::Message;

/// 当前协议支持的最小主版本号。
pub const PROTOCOL_VERSION_MIN: u32 = 1;
/// 当前协议支持的最大主版本号。
pub const PROTOCOL_VERSION_MAX: u32 = 1;

/// `yamux` 逻辑流类型，由每条流首帧 `StreamHeader.kind` 标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum StreamKind {
    Control = 1,
    Pty = 2,
    FileTransfer = 3,
    AgentEvents = 4,
}

impl StreamKind {
    /// 转为 wire 编码整数。
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

impl TryFrom<u32> for StreamKind {
    type Error = u32;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Control),
            2 => Ok(Self::Pty),
            3 => Ok(Self::FileTransfer),
            4 => Ok(Self::AgentEvents),
            other => Err(other),
        }
    }
}

/// 每条新建 `yamux` 流的头帧，声明通道类别和关联会话编号。
#[derive(Clone, PartialEq, Message)]
pub struct StreamHeader {
    #[prost(uint32, tag = "1")]
    pub kind: u32,
    #[prost(uint64, tag = "2")]
    pub session_id: u64,
}

/// 客户端在控制流建立后发送的第一条握手请求。
#[derive(Clone, PartialEq, Message)]
pub struct HelloReq {
    #[prost(uint32, tag = "1")]
    pub min_version: u32,
    #[prost(uint32, tag = "2")]
    pub max_version: u32,
    #[prost(string, tag = "3")]
    pub client_id: String,
    #[prost(string, tag = "4")]
    pub client_version: String,
    #[prost(string, tag = "5")]
    pub token: String,
}

/// 服务端对 `HelloReq` 的握手响应。
#[derive(Clone, PartialEq, Message)]
pub struct HelloResp {
    #[prost(bool, tag = "1")]
    pub accepted: bool,
    #[prost(uint32, tag = "2")]
    pub chosen_version: u32,
    #[prost(string, tag = "3")]
    pub server_version: String,
    #[prost(uint32, tag = "4")]
    pub server_pid: u32,
    #[prost(string, tag = "5")]
    pub error_message: String,
}

/// 连通性与往返延迟探测请求。
#[derive(Clone, PartialEq, Message)]
pub struct PingReq {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub client_time_ms: u64,
}

/// `PingReq` 的回显响应。
#[derive(Clone, PartialEq, Message)]
pub struct PongResp {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub server_time_ms: u64,
}

/// 查询服务端版本、运行环境和运行时长。
#[derive(Clone, PartialEq, Message)]
pub struct ServerInfoReq {}

/// 服务端基础元信息响应。
#[derive(Clone, PartialEq, Message)]
pub struct ServerInfoResp {
    #[prost(string, tag = "1")]
    pub version: String,
    #[prost(uint32, tag = "2")]
    pub protocol_version: u32,
    #[prost(uint32, tag = "3")]
    pub pid: u32,
    #[prost(string, tag = "4")]
    pub os: String,
    #[prost(string, tag = "5")]
    pub arch: String,
    #[prost(uint64, tag = "6")]
    pub uptime_ms: u64,
}

/// 按请求编号取消仍在执行的控制请求（M0 预留）。
#[derive(Clone, PartialEq, Message)]
pub struct CancelReq {
    #[prost(uint64, tag = "1")]
    pub target_id: u64,
}

/// 协议层通用错误响应。
#[derive(Clone, PartialEq, Message)]
pub struct ErrorResp {
    #[prost(string, tag = "1")]
    pub code: String,
    #[prost(string, tag = "2")]
    pub message: String,
}

/// 控制流统一信封：`id` 对应请求/响应匹配编号。
#[derive(Clone, PartialEq, Message)]
pub struct ControlEnvelope {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(oneof = "control_envelope::Payload", tags = "10, 11, 12, 13, 14, 15")]
    pub payload: Option<control_envelope::Payload>,
}

pub mod control_envelope {
    use super::{CancelReq, ErrorResp, PingReq, PongResp, ServerInfoReq, ServerInfoResp};

    #[derive(Clone, PartialEq, ::prost::Oneof)]
    pub enum Payload {
        #[prost(message, tag = "10")]
        Ping(PingReq),
        #[prost(message, tag = "11")]
        Pong(PongResp),
        #[prost(message, tag = "12")]
        ServerInfoReq(ServerInfoReq),
        #[prost(message, tag = "13")]
        ServerInfoResp(ServerInfoResp),
        #[prost(message, tag = "14")]
        Cancel(CancelReq),
        #[prost(message, tag = "15")]
        Error(ErrorResp),
    }
}

/// 在客户端与服务端版本区间内选取双方共同支持的最高版本。
pub fn negotiate_version(
    client_min: u32,
    client_max: u32,
    server_min: u32,
    server_max: u32,
) -> Option<u32> {
    if client_min > client_max || server_min > server_max {
        return None;
    }
    let low = client_min.max(server_min);
    let high = client_max.min(server_max);
    if low <= high { Some(high) } else { None }
}

/// 常量时间字节串比较，用于校验本地握手令牌。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len_diff = a.len() ^ b.len();
    let min_len = a.len().min(b.len());
    let mut diff = len_diff;
    for i in 0..min_len {
        diff |= usize::from(a[i] ^ b[i]);
    }
    diff == 0
}
