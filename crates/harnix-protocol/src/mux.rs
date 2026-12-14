//! 基于 `yamux` 的客户端多路复用句柄与服务端流分发循环。

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::task::Poll;

use futures::future::poll_fn;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use yamux::{Config, Connection, Mode, Stream};

use crate::framing::{read_frame, write_frame};
use crate::messages::{
    HelloReq, HelloResp, PROTOCOL_VERSION_MAX, PROTOCOL_VERSION_MIN, StreamHeader, StreamKind,
};

/// Tokio 兼容包装后的 `yamux` 逻辑流类型。
pub type MuxStream = Compat<Stream>;

/// 构造统一的 `yamux` 配置，沿用 M-1a 实测确定的 4 KiB 发送分片大小。
pub fn yamux_config() -> Config {
    let mut cfg = Config::default();
    cfg.set_split_send_size(4096);
    cfg
}

/// 客户端侧多路复用连接句柄，可按需开启不同类型的并发逻辑流。
#[derive(Clone)]
pub struct MuxClient {
    open_tx: mpsc::Sender<oneshot::Sender<yamux::Result<Stream>>>,
}

impl MuxClient {
    /// 在已建立的底层传输（UDS / TCP / 内存双工流）上启动 `yamux` 客户端驱动任务。
    pub fn connect<T>(io: T) -> Self
    where
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut conn = Connection::new(io.compat(), yamux_config(), Mode::Client);
        let (open_tx, mut open_rx) = mpsc::channel::<oneshot::Sender<yamux::Result<Stream>>>(32);

        tokio::spawn(async move {
            let mut pending: VecDeque<oneshot::Sender<yamux::Result<Stream>>> = VecDeque::new();
            let mut closing = false;
            let _ = poll_fn(|cx| {
                if !closing {
                    loop {
                        match open_rx.poll_recv(cx) {
                            Poll::Ready(Some(reply)) => pending.push_back(reply),
                            Poll::Ready(None) => {
                                closing = true;
                                break;
                            }
                            Poll::Pending => break,
                        }
                    }
                }
                if closing {
                    pending.clear();
                    return match conn.poll_close(cx) {
                        Poll::Ready(_) => Poll::Ready(()),
                        Poll::Pending => Poll::Pending,
                    };
                }
                while !pending.is_empty() {
                    match conn.poll_new_outbound(cx) {
                        Poll::Ready(res) => {
                            if let Some(reply) = pending.pop_front() {
                                let _ = reply.send(res);
                            }
                        }
                        Poll::Pending => break,
                    }
                }
                match conn.poll_next_inbound(cx) {
                    Poll::Ready(None) | Poll::Ready(Some(Err(_))) => Poll::Ready(()),
                    Poll::Ready(Some(Ok(_inbound))) => {
                        // M0 阶段客户端只主动开流，忽略未约定的入站流。
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                    Poll::Pending => Poll::Pending,
                }
            })
            .await;
        });

        Self { open_tx }
    }

    /// 打开指定类别与会话编号的逻辑流，并发送首帧 `StreamHeader`。
    pub async fn open_stream(&self, kind: StreamKind, session_id: u64) -> io::Result<MuxStream> {
        let (tx, rx) = oneshot::channel();
        self.open_tx
            .send(tx)
            .await
            .map_err(|_| io::Error::other("yamux client driver stopped"))?;
        let raw = rx
            .await
            .map_err(|_| io::Error::other("yamux stream open cancelled"))?
            .map_err(|err| io::Error::other(err.to_string()))?;
        let mut stream = raw.compat();
        let mut buf = Vec::with_capacity(32);
        write_frame(
            &mut stream,
            &StreamHeader {
                kind: kind.as_u32(),
                session_id,
            },
            &mut buf,
        )
        .await?;
        Ok(stream)
    }

    /// 打开控制流并完成协议版本与令牌 `Hello` 握手。
    pub async fn open_control_and_hello(
        &self,
        client_id: &str,
        client_version: &str,
        token: &str,
    ) -> io::Result<(MuxStream, HelloResp)> {
        let mut stream = self.open_stream(StreamKind::Control, 0).await?;
        let mut wbuf = Vec::with_capacity(128);
        let mut rbuf = Vec::with_capacity(128);
        let req = HelloReq {
            min_version: PROTOCOL_VERSION_MIN,
            max_version: PROTOCOL_VERSION_MAX,
            client_id: client_id.to_string(),
            client_version: client_version.to_string(),
            token: token.to_string(),
        };
        write_frame(&mut stream, &req, &mut wbuf).await?;

        let resp: HelloResp = read_frame(&mut stream, &mut rbuf)
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing HelloResp"))?;
        if !resp.accepted {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                if resp.error_message.is_empty() {
                    "handshake rejected by harnixd".to_string()
                } else {
                    resp.error_message.clone()
                },
            ));
        }
        if resp.chosen_version < PROTOCOL_VERSION_MIN || resp.chosen_version > PROTOCOL_VERSION_MAX
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported chosen protocol version: {}",
                    resp.chosen_version
                ),
            ));
        }
        Ok((stream, resp))
    }
}

/// 在单条客户端连接上运行服务端 `yamux` 驱动循环，为每条入站逻辑流拉起处理任务。
pub async fn serve_connection<T, F, Fut>(io: T, mut on_stream: F) -> io::Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: FnMut(MuxStream) -> Fut + Send,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut conn = Connection::new(io.compat(), yamux_config(), Mode::Server);
    poll_fn(|cx| {
        loop {
            match conn.poll_next_inbound(cx) {
                Poll::Ready(Some(Ok(stream))) => {
                    let fut = on_stream(stream.compat());
                    tokio::spawn(fut);
                }
                Poll::Ready(Some(Err(err))) => {
                    return Poll::Ready(Err(io::Error::other(err.to_string())));
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
    })
    .await
}
