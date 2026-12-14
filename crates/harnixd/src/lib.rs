//! Harnix 无头服务端核心逻辑：运行目录建锁、令牌鉴权、协议分发与退出清理。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    ControlEnvelope, EndpointKind, ErrorResp, HelloReq, HelloResp, MuxClient, PROTOCOL_VERSION_MAX,
    PROTOCOL_VERSION_MIN, PingReq, PongResp, RUNTIME_INFO_FILENAME, RuntimeInfo, SOCKET_FILENAME,
    ServerInfoReq, ServerInfoResp, StreamHeader, StreamKind, TOKEN_FILENAME, constant_time_eq,
    control_envelope, default_runtime_dir, ensure_secure_dir, negotiate_version, read_frame,
    read_runtime_info, serve_connection, write_frame, write_runtime_info_atomic,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;

#[cfg(not(unix))]
use tokio::net::{TcpListener, TcpStream};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

/// `harnixd` 运行参数。
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub runtime_dir: PathBuf,
    pub exit_with_clients: bool,
}

impl DaemonConfig {
    /// 使用当前平台默认运行目录构造配置。
    pub fn with_default_dir(exit_with_clients: bool) -> io::Result<Self> {
        Ok(Self {
            runtime_dir: default_runtime_dir()?,
            exit_with_clients,
        })
    }
}

struct ServerState {
    token: String,
    started_at: Instant,
    active_clients: AtomicUsize,
    had_client: AtomicBool,
    exit_with_clients: bool,
    exit_notify: Notify,
}

impl ServerState {
    fn on_client_connected(&self) {
        self.active_clients.fetch_add(1, Ordering::SeqCst);
        self.had_client.store(true, Ordering::SeqCst);
    }

    fn on_client_disconnected(&self) {
        let prev = self.active_clients.fetch_sub(1, Ordering::SeqCst);
        if self.exit_with_clients && prev == 1 && self.had_client.load(Ordering::SeqCst) {
            self.exit_notify.notify_waiters();
        }
    }
}

struct RuntimeFilesGuard {
    info_path: PathBuf,
    token_path: PathBuf,
    socket_path: Option<PathBuf>,
}

impl Drop for RuntimeFilesGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.info_path);
        let _ = fs::remove_file(&self.token_path);
        if let Some(sock) = &self.socket_path {
            let _ = fs::remove_file(sock);
        }
    }
}

/// 生成 32 字节（64 位十六进制）随机令牌，并按 `0600` 权限写入文件。
pub fn generate_and_write_token(path: &Path) -> io::Result<String> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|err| io::Error::other(err.to_string()))?;
    let mut hex = String::with_capacity(64);
    for byte in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }

    let tmp_path = path.with_extension("token.tmp");
    fs::write(&tmp_path, format!("{hex}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(hex)
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 启动 `harnixd` 并监听请求，直到收到关闭信号或最后一位客户端断开（开启 `exit_with_clients` 时）。
pub async fn run_daemon(config: DaemonConfig) -> io::Result<()> {
    run_daemon_until(config, None, None).await
}

/// 启动 `harnixd`，可选传入外部就绪通知与关闭信号（便于嵌入测试）。
pub async fn run_daemon_until(
    config: DaemonConfig,
    ready_tx: Option<tokio::sync::oneshot::Sender<RuntimeInfo>>,
    external_shutdown: Option<tokio::sync::oneshot::Receiver<()>>,
) -> io::Result<()> {
    ensure_secure_dir(&config.runtime_dir)?;

    let token_path = config.runtime_dir.join(TOKEN_FILENAME);
    let info_path = config.runtime_dir.join(RUNTIME_INFO_FILENAME);
    let token = generate_and_write_token(&token_path)?;

    let state = Arc::new(ServerState {
        token,
        started_at: Instant::now(),
        active_clients: AtomicUsize::new(0),
        had_client: AtomicBool::new(false),
        exit_with_clients: config.exit_with_clients,
        exit_notify: Notify::new(),
    });

    #[cfg(unix)]
    let (listener, endpoint, endpoint_kind, socket_path) = {
        use std::os::unix::fs::PermissionsExt;
        let sock_path = config.runtime_dir.join(SOCKET_FILENAME);
        if sock_path.exists() {
            let _ = fs::remove_file(&sock_path);
        }
        let listener = UnixListener::bind(&sock_path)?;
        fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;
        let ep = sock_path.to_string_lossy().into_owned();
        (listener, ep, EndpointKind::UnixSocket, Some(sock_path))
    };

    #[cfg(not(unix))]
    let (listener, endpoint, endpoint_kind, socket_path) = {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        (listener, addr.to_string(), EndpointKind::TcpLoopback, None)
    };

    let _cleanup = RuntimeFilesGuard {
        info_path: info_path.clone(),
        token_path: token_path.clone(),
        socket_path,
    };

    let info = RuntimeInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: PROTOCOL_VERSION_MAX,
        pid: std::process::id(),
        endpoint,
        endpoint_kind,
        token_file: token_path.to_string_lossy().into_owned(),
        started_at_ms: current_unix_ms(),
    };
    write_runtime_info_atomic(&info_path, &info)?;
    if let Some(tx) = ready_tx {
        let _ = tx.send(info);
    }

    let mut ext_rx = external_shutdown;
    loop {
        let accept_fut = listener.accept();
        let ctrl_c_fut = tokio::signal::ctrl_c();
        tokio::select! {
            accepted = accept_fut => {
                let (io, _) = accepted?;
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    st.on_client_connected();
                    let _ = handle_transport_connection(io, Arc::clone(&st)).await;
                    st.on_client_disconnected();
                });
            }
            _ = state.exit_notify.notified(), if state.exit_with_clients => {
                break;
            }
            _ = ctrl_c_fut => {
                break;
            }
            _ = async {
                if let Some(rx) = &mut ext_rx {
                    let _ = rx.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                break;
            }
        }
    }

    Ok(())
}

async fn handle_transport_connection<T>(io: T, state: Arc<ServerState>) -> io::Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let authenticated = Arc::new(AtomicBool::new(false));
    serve_connection(io, move |mut stream| {
        let st = Arc::clone(&state);
        let conn_auth = Arc::clone(&authenticated);
        async move {
            let mut rbuf = Vec::with_capacity(256);
            let mut wbuf = Vec::with_capacity(256);

            let header: StreamHeader = match read_frame(&mut stream, &mut rbuf).await {
                Ok(Some(h)) => h,
                _ => return,
            };

            let Ok(kind) = StreamKind::try_from(header.kind) else {
                return;
            };
            if kind != StreamKind::Control {
                // M0 阶段只开放控制流。
                return;
            }

            let hello: HelloReq = match read_frame(&mut stream, &mut rbuf).await {
                Ok(Some(req)) => req,
                _ => return,
            };

            let token_ok = constant_time_eq(hello.token.as_bytes(), st.token.as_bytes());
            let negotiated = negotiate_version(
                hello.min_version,
                hello.max_version,
                PROTOCOL_VERSION_MIN,
                PROTOCOL_VERSION_MAX,
            );

            let resp = match (token_ok, negotiated) {
                (false, _) => HelloResp {
                    accepted: false,
                    chosen_version: 0,
                    server_version: env!("CARGO_PKG_VERSION").to_string(),
                    server_pid: std::process::id(),
                    error_message: "invalid handshake token".to_string(),
                },
                (true, None) => HelloResp {
                    accepted: false,
                    chosen_version: 0,
                    server_version: env!("CARGO_PKG_VERSION").to_string(),
                    server_pid: std::process::id(),
                    error_message: format!(
                        "incompatible protocol version range [{}..={}]",
                        hello.min_version, hello.max_version
                    ),
                },
                (true, Some(chosen)) => HelloResp {
                    accepted: true,
                    chosen_version: chosen,
                    server_version: env!("CARGO_PKG_VERSION").to_string(),
                    server_pid: std::process::id(),
                    error_message: String::new(),
                },
            };

            let accepted = resp.accepted;
            if write_frame(&mut stream, &resp, &mut wbuf).await.is_err() || !accepted {
                return;
            }
            conn_auth.store(true, Ordering::SeqCst);

            while let Ok(Some(env)) = read_frame::<_, ControlEnvelope>(&mut stream, &mut rbuf).await
            {
                let reply_payload = match env.payload {
                    Some(control_envelope::Payload::Ping(PingReq { seq, .. })) => {
                        control_envelope::Payload::Pong(PongResp {
                            seq,
                            server_time_ms: current_unix_ms(),
                        })
                    }
                    Some(control_envelope::Payload::ServerInfoReq(ServerInfoReq {})) => {
                        control_envelope::Payload::ServerInfoResp(ServerInfoResp {
                            version: env!("CARGO_PKG_VERSION").to_string(),
                            protocol_version: PROTOCOL_VERSION_MAX,
                            pid: std::process::id(),
                            os: std::env::consts::OS.to_string(),
                            arch: std::env::consts::ARCH.to_string(),
                            uptime_ms: st.started_at.elapsed().as_millis() as u64,
                        })
                    }
                    Some(control_envelope::Payload::Cancel(_)) => continue,
                    _ => control_envelope::Payload::Error(ErrorResp {
                        code: "UNSUPPORTED_IN_M0".to_string(),
                        message: "payload not supported in M0".to_string(),
                    }),
                };

                let out = ControlEnvelope {
                    id: env.id,
                    payload: Some(reply_payload),
                };
                if write_frame(&mut stream, &out, &mut wbuf).await.is_err() {
                    break;
                }
            }
        }
    })
    .await
}

/// 供 `--health-check` 使用：读取 `runtime_dir` 下的 `harnix.json` 与令牌并完成一次握手+Ping。
pub async fn run_health_check(runtime_dir: &Path) -> io::Result<ServerInfoResp> {
    let info_path = runtime_dir.join(RUNTIME_INFO_FILENAME);
    let info = read_runtime_info(&info_path)?;
    let token = fs::read_to_string(&info.token_file)?.trim().to_string();

    let mux = match info.endpoint_kind {
        EndpointKind::UnixSocket => {
            #[cfg(unix)]
            {
                let stream = UnixStream::connect(&info.endpoint).await?;
                MuxClient::connect(stream)
            }
            #[cfg(not(unix))]
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "unix sockets are not supported on this platform",
                ));
            }
        }
        EndpointKind::TcpLoopback => {
            #[cfg(not(unix))]
            {
                let stream = TcpStream::connect(&info.endpoint).await?;
                MuxClient::connect(stream)
            }
            #[cfg(unix)]
            {
                let stream = tokio::net::TcpStream::connect(&info.endpoint).await?;
                MuxClient::connect(stream)
            }
        }
    };

    let (mut ctrl, _hello) = mux
        .open_control_and_hello("harnixd-health-check", env!("CARGO_PKG_VERSION"), &token)
        .await?;
    let mut wbuf = Vec::with_capacity(64);
    let mut rbuf = Vec::with_capacity(128);

    write_frame(
        &mut ctrl,
        &ControlEnvelope {
            id: 1,
            payload: Some(control_envelope::Payload::Ping(PingReq {
                seq: 1,
                client_time_ms: current_unix_ms(),
            })),
        },
        &mut wbuf,
    )
    .await?;
    let pong: ControlEnvelope = read_frame(&mut ctrl, &mut rbuf)
        .await?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing PongResp"))?;
    match pong.payload {
        Some(control_envelope::Payload::Pong(p)) if p.seq == 1 => {}
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected reply to PingReq",
            ));
        }
    }

    write_frame(
        &mut ctrl,
        &ControlEnvelope {
            id: 2,
            payload: Some(control_envelope::Payload::ServerInfoReq(ServerInfoReq {})),
        },
        &mut wbuf,
    )
    .await?;
    let resp: ControlEnvelope = read_frame(&mut ctrl, &mut rbuf)
        .await?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing ServerInfoResp"))?;
    match resp.payload {
        Some(control_envelope::Payload::ServerInfoResp(server_info)) => Ok(server_info),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected reply to ServerInfoReq",
        )),
    }
}
