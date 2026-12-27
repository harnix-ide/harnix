//! 基于 `yamux` 的双向多路复用句柄、流优先级调度门控与服务端流分发循环。

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use futures::future::poll_fn;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use yamux::{Config, Connection, Mode, Stream};

use crate::framing::{read_frame, write_frame};
use crate::messages::{
    HelloReq, HelloResp, PROTOCOL_VERSION_MAX, PROTOCOL_VERSION_MIN, StreamHeader, StreamKind,
    StreamPriority,
};

/// Tokio 兼容包装后的 `yamux` 逻辑流类型。
pub type MuxStream = Compat<Stream>;

/// 构造统一的 `yamux` 配置，沿用 M-1a 实测确定的 4 KiB 发送分片大小，防低优大块独占 socket。
pub fn yamux_config() -> Config {
    let mut cfg = Config::default();
    cfg.set_split_send_size(4096);
    cfg
}

/// 三级流优先级发送让路门控：高优帧排队或发送期间，低优流暂停发送分片让出通路。
#[derive(Debug, Default)]
pub struct PriorityGate {
    high_inflight: AtomicUsize,
    idle_notify: Notify,
}

impl PriorityGate {
    /// 创建门控实例。
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 标记高优任务进入窗口，析构时自动释放。
    pub fn enter_high(self: &Arc<Self>) -> HighPriorityGuard {
        self.high_inflight.fetch_add(1, Ordering::SeqCst);
        HighPriorityGuard {
            gate: Arc::clone(self),
        }
    }

    /// 低优流写分片前调用：若存在高优任务，优先让渡直到高优清空或短暂超时。
    pub async fn yield_for_high(&self) {
        if self.high_inflight.load(Ordering::SeqCst) == 0 {
            return;
        }
        let notified = self.idle_notify.notified();
        if self.high_inflight.load(Ordering::SeqCst) == 0 {
            return;
        }
        let _ = tokio::time::timeout(std::time::Duration::from_millis(8), notified).await;
    }

    /// 当前活跃高优任务数（供可观测性检查）。
    pub fn high_inflight_count(&self) -> usize {
        self.high_inflight.load(Ordering::SeqCst)
    }
}

/// 高优任务守卫，离开作用域自动减少计数并唤醒等待的低优流。
pub struct HighPriorityGuard {
    gate: Arc<PriorityGate>,
}

impl Drop for HighPriorityGuard {
    fn drop(&mut self) {
        if self.gate.high_inflight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.gate.idle_notify.notify_waiters();
        }
    }
}

async fn open_yamux_stream_with_header(
    open_tx: &mpsc::Sender<oneshot::Sender<yamux::Result<Stream>>>,
    kind: StreamKind,
    session_id: u64,
    priority: StreamPriority,
) -> io::Result<MuxStream> {
    let (tx, rx) = oneshot::channel();
    open_tx
        .send(tx)
        .await
        .map_err(|_| io::Error::other("yamux driver stopped"))?;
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
            priority: priority.as_u32(),
        },
        &mut buf,
    )
    .await?;
    Ok(stream)
}

async fn drive_yamux_connection<T, F, Fut>(
    io: T,
    mode: Mode,
    mut open_rx: mpsc::Receiver<oneshot::Sender<yamux::Result<Stream>>>,
    mut on_inbound: F,
) -> io::Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: FnMut(MuxStream) -> Fut + Send,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut conn = Connection::new(io.compat(), yamux_config(), mode);
    let mut pending: VecDeque<oneshot::Sender<yamux::Result<Stream>>> = VecDeque::new();
    let mut open_closed = false;

    poll_fn(|cx| {
        if !open_closed {
            loop {
                match open_rx.poll_recv(cx) {
                    Poll::Ready(Some(reply)) => pending.push_back(reply),
                    Poll::Ready(None) => {
                        open_closed = true;
                        break;
                    }
                    Poll::Pending => break,
                }
            }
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

        loop {
            match conn.poll_next_inbound(cx) {
                Poll::Ready(Some(Ok(inbound))) => {
                    let fut = on_inbound(inbound.compat());
                    tokio::spawn(fut);
                }
                Poll::Ready(Some(Err(err))) => {
                    pending.clear();
                    return Poll::Ready(Err(io::Error::other(err.to_string())));
                }
                Poll::Ready(None) => {
                    pending.clear();
                    return Poll::Ready(Ok(()));
                }
                Poll::Pending => break,
            }
        }

        if open_closed && mode == Mode::Client && pending.is_empty() {
            return match conn.poll_close(cx) {
                Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
                Poll::Ready(Err(err)) => Poll::Ready(Err(io::Error::other(err.to_string()))),
                Poll::Pending => Poll::Pending,
            };
        }

        Poll::Pending
    })
    .await
}

/// 客户端侧多路复用连接句柄，可按需开启并接收不同类型的并发逻辑流。
#[derive(Clone)]
pub struct MuxClient {
    open_tx: mpsc::Sender<oneshot::Sender<yamux::Result<Stream>>>,
}

impl MuxClient {
    /// 底层连接已经退出，不能再打开新的流。
    pub fn is_closed(&self) -> bool {
        self.open_tx.is_closed()
    }

    /// 在已建立的底层传输（UDS / TCP / 内存双工流）上启动 `yamux` 客户端驱动任务（忽略服务端入站流）。
    pub fn connect<T>(io: T) -> Self
    where
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        Self::connect_with_inbound(io, |_inbound| async {})
    }

    /// 启动客户端 `yamux` 驱动并允许接收服务端主动发起的入站逻辑流（如 `remote` 端口转发）。
    pub fn connect_with_inbound<T, F, Fut>(io: T, on_inbound: F) -> Self
    where
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
        F: FnMut(MuxStream) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (open_tx, open_rx) = mpsc::channel::<oneshot::Sender<yamux::Result<Stream>>>(32);
        tokio::spawn(async move {
            let _ = drive_yamux_connection(io, Mode::Client, open_rx, on_inbound).await;
        });
        Self { open_tx }
    }

    /// 打开指定类别与会话编号的逻辑流，自动按流类别填充默认优先级并发送首帧 `StreamHeader`。
    pub async fn open_stream(&self, kind: StreamKind, session_id: u64) -> io::Result<MuxStream> {
        self.open_stream_with_priority(kind, session_id, StreamPriority::default_for_kind(kind))
            .await
    }

    /// 以显式优先级打开指定类别与会话编号的逻辑流。
    pub async fn open_stream_with_priority(
        &self,
        kind: StreamKind,
        session_id: u64,
        priority: StreamPriority,
    ) -> io::Result<MuxStream> {
        open_yamux_stream_with_header(&self.open_tx, kind, session_id, priority).await
    }

    /// 打开控制流并完成协议版本与令牌 `Hello` 握手（不宣告可选扩展能力）。
    pub async fn open_control_and_hello(
        &self,
        client_id: &str,
        client_version: &str,
        token: &str,
    ) -> io::Result<(MuxStream, HelloResp)> {
        self.open_control_with_features(client_id, client_version, token, &[])
            .await
    }

    /// 打开控制流并完成带可选能力列表的 `Hello` 握手。
    pub async fn open_control_with_features(
        &self,
        client_id: &str,
        client_version: &str,
        token: &str,
        features: &[String],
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
            features: features.to_vec(),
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

/// 服务端侧双向开流句柄，用于在单条隧道内由服务端反开子流（例如 `remote` 端口转发）。
#[derive(Clone)]
pub struct MuxServerHandle {
    open_tx: mpsc::Sender<oneshot::Sender<yamux::Result<Stream>>>,
}

impl MuxServerHandle {
    /// 服务端向已连接的客户端反向打开一条逻辑流。
    pub async fn open_stream(&self, kind: StreamKind, session_id: u64) -> io::Result<MuxStream> {
        open_yamux_stream_with_header(
            &self.open_tx,
            kind,
            session_id,
            StreamPriority::default_for_kind(kind),
        )
        .await
    }
}

/// 在单条客户端连接上运行服务端 `yamux` 驱动循环，为每条入站逻辑流拉起处理任务。
pub async fn serve_connection<T, F, Fut>(io: T, on_stream: F) -> io::Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: FnMut(MuxStream) -> Fut + Send,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (_open_tx, open_rx) = mpsc::channel::<oneshot::Sender<yamux::Result<Stream>>>(1);
    drive_yamux_connection(io, Mode::Server, open_rx, on_stream).await
}

/// 运行支持服务端反向开流（双向）的 `yamux` 服务端连接循环。
pub async fn serve_connection_duplex<T, F, Fut>(io: T, mut on_stream: F) -> io::Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: FnMut(MuxStream, MuxServerHandle) -> Fut + Send,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (open_tx, open_rx) = mpsc::channel::<oneshot::Sender<yamux::Result<Stream>>>(32);
    let server_handle = MuxServerHandle { open_tx };
    drive_yamux_connection(io, Mode::Server, open_rx, move |stream| {
        on_stream(stream, server_handle.clone())
    })
    .await
}
#[cfg(test)]
mod v2_negotiate_tests {
    use super::*;

    #[test]
    fn version_one_is_rejected() {
        assert_eq!(PROTOCOL_VERSION_MIN, 2);
        assert_eq!(PROTOCOL_VERSION_MAX, 2);
        assert_eq!(crate::messages::negotiate_version(1, 1, 2, 2), None);
        assert_eq!(crate::messages::negotiate_version(2, 2, 2, 2), Some(2));
    }

    #[tokio::test]
    async fn separate_control_streams() {
        use crate::messages::{FEATURE_PLUGIN_CATALOG_V1, negotiate_plugins};

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(async move {
            let _ = serve_connection(server_io, |mut stream| async move {
                let mut rbuf = Vec::new();
                let mut wbuf = Vec::new();
                let Ok(Some(_hdr)) = read_frame::<_, StreamHeader>(&mut stream, &mut rbuf).await
                else {
                    return;
                };
                let Ok(Some(hello)) = read_frame::<_, HelloReq>(&mut stream, &mut rbuf).await
                else {
                    return;
                };
                let features = negotiate_plugins(&hello.features, true);
                let resp = HelloResp {
                    accepted: true,
                    chosen_version: 2,
                    server_version: "0.3.2".into(),
                    server_pid: 1,
                    error_message: String::new(),
                    features,
                };
                let _ = write_frame(&mut stream, &resp, &mut wbuf).await;
            })
            .await;
        });

        let client = MuxClient::connect(client_io);
        let (_s1, first) = client
            .open_control_with_features(
                "c1",
                "0.3.2",
                "tok",
                &[FEATURE_PLUGIN_CATALOG_V1.to_string()],
            )
            .await
            .unwrap();
        let (_s2, second) = client
            .open_control_and_hello("c1", "0.3.2", "tok")
            .await
            .unwrap();

        assert_eq!(first.features, ["plugin_catalog_v1"]);
        assert!(second.features.is_empty());
        assert_eq!(first.chosen_version, 2);
        srv.abort();
    }
}
