//! 桌面端与 `harnixd` 通信客户端：建锁防并发拉起、握手鉴权以及 Ping/ServerInfo 收发。

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    ControlEnvelope, EndpointKind, HelloResp, LOCK_FILENAME, MuxClient, MuxStream, PingReq,
    RUNTIME_INFO_FILENAME, RuntimeInfo, ServerInfoReq, ServerInfoResp, control_envelope,
    ensure_secure_dir, read_frame, read_runtime_info, write_frame,
};
use tokio::time::sleep;

const CONNECT_RETRY_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(30);

/// 供 UI 渲染消费的连接快照，不包含底层传输或协议类型。
#[derive(Debug, Clone)]
pub struct ConnectionSnapshot {
    pub connecting: bool,
    pub connected: bool,
    pub status_label: String,
    pub endpoint_label: String,
    pub server_pid: Option<u32>,
    pub server_version: String,
    pub protocol_version: u32,
    pub os_arch: String,
    pub uptime_ms: u64,
    pub last_ping_seq: u64,
    pub last_ping_rtt_ms: Option<f64>,
    pub frame_logs: Vec<String>,
}

impl Default for ConnectionSnapshot {
    fn default() -> Self {
        Self {
            connecting: true,
            connected: false,
            status_label: "正在连接 harnixd…".to_string(),
            endpoint_label: "local · 初始化".to_string(),
            server_pid: None,
            server_version: "-".to_string(),
            protocol_version: 0,
            os_arch: "-".to_string(),
            uptime_ms: 0,
            last_ping_seq: 0,
            last_ping_rtt_ms: None,
            frame_logs: vec!["等待建立控制通道…".to_string()],
        }
    }
}

impl ConnectionSnapshot {
    fn push_log(&mut self, line: String) {
        self.frame_logs.push(line);
        if self.frame_logs.len() > 24 {
            let drain = self.frame_logs.len() - 24;
            self.frame_logs.drain(0..drain);
        }
    }
}

enum ClientCommand {
    Ping,
    Shutdown,
}

/// 后台网络线程句柄，用于 GUI 非阻塞发送控制请求和接收状态快照。
pub struct DaemonClientHandle {
    cmd_tx: mpsc::Sender<ClientCommand>,
    snap_rx: mpsc::Receiver<ConnectionSnapshot>,
}

impl DaemonClientHandle {
    /// 启动后台 Tokio 线程并开始连接（必要时自动拉起）`harnixd`。
    pub fn start(runtime_dir: PathBuf, server_bin: Option<PathBuf>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<ClientCommand>();
        let (snap_tx, snap_rx) = mpsc::channel::<ConnectionSnapshot>();

        thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            else {
                let snap = ConnectionSnapshot {
                    connecting: false,
                    status_label: "创建异步运行时失败".to_string(),
                    ..ConnectionSnapshot::default()
                };
                let _ = snap_tx.send(snap);
                return;
            };

            rt.block_on(async move {
                run_client_loop(runtime_dir, server_bin, cmd_rx, snap_tx).await;
            });
        });

        Self { cmd_tx, snap_rx }
    }

    /// 触发一次异步 `Ping` + `ServerInfo` 探测。
    pub fn request_ping(&self) {
        let _ = self.cmd_tx.send(ClientCommand::Ping);
    }

    /// 取出后台推送的最新状态快照（非阻塞）。
    pub fn drain_latest(&self) -> Option<ConnectionSnapshot> {
        let mut latest = None;
        while let Ok(snap) = self.snap_rx.try_recv() {
            latest = Some(snap);
        }
        latest
    }
}

impl Drop for DaemonClientHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(ClientCommand::Shutdown);
    }
}

async fn run_client_loop(
    runtime_dir: PathBuf,
    server_bin: Option<PathBuf>,
    cmd_rx: mpsc::Receiver<ClientCommand>,
    snap_tx: mpsc::Sender<ConnectionSnapshot>,
) {
    let mut snapshot = ConnectionSnapshot::default();
    let _ = snap_tx.send(snapshot.clone());

    let (_mux, mut ctrl, info, hello) =
        match connect_or_spawn(&runtime_dir, server_bin.as_deref()).await {
            Ok(res) => res,
            Err(err) => {
                snapshot.connecting = false;
                snapshot.connected = false;
                snapshot.status_label = format!("连接失败: {err}");
                snapshot.push_log(format!("握手失败: {err}"));
                let _ = snap_tx.send(snapshot);
                return;
            }
        };

    snapshot.connecting = false;
    snapshot.connected = true;
    snapshot.status_label = "已连接 harnixd".to_string();
    snapshot.endpoint_label = match info.endpoint_kind {
        EndpointKind::UnixSocket => "local · UDS 0600".to_string(),
        EndpointKind::TcpLoopback => format!("local · {}", info.endpoint),
    };
    snapshot.server_pid = Some(hello.server_pid);
    snapshot.server_version = hello.server_version.clone();
    snapshot.protocol_version = hello.chosen_version;
    snapshot.push_log(format!(
        "Hello v{} 握手通过 (pid={})",
        hello.chosen_version, hello.server_pid
    ));

    let mut next_id = 1u64;
    let mut ping_seq = 0u64;
    if let Err(err) =
        execute_ping_and_info(&mut ctrl, &mut next_id, &mut ping_seq, &mut snapshot).await
    {
        snapshot.connected = false;
        snapshot.status_label = format!("首帧探测失败: {err}");
        snapshot.push_log(format!("探测错误: {err}"));
    }
    let _ = snap_tx.send(snapshot.clone());

    loop {
        match cmd_rx.try_recv() {
            Ok(ClientCommand::Ping) => {
                if let Err(err) =
                    execute_ping_and_info(&mut ctrl, &mut next_id, &mut ping_seq, &mut snapshot)
                        .await
                {
                    snapshot.connected = false;
                    snapshot.status_label = format!("连接已断开: {err}");
                    snapshot.push_log(format!("Ping 失败: {err}"));
                }
                let _ = snap_tx.send(snapshot.clone());
            }
            Ok(ClientCommand::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {
                sleep(Duration::from_millis(25)).await;
            }
        }
    }
}

/// 无界面 CLI 验证入口：连接或拉起 `harnixd`，完成 Hello + Ping + ServerInfo 并返回快照。
pub fn check_connect_blocking(
    runtime_dir: &Path,
    server_bin: Option<&Path>,
) -> io::Result<ConnectionSnapshot> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let (_mux, mut ctrl, info, hello) = connect_or_spawn(runtime_dir, server_bin).await?;
        let mut snapshot = ConnectionSnapshot {
            connecting: false,
            connected: true,
            status_label: "已连接 harnixd".to_string(),
            endpoint_label: match info.endpoint_kind {
                EndpointKind::UnixSocket => "local · UDS 0600".to_string(),
                EndpointKind::TcpLoopback => format!("local · {}", info.endpoint),
            },
            server_pid: Some(hello.server_pid),
            server_version: hello.server_version,
            protocol_version: hello.chosen_version,
            ..ConnectionSnapshot::default()
        };
        let mut next_id = 1u64;
        let mut ping_seq = 0u64;
        execute_ping_and_info(&mut ctrl, &mut next_id, &mut ping_seq, &mut snapshot).await?;
        Ok(snapshot)
    })
}

async fn execute_ping_and_info(
    ctrl: &mut MuxStream,
    next_id: &mut u64,
    ping_seq: &mut u64,
    snapshot: &mut ConnectionSnapshot,
) -> io::Result<()> {
    let mut wbuf = Vec::with_capacity(64);
    let mut rbuf = Vec::with_capacity(128);

    *ping_seq += 1;
    let seq = *ping_seq;
    let req_id = *next_id;
    *next_id += 1;

    let t0 = Instant::now();
    write_frame(
        ctrl,
        &ControlEnvelope {
            id: req_id,
            payload: Some(control_envelope::Payload::Ping(PingReq {
                seq,
                client_time_ms: current_unix_ms(),
            })),
        },
        &mut wbuf,
    )
    .await?;

    let pong_env: ControlEnvelope = read_frame(ctrl, &mut rbuf)
        .await?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing PongResp"))?;
    let rtt_ms = t0.elapsed().as_secs_f64() * 1000.0;
    match pong_env.payload {
        Some(control_envelope::Payload::Pong(pong)) if pong.seq == seq => {
            snapshot.last_ping_seq = seq;
            snapshot.last_ping_rtt_ms = Some(rtt_ms);
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected pong payload: {other:?}"),
            ));
        }
    }

    let info_id = *next_id;
    *next_id += 1;
    write_frame(
        ctrl,
        &ControlEnvelope {
            id: info_id,
            payload: Some(control_envelope::Payload::ServerInfoReq(ServerInfoReq {})),
        },
        &mut wbuf,
    )
    .await?;
    let info_env: ControlEnvelope = read_frame(ctrl, &mut rbuf)
        .await?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing ServerInfoResp"))?;
    if let Some(control_envelope::Payload::ServerInfoResp(ServerInfoResp {
        version,
        protocol_version,
        pid,
        os,
        arch,
        uptime_ms,
    })) = info_env.payload
    {
        snapshot.server_version = version;
        snapshot.protocol_version = protocol_version;
        snapshot.server_pid = Some(pid);
        snapshot.os_arch = format!("{os}/{arch}");
        snapshot.uptime_ms = uptime_ms;
        snapshot.push_log(format!(
            "Ping #{seq} -> Pong {rtt_ms:.2}ms | uptime={uptime_ms}ms"
        ));
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected ServerInfoResp payload",
        ))
    }
}

struct LockFileGuard {
    path: PathBuf,
}

impl Drop for LockFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn connect_or_spawn(
    runtime_dir: &Path,
    server_bin: Option<&Path>,
) -> io::Result<(MuxClient, MuxStream, RuntimeInfo, HelloResp)> {
    if let Ok(connected) = try_connect_existing(runtime_dir).await {
        return Ok(connected);
    }

    ensure_secure_dir(runtime_dir)?;
    let lock_path = runtime_dir.join(LOCK_FILENAME);
    let deadline = Instant::now() + CONNECT_RETRY_TIMEOUT;

    let _lock = loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(_) => break LockFileGuard { path: lock_path },
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if let Ok(connected) = try_connect_existing(runtime_dir).await {
                    return Ok(connected);
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "waiting for harnixd startup lock timed out",
                    ));
                }
                sleep(POLL_INTERVAL).await;
            }
            Err(err) => return Err(err),
        }
    };

    if let Ok(connected) = try_connect_existing(runtime_dir).await {
        return Ok(connected);
    }

    let daemon_path = resolve_server_binary(server_bin)?;
    let mut cmd = Command::new(&daemon_path);
    cmd.arg("--runtime-dir")
        .arg(runtime_dir)
        .arg("--exit-with-clients")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("failed to spawn {}: {err}", daemon_path.display()),
        )
    })?;

    loop {
        if let Ok(connected) = try_connect_existing(runtime_dir).await {
            return Ok(connected);
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "harnixd exited prematurely during startup with status {status}"
            )));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for harnixd socket readiness",
            ));
        }
        sleep(POLL_INTERVAL).await;
    }
}

async fn try_connect_existing(
    runtime_dir: &Path,
) -> io::Result<(MuxClient, MuxStream, RuntimeInfo, HelloResp)> {
    let info_path = runtime_dir.join(RUNTIME_INFO_FILENAME);
    let info = read_runtime_info(&info_path)?;
    let token = fs::read_to_string(&info.token_file)?.trim().to_string();

    let mux = match info.endpoint_kind {
        EndpointKind::UnixSocket => {
            #[cfg(unix)]
            {
                let stream = tokio::net::UnixStream::connect(&info.endpoint).await?;
                MuxClient::connect(stream)
            }
            #[cfg(not(unix))]
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "unix socket unsupported",
                ));
            }
        }
        EndpointKind::TcpLoopback => {
            let stream = tokio::net::TcpStream::connect(&info.endpoint).await?;
            MuxClient::connect(stream)
        }
    };

    let (ctrl, hello) = mux
        .open_control_and_hello("harnix-desktop", env!("CARGO_PKG_VERSION"), &token)
        .await?;
    Ok((mux, ctrl, info, hello))
}

fn resolve_server_binary(override_path: Option<&Path>) -> io::Result<PathBuf> {
    if let Some(path) = override_path {
        return Ok(path.to_path_buf());
    }
    let exe = std::env::current_exe()?;
    let parent = exe.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "desktop binary has no parent dir")
    })?;
    let bin_name = if cfg!(windows) {
        "harnixd.exe"
    } else {
        "harnixd"
    };
    let candidate = parent.join(bin_name);
    if candidate.exists() {
        return Ok(candidate);
    }
    Ok(PathBuf::from(bin_name))
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
