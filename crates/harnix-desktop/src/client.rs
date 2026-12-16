//! 桌面端与 `harnixd` 通信客户端：本地建锁拉起、系统 SSH 单隧道建连、心跳重连与流多路复用控制。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    AgentAuditExportReq, AgentAuditExportResp, AgentAuditVerifyReq, AgentAuditVerifyResp,
    AgentCancelReq, AgentCancelResp, AgentEventsSubReq, AgentGrantDecisionReq,
    AgentGrantDecisionResp, AgentMcpDeleteReq, AgentMcpDeleteResp, AgentMcpListReq,
    AgentMcpListResp, AgentMcpTrustReq, AgentMcpTrustResp, AgentMcpUpsertReq, AgentMcpUpsertResp,
    AgentPatchDecisionReq, AgentPatchDecisionResp, AgentProvenanceReq, AgentProvenanceResp,
    AgentProviderConfigReq, AgentProviderConfigResp, AgentRollbackReq, AgentRollbackResp,
    AgentRunReq, AgentRunResp, AgentSessionBranchReq, AgentSessionBranchResp,
    AgentSessionCompactReq, AgentSessionCompactResp, AgentSessionDeleteReq, AgentSessionDeleteResp,
    AgentSessionGetReq, AgentSessionGetResp, AgentSessionListReq, AgentSessionListResp,
    AgentSessionSearchReq, AgentSessionSearchResp, AgentSessionTurnReq, AgentSessionTurnResp,
    AgentStatusReq, AgentStatusResp, AgentStreamEvent, ConfigInspectReq, ConfigInspectResp,
    ControlEnvelope, EndpointKind, EventPollReq, EventPollResp, FsEntry, FsListReq, FsReadReq,
    FsReadResp, FsWriteReq, FsWriteResp, GitActionReq, GitActionResp, GitDiffReq, GitDiffResp,
    GitStatusReq, GitStatusResp, HelloResp, LOCK_FILENAME, LspDocSyncReq, LspDocSyncResp,
    LspEnsureReq, LspEnsureResp, LspQueryReq, LspQueryResp, MuxClient, MuxStream, PingReq,
    PortForwardReq, PortForwardResp, PtyFrame, PtyKillReq, PtyListReq, PtyListResp, PtyOpenReq,
    PtyOpenResp, PtyResize, RUNTIME_INFO_FILENAME, RuntimeInfo, SearchReq, SearchResp,
    ServerInfoReq, ServerInfoResp, StreamKind, control_envelope, ensure_secure_dir, pty_frame,
    read_frame, read_runtime_info, write_frame,
};
use tokio::sync::mpsc as tokio_mpsc;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use crate::remote::{
    RemoteErrorKind, RemoteTarget, SshTunnelGuard, connect_remote_harnixd, download_file_stream,
    handle_reverse_port_forward_stream, start_local_port_forward, upload_file_stream,
};
use crate::sftp::{sftp_download_atomic, sftp_list_dir, sftp_upload_atomic};

const CONNECT_RETRY_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(30);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// 供 UI 渲染消费的连接快照，不包含底层传输或协议类型。
#[derive(Debug, Clone)]
pub struct ConnectionSnapshot {
    pub connecting: bool,
    pub reconnecting: bool,
    pub connected: bool,
    pub is_remote: bool,
    pub sftp_only: bool,
    pub remote_host: String,
    pub status_label: String,
    pub endpoint_label: String,
    pub last_stage_error: String,
    pub server_pid: Option<u32>,
    pub server_version: String,
    pub protocol_version: u32,
    pub os_arch: String,
    pub uptime_ms: u64,
    pub connect_ms: Option<f64>,
    pub last_ping_seq: u64,
    pub last_ping_rtt_ms: Option<f64>,
    pub event_cursor: u64,
    pub frame_logs: Vec<String>,
}

impl Default for ConnectionSnapshot {
    fn default() -> Self {
        Self {
            connecting: true,
            reconnecting: false,
            connected: false,
            is_remote: false,
            sftp_only: false,
            remote_host: String::new(),
            status_label: "正在连接 harnixd…".to_string(),
            endpoint_label: "local · 初始化".to_string(),
            last_stage_error: String::new(),
            server_pid: None,
            server_version: "-".to_string(),
            protocol_version: 0,
            os_arch: "-".to_string(),
            uptime_ms: 0,
            connect_ms: None,
            last_ping_seq: 0,
            last_ping_rtt_ms: None,
            event_cursor: 0,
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

/// 异步推送到 UI 的 M2/M3 后端结果事件。
#[derive(Debug, Clone)]
pub enum ClientEvent {
    SearchResult(SearchResp),
    GitStatus(GitStatusResp),
    GitDiff(GitDiffResp),
    GitAction(GitActionResp),
    LspEnsured(LspEnsureResp),
    LspSynced(LspDocSyncResp),
    LspQuery {
        kind: String,
        resp: LspQueryResp,
    },
    ConfigInspected(ConfigInspectResp),
    PtyOpened(PtyOpenResp),
    PtyOutput {
        session_id: u64,
        bytes: Vec<u8>,
    },
    PtyExited {
        session_id: u64,
        code: i32,
    },
    PtyDetached {
        session_id: u64,
    },
    PtyList(PtyListResp),
    FsListed {
        rel_path: String,
        entries: Vec<FsEntry>,
        via_sftp: bool,
    },
    FsRead {
        rel_path: String,
        resp: FsReadResp,
    },
    FsWritten {
        rel_path: String,
        resp: FsWriteResp,
    },
    TransferCompleted {
        direction: String,
        rel_path: String,
        bytes: u64,
        sha256: String,
        message: String,
    },
    PortForwards(PortForwardResp),
    EventsPolled(EventPollResp),
    AgentStream(AgentStreamEvent),
    AgentRunCompleted(AgentRunResp),
    AgentCancelled(AgentCancelResp),
    AgentPatchDecided(AgentPatchDecisionResp),
    AgentGrantDecided(AgentGrantDecisionResp),
    AgentStatus(AgentStatusResp),
    AgentAuditVerified(AgentAuditVerifyResp),
    AgentAuditExported(AgentAuditExportResp),
    AgentProvenance(AgentProvenanceResp),
    AgentRolledBack(AgentRollbackResp),
    AgentSessionList(AgentSessionListResp),
    AgentSessionLoaded(AgentSessionGetResp),
    AgentSessionTurnStarted(AgentSessionTurnResp),
    AgentProviderConfig(AgentProviderConfigResp),
    AgentSessionDeleted(AgentSessionDeleteResp),
    AgentMcpList(AgentMcpListResp),
    AgentMcpUpserted(AgentMcpUpsertResp),
    AgentMcpTrusted(AgentMcpTrustResp),
    AgentMcpDeleted(AgentMcpDeleteResp),
    AgentSessionCompacted(AgentSessionCompactResp),
    AgentSessionSearchResult(AgentSessionSearchResp),
    AgentSessionBranched(AgentSessionBranchResp),
    BackendError(String),
}

enum ClientCommand {
    Ping,
    ConnectRemote(RemoteTarget),
    SwitchLocal,
    Reconnect,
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
    FsList(FsListReq),
    FsRead(FsReadReq),
    FsWrite(FsWriteReq),
    TransferUpload {
        local_path: PathBuf,
        workspace_root: String,
        rel_path: String,
    },
    TransferDownload {
        workspace_root: String,
        rel_path: String,
        local_dest: PathBuf,
    },
    PortForward(PortForwardReq),
    EventPoll(u64),
    AgentSubscribeEvents(String),
    AgentRun(AgentRunReq),
    AgentCancel(AgentCancelReq),
    AgentPatchDecision(AgentPatchDecisionReq),
    AgentGrantDecision(AgentGrantDecisionReq),
    AgentStatus(AgentStatusReq),
    AgentAuditVerify(AgentAuditVerifyReq),
    AgentAuditExport(AgentAuditExportReq),
    AgentProvenance(AgentProvenanceReq),
    AgentRollback(AgentRollbackReq),
    AgentSessionList(AgentSessionListReq),
    AgentSessionGet(AgentSessionGetReq),
    AgentSessionTurn(AgentSessionTurnReq),
    AgentProviderConfig(AgentProviderConfigReq),
    AgentSessionDelete(AgentSessionDeleteReq),
    AgentMcpList(AgentMcpListReq),
    AgentMcpUpsert(AgentMcpUpsertReq),
    AgentMcpTrust(AgentMcpTrustReq),
    AgentMcpDelete(AgentMcpDeleteReq),
    AgentSessionCompact(AgentSessionCompactReq),
    AgentSessionSearch(AgentSessionSearchReq),
    AgentSessionBranch(AgentSessionBranchReq),
    SftpList {
        target: RemoteTarget,
        remote_dir: String,
    },
    SftpUpload {
        target: RemoteTarget,
        local_path: PathBuf,
        remote_dest: String,
    },
    SftpDownload {
        target: RemoteTarget,
        remote_path: String,
        local_dest: PathBuf,
    },
    Shutdown,
}

enum PtyStreamCommand {
    Input(Vec<u8>),
    Resize(u32, u32),
    Detach,
}

struct ActiveConn {
    mux: MuxClient,
    ctrl: MuxStream,
    tunnel: Option<SshTunnelGuard>,
    is_remote: bool,
    local_forwards: HashMap<String, JoinHandle<()>>,
}

impl ActiveConn {
    fn shutdown_forwards(&mut self) {
        for (_, h) in self.local_forwards.drain() {
            h.abort();
        }
    }
}

/// 后台网络线程句柄，用于 GUI 非阻塞发送控制请求和接收状态快照与 M2/M3 后端事件。
pub struct DaemonClientHandle {
    cmd_tx: tokio_mpsc::UnboundedSender<ClientCommand>,
    snap_rx: mpsc::Receiver<ConnectionSnapshot>,
    ev_rx: mpsc::Receiver<ClientEvent>,
}

impl DaemonClientHandle {
    /// 启动后台 Tokio 线程并连接（必要时自动拉起）本机 `harnixd`。
    pub fn start(runtime_dir: PathBuf, server_bin: Option<PathBuf>) -> Self {
        Self::start_with_mode(runtime_dir, server_bin, None)
    }

    /// 启动后台 Tokio 线程并直接通过系统 `ssh` 单隧道连接远端 `harnixd`。
    pub fn start_remote(
        runtime_dir: PathBuf,
        server_bin: Option<PathBuf>,
        target: RemoteTarget,
    ) -> Self {
        Self::start_with_mode(runtime_dir, server_bin, Some(target))
    }

    fn start_with_mode(
        runtime_dir: PathBuf,
        server_bin: Option<PathBuf>,
        initial_remote: Option<RemoteTarget>,
    ) -> Self {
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
                run_client_loop(
                    runtime_dir,
                    server_bin,
                    initial_remote,
                    cmd_rx,
                    snap_tx,
                    ev_tx,
                )
                .await;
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

    pub fn connect_remote(&self, target: RemoteTarget) {
        let _ = self.cmd_tx.send(ClientCommand::ConnectRemote(target));
    }

    pub fn switch_local(&self) {
        let _ = self.cmd_tx.send(ClientCommand::SwitchLocal);
    }

    pub fn reconnect(&self) {
        let _ = self.cmd_tx.send(ClientCommand::Reconnect);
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

    pub fn request_fs_list(&self, req: FsListReq) {
        let _ = self.cmd_tx.send(ClientCommand::FsList(req));
    }

    pub fn request_fs_read(&self, req: FsReadReq) {
        let _ = self.cmd_tx.send(ClientCommand::FsRead(req));
    }

    pub fn request_fs_write(&self, req: FsWriteReq) {
        let _ = self.cmd_tx.send(ClientCommand::FsWrite(req));
    }

    pub fn request_transfer_upload(
        &self,
        local_path: PathBuf,
        workspace_root: String,
        rel_path: String,
    ) {
        let _ = self.cmd_tx.send(ClientCommand::TransferUpload {
            local_path,
            workspace_root,
            rel_path,
        });
    }

    pub fn request_transfer_download(
        &self,
        workspace_root: String,
        rel_path: String,
        local_dest: PathBuf,
    ) {
        let _ = self.cmd_tx.send(ClientCommand::TransferDownload {
            workspace_root,
            rel_path,
            local_dest,
        });
    }

    pub fn request_port_forward(&self, req: PortForwardReq) {
        let _ = self.cmd_tx.send(ClientCommand::PortForward(req));
    }

    pub fn request_event_poll(&self, since_seq: u64) {
        let _ = self.cmd_tx.send(ClientCommand::EventPoll(since_seq));
    }

    pub fn request_agent_subscribe(&self, workspace_root: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentSubscribeEvents(workspace_root));
    }

    pub fn request_agent_run(&self, req: AgentRunReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentRun(req));
    }

    pub fn request_agent_cancel(&self, req: AgentCancelReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentCancel(req));
    }

    pub fn request_agent_patch_decision(&self, req: AgentPatchDecisionReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentPatchDecision(req));
    }

    pub fn request_agent_grant_decision(&self, req: AgentGrantDecisionReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentGrantDecision(req));
    }

    pub fn request_agent_status(&self, workspace_root: String) {
        let _ = self.cmd_tx.send(ClientCommand::AgentStatus(AgentStatusReq {
            workspace_root,
        }));
    }

    pub fn request_agent_audit_verify(&self, workspace_root: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentAuditVerify(AgentAuditVerifyReq {
                workspace_root,
            }));
    }

    pub fn request_agent_audit_export(&self, req: AgentAuditExportReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentAuditExport(req));
    }

    pub fn request_agent_provenance(&self, req: AgentProvenanceReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentProvenance(req));
    }

    pub fn request_agent_rollback(&self, req: AgentRollbackReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentRollback(req));
    }

    pub fn request_agent_session_list(&self, workspace_root: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentSessionList(AgentSessionListReq {
                workspace_root,
            }));
    }

    pub fn request_agent_session_get(&self, workspace_root: String, session_id: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentSessionGet(AgentSessionGetReq {
                workspace_root,
                session_id,
            }));
    }

    pub fn request_agent_session_turn(&self, req: AgentSessionTurnReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentSessionTurn(req));
    }

    pub fn request_agent_provider_config(&self, req: AgentProviderConfigReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentProviderConfig(req));
    }

    pub fn request_agent_session_delete(&self, workspace_root: String, session_id: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentSessionDelete(AgentSessionDeleteReq {
                workspace_root,
                session_id,
            }));
    }

    pub fn request_agent_mcp_list(&self, workspace_root: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentMcpList(AgentMcpListReq {
                workspace_root,
            }));
    }

    pub fn request_agent_mcp_upsert(&self, req: AgentMcpUpsertReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentMcpUpsert(req));
    }

    pub fn request_agent_mcp_trust(&self, req: AgentMcpTrustReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentMcpTrust(req));
    }

    pub fn request_agent_mcp_delete(&self, workspace_root: String, scope: String, name: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentMcpDelete(AgentMcpDeleteReq {
                workspace_root,
                scope,
                name,
            }));
    }

    pub fn request_agent_session_compact(
        &self,
        workspace_root: String,
        session_id: String,
        focus_hint: String,
    ) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentSessionCompact(AgentSessionCompactReq {
                workspace_root,
                session_id,
                focus_hint,
            }));
    }

    pub fn request_agent_session_search(&self, workspace_root: String, query: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::AgentSessionSearch(AgentSessionSearchReq {
                workspace_root,
                query,
            }));
    }

    pub fn request_agent_session_branch(&self, req: AgentSessionBranchReq) {
        let _ = self.cmd_tx.send(ClientCommand::AgentSessionBranch(req));
    }

    pub fn request_sftp_list(&self, target: RemoteTarget, remote_dir: String) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::SftpList { target, remote_dir });
    }

    pub fn request_sftp_upload(
        &self,
        target: RemoteTarget,
        local_path: PathBuf,
        remote_dest: String,
    ) {
        let _ = self.cmd_tx.send(ClientCommand::SftpUpload {
            target,
            local_path,
            remote_dest,
        });
    }

    pub fn request_sftp_download(
        &self,
        target: RemoteTarget,
        remote_path: String,
        local_dest: PathBuf,
    ) {
        let _ = self.cmd_tx.send(ClientCommand::SftpDownload {
            target,
            remote_path,
            local_dest,
        });
    }

    /// 取出后台推送的最新状态快照（非阻塞）。
    pub fn drain_latest(&self) -> Option<ConnectionSnapshot> {
        let mut latest = None;
        while let Ok(snap) = self.snap_rx.try_recv() {
            latest = Some(snap);
        }
        latest
    }

    /// 取出全部待处理的 M2/M3 后端结果事件（非阻塞）。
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

async fn establish_local_conn(
    runtime_dir: &Path,
    server_bin: Option<&Path>,
    snapshot: &mut ConnectionSnapshot,
) -> Result<(ActiveConn, u64, u64), String> {
    let (mux, mut ctrl, info, hello) = connect_or_spawn(runtime_dir, server_bin)
        .await
        .map_err(|e| e.to_string())?;

    snapshot.connecting = false;
    snapshot.reconnecting = false;
    snapshot.connected = true;
    snapshot.is_remote = false;
    snapshot.sftp_only = false;
    snapshot.remote_host.clear();
    snapshot.last_stage_error.clear();
    snapshot.status_label = "已连接本机 harnixd".to_string();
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
    if let Err(err) = execute_ping_and_info(&mut ctrl, &mut next_id, &mut ping_seq, snapshot).await
    {
        snapshot.connected = false;
        snapshot.status_label = format!("首帧探测失败: {err}");
        snapshot.push_log(format!("探测错误: {err}"));
    }

    Ok((
        ActiveConn {
            mux,
            ctrl,
            tunnel: None,
            is_remote: false,
            local_forwards: HashMap::new(),
        },
        next_id,
        ping_seq,
    ))
}

async fn establish_remote_conn(
    target: &RemoteTarget,
    snapshot: &mut ConnectionSnapshot,
) -> Result<(ActiveConn, u64, u64), String> {
    let (mux, mut ctrl, guard, bootstrap, hello, elapsed_ms) =
        connect_remote_harnixd(target, handle_reverse_port_forward_stream)
            .await
            .map_err(|e| {
                snapshot.sftp_only = e.kind == RemoteErrorKind::RemoteDaemonMissing;
                snapshot.last_stage_error = e.to_string();
                e.to_string()
            })?;

    snapshot.connecting = false;
    snapshot.reconnecting = false;
    snapshot.connected = true;
    snapshot.is_remote = true;
    snapshot.sftp_only = false;
    snapshot.remote_host = target.host.clone();
    snapshot.last_stage_error.clear();
    snapshot.connect_ms = Some(elapsed_ms);
    snapshot.status_label = format!("已连接 ssh:{}", target.host);
    snapshot.endpoint_label = format!("ssh:{} · yamux/UDS ({elapsed_ms:.0}ms)", target.host);
    snapshot.server_pid = Some(hello.server_pid);
    snapshot.server_version = hello.server_version.clone();
    snapshot.protocol_version = hello.chosen_version;
    snapshot.push_log(format!(
        "SSH 单隧道建连成功 {:.1}ms (pid={}, reused={})",
        elapsed_ms, bootstrap.pid, bootstrap.reused
    ));

    let mut next_id = 1u64;
    let mut ping_seq = 0u64;
    if let Err(err) = execute_ping_and_info(&mut ctrl, &mut next_id, &mut ping_seq, snapshot).await
    {
        snapshot.connected = false;
        snapshot.status_label = format!("远端探测失败: {err}");
        snapshot.push_log(format!("探测错误: {err}"));
    }

    Ok((
        ActiveConn {
            mux,
            ctrl,
            tunnel: Some(guard),
            is_remote: true,
            local_forwards: HashMap::new(),
        },
        next_id,
        ping_seq,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn run_client_loop(
    runtime_dir: PathBuf,
    server_bin: Option<PathBuf>,
    initial_remote: Option<RemoteTarget>,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<ClientCommand>,
    snap_tx: mpsc::Sender<ConnectionSnapshot>,
    ev_tx: mpsc::Sender<ClientEvent>,
) {
    let mut snapshot = ConnectionSnapshot::default();
    let mut current_remote = initial_remote.clone();
    if let Some(ref tgt) = current_remote {
        snapshot.is_remote = true;
        snapshot.remote_host = tgt.host.clone();
        snapshot.status_label = format!("正在通过 SSH 连接 {}…", tgt.host);
        snapshot.endpoint_label = format!("ssh:{} · 引导中", tgt.host);
    }
    let _ = snap_tx.send(snapshot.clone());

    let mut conn: Option<ActiveConn> = None;
    let mut next_id = 1u64;
    let mut ping_seq = 0u64;

    let init_res = match &current_remote {
        Some(tgt) => establish_remote_conn(tgt, &mut snapshot).await,
        None => establish_local_conn(&runtime_dir, server_bin.as_deref(), &mut snapshot).await,
    };
    match init_res {
        Ok((c, nid, pseq)) => {
            conn = Some(c);
            next_id = nid;
            ping_seq = pseq;
        }
        Err(err) => {
            snapshot.connecting = false;
            snapshot.connected = false;
            snapshot.status_label = format!("连接失败: {err}");
            snapshot.push_log(format!("连接失败: {err}"));
        }
    }
    let _ = snap_tx.send(snapshot.clone());

    let mut active_pty: Option<(u64, tokio_mpsc::UnboundedSender<PtyStreamCommand>)> = None;
    let mut last_pty_meta: Option<(u64, String)> = None;
    let mut agent_events_task: Option<JoinHandle<()>> = None;
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.tick().await;

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                let mut need_reconnect = false;
                if let Some(ref mut c) = conn {
                    if c.is_remote {
                        if let Some(ref mut tunnel) = c.tunnel
                            && !tunnel.is_alive()
                        {
                            need_reconnect = true;
                        } else if execute_ping_and_info(&mut c.ctrl, &mut next_id, &mut ping_seq, &mut snapshot).await.is_err() {
                            need_reconnect = true;
                        } else {
                            let _ = snap_tx.send(snapshot.clone());
                        }
                    }
                } else if current_remote.is_some() {
                    need_reconnect = true;
                }

                if need_reconnect
                    && let Some(ref tgt) = current_remote
                {
                    try_reconnect_remote(
                        tgt,
                        &mut conn,
                        &mut next_id,
                        &mut ping_seq,
                        &mut active_pty,
                        &last_pty_meta,
                        &mut snapshot,
                        &snap_tx,
                        &ev_tx,
                    ).await;
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else { break };
                match cmd {
                    ClientCommand::Shutdown => {
                        if let Some((_, tx)) = active_pty.take() {
                            let _ = tx.send(PtyStreamCommand::Detach);
                        }
                        if let Some(ref mut c) = conn {
                            c.shutdown_forwards();
                            if let Some(ref mut t) = c.tunnel {
                                t.close();
                            }
                        }
                        break;
                    }
                    ClientCommand::ConnectRemote(tgt) => {
                        if let Some((_, tx)) = active_pty.take() {
                            let _ = tx.send(PtyStreamCommand::Detach);
                        }
                        if let Some(ref mut old) = conn.take() {
                            old.shutdown_forwards();
                            if let Some(ref mut t) = old.tunnel {
                                t.close();
                            }
                        }
                        current_remote = Some(tgt.clone());
                        snapshot.connecting = true;
                        snapshot.connected = false;
                        snapshot.is_remote = true;
                        snapshot.remote_host = tgt.host.clone();
                        snapshot.status_label = format!("正在连接 ssh:{}…", tgt.host);
                        let _ = snap_tx.send(snapshot.clone());
                        match establish_remote_conn(&tgt, &mut snapshot).await {
                            Ok((c, nid, pseq)) => {
                                conn = Some(c);
                                next_id = nid;
                                ping_seq = pseq;
                            }
                            Err(err) => {
                                snapshot.connecting = false;
                                snapshot.connected = false;
                                snapshot.status_label = format!("SSH 连接失败: {err}");
                                snapshot.push_log(err.clone());
                                let _ = ev_tx.send(ClientEvent::BackendError(err));
                            }
                        }
                        let _ = snap_tx.send(snapshot.clone());
                    }
                    ClientCommand::SwitchLocal => {
                        if let Some((_, tx)) = active_pty.take() {
                            let _ = tx.send(PtyStreamCommand::Detach);
                        }
                        if let Some(ref mut old) = conn.take() {
                            old.shutdown_forwards();
                            if let Some(ref mut t) = old.tunnel {
                                t.close();
                            }
                        }
                        current_remote = None;
                        snapshot.connecting = true;
                        snapshot.connected = false;
                        let _ = snap_tx.send(snapshot.clone());
                        match establish_local_conn(&runtime_dir, server_bin.as_deref(), &mut snapshot).await {
                            Ok((c, nid, pseq)) => {
                                conn = Some(c);
                                next_id = nid;
                                ping_seq = pseq;
                            }
                            Err(err) => {
                                snapshot.connecting = false;
                                snapshot.connected = false;
                                snapshot.status_label = format!("本机连接失败: {err}");
                                let _ = ev_tx.send(ClientEvent::BackendError(err));
                            }
                        }
                        let _ = snap_tx.send(snapshot.clone());
                    }
                    ClientCommand::Reconnect => {
                        if let Some(ref tgt) = current_remote {
                            try_reconnect_remote(
                                tgt,
                                &mut conn,
                                &mut next_id,
                                &mut ping_seq,
                                &mut active_pty,
                                &last_pty_meta,
                                &mut snapshot,
                                &snap_tx,
                                &ev_tx,
                            ).await;
                        } else if let Ok((c, nid, pseq)) =
                            establish_local_conn(&runtime_dir, server_bin.as_deref(), &mut snapshot).await
                        {
                            conn = Some(c);
                            next_id = nid;
                            ping_seq = pseq;
                            let _ = snap_tx.send(snapshot.clone());
                        }
                    }
                    ClientCommand::SftpList { target, remote_dir } => {
                        let dir_c = remote_dir.clone();
                        match tokio::task::spawn_blocking(move || sftp_list_dir(&target, &dir_c)).await {
                            Ok(Ok(entries)) => {
                                let _ = ev_tx.send(ClientEvent::FsListed {
                                    rel_path: remote_dir,
                                    entries,
                                    via_sftp: true,
                                });
                            }
                            Ok(Err(e)) => {
                                let _ = ev_tx.send(ClientEvent::BackendError(e));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ClientEvent::BackendError(e.to_string()));
                            }
                        }
                    }
                    ClientCommand::SftpUpload { target, local_path, remote_dest } => {
                        let lp = local_path.clone();
                        let rd = remote_dest.clone();
                        match tokio::task::spawn_blocking(move || sftp_upload_atomic(&target, &lp, &rd)).await {
                            Ok(Ok(())) => {
                                let size = fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);
                                let _ = ev_tx.send(ClientEvent::TransferCompleted {
                                    direction: "upload (SFTP)".to_string(),
                                    rel_path: remote_dest,
                                    bytes: size,
                                    sha256: String::new(),
                                    message: "纯 SSH SFTP 原子上传完成".to_string(),
                                });
                            }
                            Ok(Err(e)) => {
                                let _ = ev_tx.send(ClientEvent::BackendError(e));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ClientEvent::BackendError(e.to_string()));
                            }
                        }
                    }
                    ClientCommand::SftpDownload { target, remote_path, local_dest } => {
                        let rp = remote_path.clone();
                        let ld = local_dest.clone();
                        match tokio::task::spawn_blocking(move || sftp_download_atomic(&target, &rp, &ld)).await {
                            Ok(Ok(())) => {
                                let size = fs::metadata(&local_dest).map(|m| m.len()).unwrap_or(0);
                                let _ = ev_tx.send(ClientEvent::TransferCompleted {
                                    direction: "download (SFTP)".to_string(),
                                    rel_path: remote_path,
                                    bytes: size,
                                    sha256: String::new(),
                                    message: "纯 SSH SFTP 原子下载完成".to_string(),
                                });
                            }
                            Ok(Err(e)) => {
                                let _ = ev_tx.send(ClientEvent::BackendError(e));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ClientEvent::BackendError(e.to_string()));
                            }
                        }
                    }
                    ClientCommand::AgentSubscribeEvents(ws_root) => {
                        if let Some(old) = agent_events_task.take() {
                            old.abort();
                        }
                        if let Some(ref c) = conn {
                            agent_events_task = Some(spawn_agent_events_task(
                                c.mux.clone(),
                                ws_root,
                                ev_tx.clone(),
                            ));
                        }
                    }
                    other => {
                        let Some(ref mut c) = conn else {
                            let _ = ev_tx.send(ClientEvent::BackendError("尚未连接到 harnixd".to_string()));
                            continue;
                        };
                        dispatch_connected_command(
                            c,
                            &mut next_id,
                            &mut ping_seq,
                            &mut snapshot,
                            &snap_tx,
                            &ev_tx,
                            &mut active_pty,
                            &mut last_pty_meta,
                            other,
                        )
                        .await;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn try_reconnect_remote(
    tgt: &RemoteTarget,
    conn: &mut Option<ActiveConn>,
    next_id: &mut u64,
    ping_seq: &mut u64,
    active_pty: &mut Option<(u64, tokio_mpsc::UnboundedSender<PtyStreamCommand>)>,
    last_pty_meta: &Option<(u64, String)>,
    snapshot: &mut ConnectionSnapshot,
    snap_tx: &mpsc::Sender<ConnectionSnapshot>,
    ev_tx: &mpsc::Sender<ClientEvent>,
) {
    if let Some((_, tx)) = active_pty.take() {
        let _ = tx.send(PtyStreamCommand::Detach);
    }
    if let Some(ref mut old) = conn.take() {
        old.shutdown_forwards();
        if let Some(ref mut t) = old.tunnel {
            t.close();
        }
    }

    snapshot.reconnecting = true;
    snapshot.connected = false;
    snapshot.status_label = format!("SSH 断线，正在重连 {}…", tgt.host);
    snapshot.push_log("检测到隧道断开，开始自动重连并保留远端 PTY…".to_string());
    let _ = snap_tx.send(snapshot.clone());

    match establish_remote_conn(tgt, snapshot).await {
        Ok((mut c, nid, pseq)) => {
            *next_id = nid;
            *ping_seq = pseq;

            if let Ok(control_envelope::Payload::EventPollResp(ev)) = send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::EventPollReq(EventPollReq {
                    since_seq: snapshot.event_cursor,
                    limit: 100,
                }),
            )
            .await
            {
                snapshot.event_cursor = ev.latest_seq;
                let _ = ev_tx.send(ClientEvent::EventsPolled(ev));
            }

            if let Some((sid, ws)) = last_pty_meta
                && let Ok((new_sid, pty_tx)) = spawn_pty_stream_task(
                    &c.mux,
                    PtyOpenReq {
                        session_id: *sid,
                        workspace_root: ws.clone(),
                        cols: 100,
                        rows: 30,
                        shell: String::new(),
                    },
                    ev_tx.clone(),
                )
                .await
            {
                *active_pty = Some((new_sid, pty_tx));
                snapshot.push_log(format!("断线重连后已自动重附着 PTY #{new_sid}"));
            }

            *conn = Some(c);
        }
        Err(err) => {
            snapshot.reconnecting = false;
            snapshot.connected = false;
            snapshot.status_label = format!("重连失败: {err}");
            snapshot.push_log(err.clone());
            let _ = ev_tx.send(ClientEvent::BackendError(err));
        }
    }
    let _ = snap_tx.send(snapshot.clone());
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_connected_command(
    c: &mut ActiveConn,
    next_id: &mut u64,
    ping_seq: &mut u64,
    snapshot: &mut ConnectionSnapshot,
    snap_tx: &mpsc::Sender<ConnectionSnapshot>,
    ev_tx: &mpsc::Sender<ClientEvent>,
    active_pty: &mut Option<(u64, tokio_mpsc::UnboundedSender<PtyStreamCommand>)>,
    last_pty_meta: &mut Option<(u64, String)>,
    cmd: ClientCommand,
) {
    match cmd {
        ClientCommand::Ping => {
            if let Err(err) = execute_ping_and_info(&mut c.ctrl, next_id, ping_seq, snapshot).await
            {
                snapshot.connected = false;
                snapshot.status_label = format!("连接已断开: {err}");
                snapshot.push_log(format!("Ping 失败: {err}"));
            }
            let _ = snap_tx.send(snapshot.clone());
        }
        ClientCommand::Search(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::SearchReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::SearchResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::SearchResult(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "Search", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::GitStatus(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::GitStatusReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::GitStatusResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::GitStatus(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "GitStatus", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::GitDiff(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::GitDiffReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::GitDiffResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::GitDiff(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "GitDiff", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::GitAction(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::GitActionReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::GitActionResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::GitAction(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "GitAction", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::LspEnsure(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::LspEnsureReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::LspEnsureResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::LspEnsured(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "LspEnsure", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::LspDocSync(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::LspDocSyncReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::LspDocSyncResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::LspSynced(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "LspDocSync", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::LspQuery(req) => {
            let kind = req.kind.clone();
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::LspQueryReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::LspQueryResp(resp)) => {
                    let _ = ev_tx.send(ClientEvent::LspQuery { kind, resp });
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "LspQuery", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::ConfigInspect(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::ConfigInspectReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::ConfigInspectResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::ConfigInspected(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "ConfigInspect", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::PtyList(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::PtyListReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::PtyListResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::PtyList(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "PtyList", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::PtyKill(session_id) => {
            if let Some((cur_id, _)) = active_pty
                && *cur_id == session_id
            {
                *active_pty = None;
            }
            if let Some((sid, _)) = last_pty_meta
                && *sid == session_id
            {
                *last_pty_meta = None;
            }
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::PtyKillReq(PtyKillReq { session_id }),
            )
            .await
            {
                Ok(control_envelope::Payload::PtyKillResp(_)) => {}
                Ok(other) => emit_unexpected_reply(ev_tx, "PtyKill", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::PtyOpen(req) => {
            if let Some((_, prev_tx)) = active_pty.take() {
                let _ = prev_tx.send(PtyStreamCommand::Detach);
            }
            let ws = req.workspace_root.clone();
            match spawn_pty_stream_task(&c.mux, req, ev_tx.clone()).await {
                Ok((sid, pty_tx)) => {
                    *active_pty = Some((sid, pty_tx));
                    *last_pty_meta = Some((sid, ws));
                }
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::PtyInput(bytes) => {
            if let Some((_, pty_tx)) = active_pty {
                let _ = pty_tx.send(PtyStreamCommand::Input(bytes));
            }
        }
        ClientCommand::PtyResize(cols, rows) => {
            if let Some((_, pty_tx)) = active_pty {
                let _ = pty_tx.send(PtyStreamCommand::Resize(cols, rows));
            }
        }
        ClientCommand::PtyDetach => {
            if let Some((sid, pty_tx)) = active_pty.take() {
                let _ = pty_tx.send(PtyStreamCommand::Detach);
                let _ = ev_tx.send(ClientEvent::PtyDetached { session_id: sid });
            }
        }
        ClientCommand::FsList(req) => {
            let rel_path = req.rel_path.clone();
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::FsListReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::FsListResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::FsListed {
                        rel_path,
                        entries: r.entries,
                        via_sftp: false,
                    });
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "FsList", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::FsRead(req) => {
            let rel_path = req.rel_path.clone();
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::FsReadReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::FsReadResp(resp)) => {
                    let _ = ev_tx.send(ClientEvent::FsRead { rel_path, resp });
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "FsRead", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::FsWrite(req) => {
            let rel_path = req.rel_path.clone();
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::FsWriteReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::FsWriteResp(resp)) => {
                    let _ = ev_tx.send(ClientEvent::FsWritten { rel_path, resp });
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "FsWrite", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::TransferUpload {
            local_path,
            workspace_root,
            rel_path,
        } => {
            let mux = c.mux.clone();
            let ev_tx_c = ev_tx.clone();
            tokio::spawn(async move {
                let tx_id = format!("ui-up-{rel_path}");
                match upload_file_stream(&mux, &local_path, &workspace_root, &rel_path, &tx_id)
                    .await
                {
                    Ok(done) => {
                        let _ = ev_tx_c.send(ClientEvent::TransferCompleted {
                            direction: "upload".to_string(),
                            rel_path,
                            bytes: done.bytes_transferred,
                            sha256: done.sha256,
                            message: done.message,
                        });
                    }
                    Err(e) => {
                        let _ = ev_tx_c.send(ClientEvent::BackendError(e));
                    }
                }
            });
        }
        ClientCommand::TransferDownload {
            workspace_root,
            rel_path,
            local_dest,
        } => {
            let mux = c.mux.clone();
            let ev_tx_c = ev_tx.clone();
            tokio::spawn(async move {
                let tx_id = format!("ui-dl-{rel_path}");
                match download_file_stream(&mux, &workspace_root, &rel_path, &local_dest, &tx_id)
                    .await
                {
                    Ok(done) => {
                        let _ = ev_tx_c.send(ClientEvent::TransferCompleted {
                            direction: "download".to_string(),
                            rel_path,
                            bytes: done.bytes_transferred,
                            sha256: done.sha256,
                            message: done.message,
                        });
                    }
                    Err(e) => {
                        let _ = ev_tx_c.send(ClientEvent::BackendError(e));
                    }
                }
            });
        }
        ClientCommand::PortForward(req) => {
            let action = req.action.clone();
            let direction = req.direction.clone();
            let rm_id = req.id.clone();
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::PortForwardReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::PortForwardResp(mut resp)) => {
                    if resp.ok
                        && action == "remove"
                        && let Some(h) = c.local_forwards.remove(rm_id.trim())
                    {
                        h.abort();
                    }
                    if resp.ok
                        && action == "add"
                        && direction == "local"
                        && let Some(last) = resp.forwards.iter_mut().last()
                        && !c.local_forwards.contains_key(&last.id)
                    {
                        match start_local_port_forward(
                            c.mux.clone(),
                            last.id.clone(),
                            &last.bind_host,
                            last.bind_port as u16,
                            last.target_host.clone(),
                            last.target_port as u16,
                        )
                        .await
                        {
                            Ok((port, handle)) => {
                                last.bind_port = u32::from(port);
                                last.status = format!("本地监听 127.0.0.1:{port} 中");
                                c.local_forwards.insert(last.id.clone(), handle);
                            }
                            Err(err) => {
                                resp.ok = false;
                                resp.message = format!("本地绑定端口失败: {err}");
                            }
                        }
                    }
                    let _ = ev_tx.send(ClientEvent::PortForwards(resp));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "PortForward", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::EventPoll(since_seq) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::EventPollReq(EventPollReq {
                    since_seq,
                    limit: 100,
                }),
            )
            .await
            {
                Ok(control_envelope::Payload::EventPollResp(r)) => {
                    snapshot.event_cursor = r.latest_seq;
                    let _ = snap_tx.send(snapshot.clone());
                    let _ = ev_tx.send(ClientEvent::EventsPolled(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "EventPoll", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentRun(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentRunReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentRunResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentRunCompleted(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentRun", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentCancel(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentCancelReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentCancelResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentCancelled(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentCancel", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentPatchDecision(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentPatchDecisionReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentPatchDecisionResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentPatchDecided(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentPatchDecision", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentGrantDecision(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentGrantDecisionReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentGrantDecisionResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentGrantDecided(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentGrantDecision", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentStatus(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentStatusReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentStatusResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentStatus(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentStatus", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentAuditVerify(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentAuditVerifyReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentAuditVerifyResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentAuditVerified(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentAuditVerify", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentAuditExport(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentAuditExportReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentAuditExportResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentAuditExported(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentAuditExport", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentProvenance(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentProvenanceReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentProvenanceResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentProvenance(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentProvenance", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentRollback(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentRollbackReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentRollbackResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentRolledBack(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentRollback", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentSessionList(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentSessionListReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentSessionListResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentSessionList(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentSessionList", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentSessionGet(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentSessionGetReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentSessionGetResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentSessionLoaded(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentSessionGet", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentSessionTurn(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentSessionTurnReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentSessionTurnResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentSessionTurnStarted(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentSessionTurn", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentProviderConfig(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentProviderConfigReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentProviderConfigResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentProviderConfig(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentProviderConfig", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentSessionDelete(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentSessionDeleteReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentSessionDeleteResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentSessionDeleted(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentSessionDelete", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentMcpList(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentMcpListReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentMcpListResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentMcpList(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentMcpList", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentMcpUpsert(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentMcpUpsertReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentMcpUpsertResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentMcpUpserted(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentMcpUpsert", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentMcpTrust(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentMcpTrustReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentMcpTrustResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentMcpTrusted(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentMcpTrust", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentMcpDelete(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentMcpDeleteReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentMcpDeleteResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentMcpDeleted(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentMcpDelete", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentSessionCompact(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentSessionCompactReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentSessionCompactResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentSessionCompacted(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentSessionCompact", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentSessionSearch(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentSessionSearchReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentSessionSearchResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentSessionSearchResult(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentSessionSearch", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::AgentSessionBranch(req) => {
            match send_control_rpc(
                &mut c.ctrl,
                next_id,
                control_envelope::Payload::AgentSessionBranchReq(req),
            )
            .await
            {
                Ok(control_envelope::Payload::AgentSessionBranchResp(r)) => {
                    let _ = ev_tx.send(ClientEvent::AgentSessionBranched(r));
                }
                Ok(other) => emit_unexpected_reply(ev_tx, "AgentSessionBranch", other),
                Err(e) => {
                    let _ = ev_tx.send(ClientEvent::BackendError(e));
                }
            }
        }
        ClientCommand::ConnectRemote(_)
        | ClientCommand::SwitchLocal
        | ClientCommand::Reconnect
        | ClientCommand::AgentSubscribeEvents(_)
        | ClientCommand::SftpList { .. }
        | ClientCommand::SftpUpload { .. }
        | ClientCommand::SftpDownload { .. }
        | ClientCommand::Shutdown => {}
    }
}

fn spawn_agent_events_task(
    mux: MuxClient,
    workspace_root: String,
    ev_tx: mpsc::Sender<ClientEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(mut stream) = mux.open_stream(StreamKind::AgentEvents, 0).await else {
            return;
        };
        let mut wbuf = Vec::with_capacity(256);
        let mut rbuf = Vec::with_capacity(1024);
        if write_frame(
            &mut stream,
            &AgentEventsSubReq { workspace_root },
            &mut wbuf,
        )
        .await
        .is_err()
        {
            return;
        }
        while let Ok(Some(ev)) = read_frame::<_, AgentStreamEvent>(&mut stream, &mut rbuf).await {
            if ev_tx.send(ClientEvent::AgentStream(ev)).is_err() {
                break;
            }
        }
    })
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

/// 无界面 CLI 验证入口：连接或拉起本机 `harnixd`，完成 Hello + Ping + ServerInfo 并返回快照。
pub fn check_connect_blocking(
    runtime_dir: &Path,
    server_bin: Option<&Path>,
) -> io::Result<ConnectionSnapshot> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let mut snapshot = ConnectionSnapshot::default();
        let (c, _nid, _pseq) = establish_local_conn(runtime_dir, server_bin, &mut snapshot)
            .await
            .map_err(io::Error::other)?;
        let _ = c.ctrl.get_ref();
        Ok(snapshot)
    })
}

/// 无界面远程验证入口：经系统 SSH 单隧道建连远端 `harnixd` 并记录 NFR-P4 耗时。
pub fn check_remote_connect_blocking(target: &RemoteTarget) -> Result<ConnectionSnapshot, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async move {
        let mut snapshot = ConnectionSnapshot::default();
        let (mut c, _nid, _pseq) = establish_remote_conn(target, &mut snapshot).await?;
        if let Some(ref mut tunnel) = c.tunnel {
            tunnel.close();
        }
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
