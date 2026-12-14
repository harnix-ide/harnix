//! 4 字节大端长度前缀的 protobuf 帧编解码。

use std::io;

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// 单帧允许的最大负载长度（16 MiB）。
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// 将 `msg` 编码为 `[4B big-endian length][protobuf bytes]` 写入 `out`。
pub fn encode_frame<M: Message>(msg: &M, out: &mut Vec<u8>) -> io::Result<()> {
    out.clear();
    out.extend_from_slice(&[0u8; 4]);
    msg.encode(out)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let payload_len = out.len().saturating_sub(4);
    if payload_len > MAX_FRAME_BYTES {
        out.clear();
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("frame payload exceeds limit: {payload_len} > {MAX_FRAME_BYTES}"),
        ));
    }
    let len_u32 = u32::try_from(payload_len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame length overflow"))?;
    out[..4].copy_from_slice(&len_u32.to_be_bytes());
    Ok(())
}

/// 从完整字节切片解码一帧 protobuf 消息，同时校验长度头与上限。
pub fn decode_frame<M: Message + Default>(bytes: &[u8]) -> io::Result<M> {
    if bytes.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "frame shorter than 4-byte header",
        ));
    }
    let len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {len} > {MAX_FRAME_BYTES}"),
        ));
    }
    if bytes.len() != 4 + len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "frame length mismatch: header declares {len}, buffer has {}",
                bytes.len() - 4
            ),
        ));
    }
    M::decode(&bytes[4..]).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// 将 `msg` 写入异步流并刷新。
pub async fn write_frame<S, M>(stream: &mut S, msg: &M, buf: &mut Vec<u8>) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
    M: Message,
{
    encode_frame(msg, buf)?;
    stream.write_all(buf).await?;
    stream.flush().await
}

/// 从异步流读取下一帧消息；对端正常关闭（读长度为 EOF）时返回 `Ok(None)`。
pub async fn read_frame<S, M>(stream: &mut S, buf: &mut Vec<u8>) -> io::Result<Option<M>>
where
    S: AsyncRead + Unpin,
    M: Message + Default,
{
    let mut len_bytes = [0u8; 4];
    match stream.read_exact(&mut len_bytes).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_be_bytes(len_bytes) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {len} > {MAX_FRAME_BYTES}"),
        ));
    }
    buf.resize(len, 0);
    stream.read_exact(buf).await?;
    let msg = M::decode(&buf[..]).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    Ok(Some(msg))
}
