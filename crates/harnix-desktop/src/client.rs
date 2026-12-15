//! 桌面端与 `harnixd` 通信客户端：建锁防并发拉起、握手鉴权、控制面 RPC 与持久化 PTY 流复用。

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    ConfigInspectReq, ConfigInspectResp, ControlEnvelope, EndpointKind, GitActionReq,
    GitActionResp, GitDiffReq, GitDiffResp, GitStatusReq, GitStatusResp, HelloResp, LOCK_FILENAME,
    LspDocSyncReq, LspDocSyncResp, LspEnsureReq, LspEnsureResp, LspQueryReq, LspQueryResp,
    MuxClient, MuxStream, PingReq, PtyFrame, PtyKillReq, PtyListReq, PtyListResp, PtyOpenReq,
    PtyOpenResp, PtyResize, RUNTIME_INFO_FILENAME, RuntimeInfo, SearchReq, SearchResp,
    ServerInfoReq, ServerInfoResp, StreamKind, control_envelope, ensure_secure_dir, pty_frame,
    read_frame, read_runtime_info, write_frame,
};
use tokio::sync::mpsc as tokio_mpsc;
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

/// 异步推送到 UI 的 M2 后端结果事件。
#[derive(Debug, Clone)]
pub enum ClientEvent {
    SearchResult(SearchResp),
    GitStatus(GitStatusResp),
    GitDiff(GitDiffResp),
    GitAction(GitActionResp),
    LspEnsured(LspEnsureResp),
    LspSynced(LspDocSyncResp),
    LspQuery { kind: String, resp: LspQueryResp },
    ConfigInspected(ConfigInspectResp),
    PtyOpened(PtyOpenResp),
    PtyOutput { session_id: u64, bytes: Vec<u8> },
    PtyExited { session_id: u64, code: i32 },
    PtyDetached { session_id: u64 },
    PtyList(PtyListResp),
    BackendError(String),
}

enum ClientCommand {
    Ping,
    Search(SearchReq),
    GitStatus(GitStatusReq),
    GitDiff(GitDiffReq),
    GitAction(GitActionReq),
    LspEnsure(LspEnsureReq),
    LspDocSync(LspDocSyncReq),
    LspQuery(LspQueryReq),
    ConfigInspect(ConfigInspectReq),
    PtyOpen(PtyOpenReq),
    PtyInput(Vec<u8>),
    PtyResize(u32, u32),
    PtyDetach,
    PtyList(PtyListReq),
    PtyKill(u64),
    Shutdown,
}

enum PtyStreamCommand {
    Input(Vec<u8>),
    Resize(u32, u32),
    Detach,
}

/// 后台网络线程句柄，用于 GUI 非阻塞发送控制请求和接收状态快照与 M2 后端事件。
pub struct DaemonClientHandle {
    cmd_tx: tokio_mpsc::UnboundedSender<ClientCommand>,
    snap_rx: mpsc::Receiver<ConnectionSnapshot>,
    ev_rx: mpsc::Receiver<ClientEvent>,
}

impl DaemonClientHandle {
    /// 启动后台 Tokio 线程并开始连接（必要时自动拉起）`harnixd`。
    pub fn start(runtime_dir: PathBuf, server_bin: Option<PathBuf>) -> Self {
        let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel::<ClientCommand>();
        let (snap_tx, snap_rx) = mpsc::channel::<ConnectionSnapshot>();
        let (ev_tx, ev_rx) = mpsc::channel::<ClientEvent>();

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
                run_client_loop(runtime_dir, server_bin, cmd_rx, snap_tx, ev_tx).await;
            });
        });

        Self {
            cmd_tx,
            snap_rx,
            ev_rx,
        }
    }

    pub fn request_ping(&self) {
        let _ = self.cmd_tx.send(ClientCommand::Ping);
    }

    pub fn request_search(&self, req: SearchReq) {
        let _ = self.cmd_tx.send(ClientCommand::Search(req));
    }

    pub fn request_git_status(&self, workspace_root: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::GitStatus(GitStatusReq { workspace_root }));
    }

    pub fn request_git_diff(&self, workspace_root: String, path: String, staged: bool) {
        let _ = self.cmd_tx.send(ClientCommand::GitDiff(GitDiffReq {
            workspace_root,
            path,
            staged,
        }));
    }

    pub fn request_git_action(&self, req: GitActionReq) {
        let _ = self.cmd_tx.send(ClientCommand::GitAction(req));
    }

    pub fn request_lsp_ensure(&self, workspace_root: String, language: String) {
        let _ = self.cmd_tx.send(ClientCommand::LspEnsure(LspEnsureReq {
            workspace_root,
            language,
        }));
    }

    pub fn request_lsp_doc_sync(&self, req: LspDocSyncReq) {
        let _ = self.cmd_tx.send(ClientCommand::LspDocSync(req));
    }

    pub fn request_lsp_query(&self, req: LspQueryReq) {
        let _ = self.cmd_tx.send(ClientCommand::LspQuery(req));
    }

    pub fn request_config_inspect(&self, req: ConfigInspectReq) {
        let _ = self.cmd_tx.send(ClientCommand::ConfigInspect(req));
    }

    pub fn pty_open(&self, req: PtyOpenReq) {
        let _ = self.cmd_tx.send(ClientCommand::PtyOpen(req));
    }

    pub fn pty_send_input(&self, bytes: Vec<u8>) {
        let _ = self.cmd_tx.send(ClientCommand::PtyInput(bytes));
    }

    pub fn pty_resize(&self, cols: u32, rows: u32) {
        let _ = self.cmd_tx.send(ClientCommand::PtyResize(cols, rows));
    }

    pub fn pty_detach(&self) {
        let _ = self.cmd_tx.send(ClientCommand::PtyDetach);
    }

    pub fn pty_list(&self, workspace_root: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::PtyList(PtyListReq { workspace_root }));
    }

    pub fn pty_kill(&self, session_id: u64) {
        let _ = self.cmd_tx.send(ClientCommand::PtyKill(session_id));
    }

    /// 取出后台推送的最新状态快照（非阻塞）。
    pub fn drain_latest(&self) -> Option<ConnectionSnapshot> {
        let mut latest = None;
        while let Ok(snap) = self.snap_rx.try_recv() {
            latest = Some(snap);
        }
        latest
    }

    /// 取出全部待处理的 M2 后端结果事件（非阻塞）。
    pub fn drain_events(&self) -> Vec<ClientEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.ev_rx.try_recv() {
            out.push(ev);
        }
        out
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
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<ClientCommand>,
    snap_tx: mpsc::Sender<ConnectionSnapshot>,
    ev_tx: mpsc::Sender<ClientEvent>,
) {
    let mut snapshot = ConnectionSnapshot::default();
    let _ = snap_tx.send(snapshot.clone());

    let (mux, mut ctrl, info, hello) =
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

    let mut active_pty: Option<(u64, tokio_mpsc::UnboundedSender<PtyStreamCommand>)> = None;

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            ClientCommand::Shutdown => {
                if let Some((_, tx)) = active_pty.take() {
                    let _ = tx.send(PtyStreamCommand::Detach);
                }
                break;
            }
            ClientCommand::Ping => {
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
            ClientCommand::Search(req) => {
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::SearchReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::SearchResp(r)) => {
                        let _ = ev_tx.send(ClientEvent::SearchResult(r));
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "Search", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::GitStatus(req) => {
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::GitStatusReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::GitStatusResp(r)) => {
                        let _ = ev_tx.send(ClientEvent::GitStatus(r));
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "GitStatus", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::GitDiff(req) => {
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::GitDiffReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::GitDiffResp(r)) => {
                        let _ = ev_tx.send(ClientEvent::GitDiff(r));
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "GitDiff", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::GitAction(req) => {
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::GitActionReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::GitActionResp(r)) => {
                        let _ = ev_tx.send(ClientEvent::GitAction(r));
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "GitAction", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::LspEnsure(req) => {
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::LspEnsureReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::LspEnsureResp(r)) => {
                        let _ = ev_tx.send(ClientEvent::LspEnsured(r));
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "LspEnsure", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::LspDocSync(req) => {
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::LspDocSyncReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::LspDocSyncResp(r)) => {
                        let _ = ev_tx.send(ClientEvent::LspSynced(r));
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "LspDocSync", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::LspQuery(req) => {
                let kind = req.kind.clone();
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::LspQueryReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::LspQueryResp(resp)) => {
                        let _ = ev_tx.send(ClientEvent::LspQuery { kind, resp });
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "LspQuery", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::ConfigInspect(req) => {
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::ConfigInspectReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::ConfigInspectResp(r)) => {
                        let _ = ev_tx.send(ClientEvent::ConfigInspected(r));
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "ConfigInspect", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::PtyList(req) => {
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::PtyListReq(req),
                )
                .await
                {
                    Ok(control_envelope::Payload::PtyListResp(r)) => {
                        let _ = ev_tx.send(ClientEvent::PtyList(r));
                    }
                    Ok(other) => emit_unexpected_reply(&ev_tx, "PtyList", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::PtyKill(session_id) => {
                if let Some((cur_id, _)) = &active_pty
                    && *cur_id == session_id
                {
                    active_pty = None;
                }
                match send_control_rpc(
                    &mut ctrl,
                    &mut next_id,
                    control_envelope::Payload::PtyKillReq(PtyKillReq { session_id }),
                )
                .await
                {
                    Ok(control_envelope::Payload::PtyKillResp(_)) => {}
                    Ok(other) => emit_unexpected_reply(&ev_tx, "PtyKill", other),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::PtyOpen(req) => {
                if let Some((_, prev_tx)) = active_pty.take() {
                    let _ = prev_tx.send(PtyStreamCommand::Detach);
                }
                match spawn_pty_stream_task(&mux, req, ev_tx.clone()).await {
                    Ok((sid, pty_tx)) => active_pty = Some((sid, pty_tx)),
                    Err(e) => {
                        let _ = ev_tx.send(ClientEvent::BackendError(e));
                    }
                }
            }
            ClientCommand::PtyInput(bytes) => {
                if let Some((_, pty_tx)) = &active_pty {
                    let _ = pty_tx.send(PtyStreamCommand::Input(bytes));
                }
            }
            ClientCommand::PtyResize(cols, rows) => {
                if let Some((_, pty_tx)) = &active_pty {
                    let _ = pty_tx.send(PtyStreamCommand::Resize(cols, rows));
                }
            }
            ClientCommand::PtyDetach => {
                if let Some((sid, pty_tx)) = active_pty.take() {
                    let _ = pty_tx.send(PtyStreamCommand::Detach);
                    let _ = ev_tx.send(ClientEvent::PtyDetached { session_id: sid });
                }
            }
        }
    }
}

async fn spawn_pty_stream_task(
    mux: &MuxClient,
    req: PtyOpenReq,
    ev_tx: mpsc::Sender<ClientEvent>,
) -> Result<(u64, tokio_mpsc::UnboundedSender<PtyStreamCommand>), String> {
    let mut stream = mux
        .open_stream(StreamKind::Pty, req.session_id)
        .await
        .map_err(|e| format!("打开 yamux PTY 流失败: {e}"))?;
    let mut wbuf = Vec::with_capacity(256);
    let mut rbuf = Vec::with_capacity(1024);
    write_frame(&mut stream, &req, &mut wbuf)
        .await
        .map_err(|e| format!("发送 PtyOpenReq 失败: {e}"))?;
    let resp: PtyOpenResp = read_frame(&mut stream, &mut rbuf)
        .await
        .map_err(|e| format!("读取 PtyOpenResp 失败: {e}"))?
        .ok_or_else(|| "PTY 服务端关闭了建连响应".to_string())?;

    if !resp.accepted {
        return Err(resp.error_message);
    }

    let session_id = resp.session_id;
    let _ = ev_tx.send(ClientEvent::PtyOpened(resp));

    let (pty_tx, mut pty_rx) = tokio_mpsc::unbounded_channel::<PtyStreamCommand>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                cmd = pty_rx.recv() => {
                    match cmd {
                        Some(PtyStreamCommand::Input(data)) => {
                            let frame = PtyFrame { payload: Some(pty_frame::Payload::Input(data)) };
                            if write_frame(&mut stream, &frame, &mut wbuf).await.is_err() {
                                break;
                            }
                        }
                        Some(PtyStreamCommand::Resize(cols, rows)) => {
                            let frame = PtyFrame { payload: Some(pty_frame::Payload::Resize(PtyResize { cols, rows })) };
                            if write_frame(&mut stream, &frame, &mut wbuf).await.is_err() {
                                break;
                            }
                        }
                        Some(PtyStreamCommand::Detach) | None => {
                            let frame = PtyFrame { payload: Some(pty_frame::Payload::Detach(true)) };
                            let _ = write_frame(&mut stream, &frame, &mut wbuf).await;
                            break;
                        }
                    }
                }
                inbound = read_frame::<_, PtyFrame>(&mut stream, &mut rbuf) => {
                    match inbound {
                        Ok(Some(PtyFrame { payload: Some(pty_frame::Payload::Output(bytes)) })) => {
                            let _ = ev_tx.send(ClientEvent::PtyOutput { session_id, bytes });
                        }
                        Ok(Some(PtyFrame { payload: Some(pty_frame::Payload::Exit(code)) })) => {
                            let _ = ev_tx.send(ClientEvent::PtyExited { session_id, code });
                            break;
                        }
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        }
    });

    Ok((session_id, pty_tx))
}

async fn send_control_rpc(
    ctrl: &mut MuxStream,
    next_id: &mut u64,
    payload: control_envelope::Payload,
) -> Result<control_envelope::Payload, String> {
    let req_id = *next_id;
    *next_id += 1;
    let mut wbuf = Vec::with_capacity(512);
    let mut rbuf = Vec::with_capacity(512);

    write_frame(
        ctrl,
        &ControlEnvelope {
            id: req_id,
            payload: Some(payload),
        },
        &mut wbuf,
    )
    .await
    .map_err(|e| format!("发送控制请求失败: {e}"))?;

    let env: ControlEnvelope = read_frame(ctrl, &mut rbuf)
        .await
        .map_err(|e| format!("读取控制响应失败: {e}"))?
        .ok_or_else(|| "控制通道已关闭".to_string())?;
    match env.payload {
        Some(control_envelope::Payload::Error(err)) => {
            Err(format!("{}: {}", err.code, err.message))
        }
        Some(other) => Ok(other),
        None => Err("服务端返回空信封载荷".to_string()),
    }
}

fn emit_unexpected_reply(
    ev_tx: &mpsc::Sender<ClientEvent>,
    op: &str,
    other: control_envelope::Payload,
) {
    let _ = ev_tx.send(ClientEvent::BackendError(format!(
        "{op} 收到非预期响应: {other:?}"
    )));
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
