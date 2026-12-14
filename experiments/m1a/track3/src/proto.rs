//! Track 3 协议帧与 protobuf 消息定义（与 Track 4 保持同一套 `yamux` + `prost` 编码）。

use std::io;

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use yamux::Config;

pub const STREAM_CONTROL: u32 = 1;
pub const STREAM_PTY: u32 = 2;
pub const STREAM_FILE_TRANSFER: u32 = 3;

#[derive(Clone, PartialEq, Message)]
pub struct Hello {
    #[prost(uint32, tag = "1")]
    pub min_version: u32,
    #[prost(uint32, tag = "2")]
    pub max_version: u32,
    #[prost(string, tag = "3")]
    pub client_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct HelloAck {
    #[prost(uint32, tag = "1")]
    pub chosen_version: u32,
    #[prost(uint32, tag = "2")]
    pub server_pid: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct StreamHeader {
    #[prost(uint32, tag = "1")]
    pub kind: u32,
    #[prost(uint64, tag = "2")]
    pub session_id: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct ControlReq {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(bool, tag = "2")]
    pub inspect_sshd: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct ControlResp {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint32, tag = "2")]
    pub sshd_session_count: u32,
    #[prost(string, repeated, tag = "3")]
    pub sshd_lines: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PtyInput {
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PtyOutput {
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
    #[prost(uint32, tag = "2")]
    pub bridge_pid: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct FileUpload {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(bytes = "vec", tag = "2")]
    pub data: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct FileUploadAck {
    #[prost(uint64, tag = "1")]
    pub bytes: u64,
    #[prost(string, tag = "2")]
    pub sha256_hex: String,
}

pub fn yamux_config() -> Config {
    let mut cfg = Config::default();
    cfg.set_split_send_size(4096);
    cfg
}

pub async fn write_proto<S, M>(stream: &mut S, msg: &M, buf: &mut Vec<u8>) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
    M: Message,
{
    buf.clear();
    buf.extend_from_slice(&[0u8; 4]);
    msg.encode(buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let len = u32::try_from(buf.len() - 4)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too big"))?;
    buf[..4].copy_from_slice(&len.to_be_bytes());
    stream.write_all(buf).await?;
    stream.flush().await
}

pub async fn read_proto<S, M>(stream: &mut S, buf: &mut Vec<u8>) -> io::Result<Option<M>>
where
    S: AsyncRead + Unpin,
    M: Message + Default,
{
    let mut len_bytes = [0u8; 4];
    match stream.read_exact(&mut len_bytes).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len_bytes) as usize;
    if len > 64 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {len}"),
        ));
    }
    buf.resize(len, 0);
    stream.read_exact(buf).await?;
    let msg = M::decode(&buf[..]).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(msg))
}
