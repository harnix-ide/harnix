//! Harnix 客户端与 `harnixd` 之间的有线协议、帧编解码与多路复用通道。

pub mod framing;
pub mod messages;
pub mod mux;
pub mod runtime_info;

pub use framing::{MAX_FRAME_BYTES, decode_frame, encode_frame, read_frame, write_frame};
pub use messages::{
    CancelReq, ControlEnvelope, ErrorResp, HelloReq, HelloResp, PROTOCOL_VERSION_MAX,
    PROTOCOL_VERSION_MIN, PingReq, PongResp, ServerInfoReq, ServerInfoResp, StreamHeader,
    StreamKind, constant_time_eq, control_envelope, negotiate_version,
};
pub use mux::{MuxClient, MuxStream, serve_connection, yamux_config};
pub use runtime_info::{
    EndpointKind, LOCK_FILENAME, RUNTIME_INFO_FILENAME, RuntimeInfo, SOCKET_FILENAME,
    TOKEN_FILENAME, default_runtime_dir, ensure_secure_dir, read_runtime_info,
    write_runtime_info_atomic,
};
