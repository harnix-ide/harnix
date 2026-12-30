//! Harnix 无头服务端核心逻辑：运行目录建锁、令牌鉴权、协议分发与 M2 后端服务托管。

mod access;
pub mod agent;
pub mod cron;
pub mod events;
pub mod forward;
pub mod git;
pub mod lsp;
pub mod plugins;
pub mod pty;
pub mod search;
pub mod transfer;

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    AgentStreamEvent, ConfigDiagnosticProto, ConfigInspectReq, ConfigInspectResp, ControlEnvelope,
    EndpointKind, ErrorResp, FEATURE_PLUGIN_CATALOG_V1, FileTransferInitResp, HelloReq, HelloResp,
    LOCK_FILENAME, PROTOCOL_VERSION_MAX, PROTOCOL_VERSION_MIN, PingReq, PongResp,
    PortForwardOpenResp, PriorityGate, PtyFrame, PtyKillReq, PtyKillResp, PtyListReq, PtyListResp,
    PtyOpenReq, PtyOpenResp, RUNTIME_INFO_FILENAME, RuntimeInfo, SOCKET_FILENAME, ServerInfoReq,
    ServerInfoResp, StreamHeader, StreamKind, TOKEN_FILENAME, constant_time_eq, control_envelope,
    default_runtime_dir, ensure_secure_dir, negotiate_plugins, negotiate_version, pty_frame,
    read_frame, read_runtime_info, serve_connection_duplex, write_frame, write_runtime_info_atomic,
};
use harnix_workspace::{HarnixConfig, load_resolved_config, save_workspace_trust};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, broadcast};

use crate::agent::{AgentManager, handle_agent_events_stream};
use crate::events::EventLog;
use crate::forward::{PortForwardManager, handle_port_forward_stream};
use crate::git::{handle_git_action, handle_git_diff, handle_git_status};
use crate::lsp::LspManager;
use crate::pty::{PtyEvent, PtyManager};
use crate::search::run_ripgrep_search;
use crate::transfer::{
    handle_file_transfer_stream, handle_fs_list, handle_fs_read, handle_fs_write,
};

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
    next_conn_id: AtomicU64,
    active_clients: AtomicUsize,
    had_client: AtomicBool,
    exit_with_clients: bool,
    exit_notify: Notify,
    access: Arc<access::Access>,
    pty: PtyManager,
    lsp: Arc<LspManager>,
    events: EventLog,
    forwards: Arc<PortForwardManager>,
    priority_gate: Arc<PriorityGate>,
    agent: Arc<AgentManager>,
    plugins: Option<Arc<plugins::PluginHost>>,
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
    import_token_path: PathBuf,
    socket_path: Option<PathBuf>,
}

impl Drop for RuntimeFilesGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.info_path);
        let _ = fs::remove_file(&self.token_path);
        let _ = fs::remove_file(&self.import_token_path);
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
    run_daemon_until_with_runtimes(
        config,
        plugins::RuntimeCapabilities::declarative_only(),
        ready_tx,
        external_shutdown,
    )
    .await
}

/// 启动 `harnixd` 并显式指定插件运行阶段能力（用于 P1c/P2/P3/P4 启用与测试）。
pub async fn run_daemon_until_with_runtimes(
    config: DaemonConfig,
    runtimes: plugins::RuntimeCapabilities,
    ready_tx: Option<tokio::sync::oneshot::Sender<RuntimeInfo>>,
    external_shutdown: Option<tokio::sync::oneshot::Receiver<()>>,
) -> io::Result<()> {
    ensure_secure_dir(&config.runtime_dir)?;

    let token_path = config.runtime_dir.join(TOKEN_FILENAME);
    let import_token_path = config
        .runtime_dir
        .join(plugins::PLUGIN_IMPORT_TOKEN_FILENAME);
    let info_path = config.runtime_dir.join(RUNTIME_INFO_FILENAME);
    let token = generate_and_write_token(&token_path)?;
    let import_token = generate_and_write_token(&import_token_path)?;

    let lsp = Arc::new(LspManager::new());
    let access: Arc<access::Access> = Arc::default();

    // 默认 runtime 使用用户插件根；自定义临时 runtime 的测试使用其下 plugin-home，不触碰真实主目录
    let plugin_home = match default_runtime_dir() {
        Ok(def_rt) if def_rt == config.runtime_dir => plugins::store::default_plugin_home().ok(),
        _ => Some(config.runtime_dir.join("plugin-home")),
    };
    let plugins_host = plugin_home
        .and_then(|home| plugins::PluginHost::open_with_runtimes(&home, runtimes).ok())
        .map(Arc::new);
    if let Some(host) = &plugins_host {
        host.set_import_proof(import_token);
        host.bind_lsp(Arc::clone(&lsp));
        let acc_notify = Arc::clone(&access);
        let acc_ui = Arc::clone(&access);
        let acc_gen = Arc::clone(&access);
        host.bind_access_hooks(
            Arc::new(move |root, rev| acc_notify.notify_plugin_catalog_changed(root, rev)),
            Arc::new(move |root| acc_gen.control_generation(root)),
        );
        host.bind_ui_notify(Arc::new(move |root, rev| {
            acc_ui.notify_plugin_ui_changed(root, rev)
        }));
    }

    let state = Arc::new(ServerState {
        token,
        started_at: Instant::now(),
        next_conn_id: AtomicU64::new(1),
        active_clients: AtomicUsize::new(0),
        had_client: AtomicBool::new(false),
        exit_with_clients: config.exit_with_clients,
        exit_notify: Notify::new(),
        access,
        pty: PtyManager::new(),
        lsp: Arc::clone(&lsp),
        events: EventLog::new(),
        forwards: Arc::new(PortForwardManager::new()),
        priority_gate: PriorityGate::new(),
        agent: Arc::new(AgentManager::with_plugins(
            config.runtime_dir.clone(),
            lsp,
            plugins_host.clone(),
        )),
        plugins: plugins_host,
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
        import_token_path,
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

    let (cron_shutdown_tx, cron_shutdown_rx) = tokio::sync::watch::channel(false);
    let cron_handle = cron::spawn_cron_scheduler(config.runtime_dir.clone(), cron_shutdown_rx);
    let plugin_ticker = state.plugins.clone().map(|host| {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(35));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut ticks: u64 = 0;
            loop {
                interval.tick().await;
                ticks = ticks.wrapping_add(1);
                let now = Instant::now();
                host.flush_coalesced_ui_pushes(now);
                #[cfg(feature = "wasm-plugins")]
                if host.runtimes().wasm && ticks.is_multiple_of(2) {
                    let _ = host.flush_all_ready_events(now).await;
                }
            }
        })
    });
    // 探活和重启可能等到超时，不能拖慢视图更新。
    let process_ticker = state
        .plugins
        .clone()
        .filter(|host| host.runtimes().process)
        .map(|host| {
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(1));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let h = Arc::clone(&host);
                    let _ =
                        tokio::task::spawn_blocking(move || h.maintain_processes(Instant::now()))
                            .await;
                }
            })
        });

    let mut ext_rx = external_shutdown;
    loop {
        let accept_fut = listener.accept();
        let ctrl_c_fut = tokio::signal::ctrl_c();
        tokio::select! {
            accepted = accept_fut => {
                let (io, _) = accepted?;
                let st = Arc::clone(&state);
                let conn_id = st.next_conn_id.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    st.on_client_connected();
                    let _ = handle_transport_connection(io, Arc::clone(&st), conn_id).await;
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

    let _ = cron_shutdown_tx.send(true);
    cron_handle.abort();
    if let Some(h) = plugin_ticker {
        h.abort();
    }
    if let Some(h) = process_ticker {
        h.abort();
    }
    if let Some(host) = &state.plugins {
        let supervisor = Arc::clone(host.l3_supervisor());
        tokio::task::spawn_blocking(move || supervisor.shutdown_all()).await?;
    }
    state.pty.shutdown_all();
    state.lsp.shutdown_all().await;
    state.forwards.shutdown_all();
    state.agent.shutdown_all().await;

    Ok(())
}

async fn handle_transport_connection<T>(
    io: T,
    state: Arc<ServerState>,
    conn_id: u64,
) -> io::Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let authenticated = Arc::new(AtomicBool::new(false));
    let fwds = Arc::clone(&state.forwards);
    let access = state.access.clone();
    let plugins_on_drop = state.plugins.clone();
    access.connect(conn_id);
    let res = serve_connection_duplex(io, move |mut stream, srv_handle| {
        let st = Arc::clone(&state);
        let conn_auth = Arc::clone(&authenticated);
        async move {
            let mut rbuf = Vec::with_capacity(512);
            let mut wbuf = Vec::with_capacity(512);

            let header: StreamHeader = match read_frame(&mut stream, &mut rbuf).await {
                Ok(Some(h)) => h,
                _ => return,
            };

            let Ok(kind) = StreamKind::try_from(header.kind) else {
                return;
            };
            match kind {
                StreamKind::Control => {}
                StreamKind::Workspace => {
                    if conn_auth.load(Ordering::SeqCst) {
                        st.access.serve(conn_id, stream, rbuf, wbuf).await;
                    }
                    return;
                }
                StreamKind::ProviderCheck => {
                    if !conn_auth.load(Ordering::SeqCst) {
                        return;
                    }
                    if let Ok(Some(req)) = read_frame(&mut stream, &mut rbuf).await {
                        let resp = st.agent.check_provider(req).await;
                        let _ = write_frame(&mut stream, &resp, &mut wbuf).await;
                    }
                    return;
                }
                StreamKind::Pty => {
                    if !conn_auth.load(Ordering::SeqCst) {
                        let deny = PtyOpenResp {
                            accepted: false,
                            session_id: 0,
                            pid: 0,
                            reattached: false,
                            allow_osc52: false,
                            scrollback: Vec::new(),
                            error_message: "PTY 流尚未通过控制通道鉴权".to_string(),
                        };
                        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
                        return;
                    }
                    handle_pty_stream(stream, st, conn_id, rbuf, wbuf).await;
                    return;
                }
                StreamKind::FileTransfer => {
                    if !conn_auth.load(Ordering::SeqCst) {
                        let deny = FileTransferInitResp {
                            accepted: false,
                            resume_offset: 0,
                            total_bytes: 0,
                            sha256: String::new(),
                            error_message: "文件传输流尚未通过控制通道鉴权".to_string(),
                        };
                        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
                        return;
                    }
                    handle_file_transfer_stream(
                        stream,
                        &st.events,
                        &st.priority_gate,
                        &st.access,
                        conn_id,
                        rbuf,
                        wbuf,
                    )
                    .await;
                    return;
                }
                StreamKind::PortForward => {
                    if !conn_auth.load(Ordering::SeqCst) {
                        let deny = PortForwardOpenResp {
                            accepted: false,
                            error_message: "端口转发流尚未通过控制通道鉴权".to_string(),
                        };
                        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
                        return;
                    }
                    if let Err(error_message) = st.access.check_auxiliary(conn_id) {
                        let _ = write_frame(
                            &mut stream,
                            &PortForwardOpenResp {
                                accepted: false,
                                error_message,
                            },
                            &mut wbuf,
                        )
                        .await;
                        return;
                    }
                    handle_port_forward_stream(stream, rbuf, wbuf).await;
                    return;
                }
                StreamKind::AgentEvents => {
                    if !conn_auth.load(Ordering::SeqCst) {
                        let deny = AgentStreamEvent {
                            task_id: String::new(),
                            kind: "error".to_string(),
                            delta: "Agent 事件流尚未通过控制通道鉴权".to_string(),
                            detail_json: String::new(),
                            timestamp_ms: 0,
                        };
                        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
                        return;
                    }
                    handle_agent_events_stream(stream, Arc::clone(&st.agent), rbuf, wbuf).await;
                    return;
                }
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
                    features: Vec::new(),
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
                    features: Vec::new(),
                },
                (true, Some(chosen)) => HelloResp {
                    accepted: true,
                    chosen_version: chosen,
                    server_version: env!("CARGO_PKG_VERSION").to_string(),
                    server_pid: std::process::id(),
                    error_message: String::new(),
                    features: {
                        let mut features = negotiate_plugins(&hello.features, st.plugins.is_some());
                        if st
                            .plugins
                            .as_ref()
                            .is_some_and(|host| !host.distribution_enabled)
                        {
                            features
                                .retain(|f| f != harnix_protocol::FEATURE_PLUGIN_DISTRIBUTION_V1);
                        }
                        if st
                            .plugins
                            .as_ref()
                            .is_some_and(|host| !host.runtimes().declarative_ui)
                        {
                            features.retain(|f| f != harnix_protocol::FEATURE_PLUGIN_UI_V1);
                        }
                        features
                    },
                },
            };

            let accepted = resp.accepted;
            let distribution = accepted
                && resp
                    .features
                    .iter()
                    .any(|f| f == harnix_protocol::FEATURE_PLUGIN_DISTRIBUTION_V1);
            let plugin_ui = accepted
                && resp
                    .features
                    .iter()
                    .any(|f| f == harnix_protocol::FEATURE_PLUGIN_UI_V1);
            let stream_plugin_negotiated =
                accepted && resp.features.iter().any(|f| f == FEATURE_PLUGIN_CATALOG_V1);
            if accepted {
                conn_auth.store(true, Ordering::SeqCst);
                if stream_plugin_negotiated {
                    st.access.mark_plugin_negotiated(conn_id);
                }
                st.forwards.register_mux(conn_id, srv_handle).await;
                st.events.record(
                    "client_connected",
                    "",
                    format!(
                        "客户端 {} 完成 Hello v{}",
                        hello.client_id,
                        chosen_version_label(&resp)
                    ),
                );
            }
            if write_frame(&mut stream, &resp, &mut wbuf).await.is_err() || !accepted {
                return;
            }

            while let Ok(Some(env)) = read_frame::<_, ControlEnvelope>(&mut stream, &mut rbuf).await
            {
                let _hp = st.priority_gate.enter_high();
                let reply_payload = dispatch_control_payload(
                    &st,
                    conn_id,
                    stream_plugin_negotiated,
                    distribution,
                    plugin_ui,
                    env.payload,
                )
                .await;
                if matches!(reply_payload, DispatchReply::Skip) {
                    continue;
                }
                let DispatchReply::Send(payload) = reply_payload else {
                    continue;
                };

                let out = ControlEnvelope {
                    id: env.id,
                    payload: Some(*payload),
                };
                if write_frame(&mut stream, &out, &mut wbuf).await.is_err() {
                    break;
                }
            }
        }
    })
    .await;
    access.disconnect(conn_id);
    if let Some(plugins) = plugins_on_drop {
        plugins.cleanup_client(conn_id);
    }
    fwds.unregister_mux(conn_id).await;
    res
}

fn chosen_version_label(resp: &HelloResp) -> u32 {
    resp.chosen_version
}

enum DispatchReply {
    Send(Box<control_envelope::Payload>),
    Skip,
}

fn write_permission(
    st: &ServerState,
    client: u64,
    payload: Option<&control_envelope::Payload>,
) -> Result<Option<access::Write>, String> {
    use control_envelope::Payload as P;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let root = match payload {
        P::FsWriteReq(r) => {
            return st
                .access
                .begin(
                    client,
                    &r.workspace_root,
                    &[PathBuf::from(r.rel_path.trim())],
                    true,
                )
                .map(Some);
        }
        P::PtyKillReq(r) => {
            let Some(cwd) = st.pty.workspace(r.session_id) else {
                return Ok(None);
            };
            return st.access.whole(client, &cwd, true).map(Some);
        }
        P::GitActionReq(r) if !matches!(r.action.as_str(), "log" | "branches") => &r.workspace_root,
        P::LspDocSyncReq(r) => {
            return st
                .access
                .begin(
                    client,
                    &r.workspace_root,
                    &[PathBuf::from(&r.file_path)],
                    false,
                )
                .map(Some);
        }
        P::ConfigInspectReq(r) if r.set_trust => &r.workspace_root,
        P::PortForwardReq(r) if r.action != "list" => {
            st.access.check_auxiliary(client)?;
            return Ok(None);
        }
        P::AgentRunReq(r) => &r.workspace_root,
        P::AgentCancelReq(r) => &r.workspace_root,
        P::AgentPatchDecisionReq(r) => &r.workspace_root,
        P::AgentPatchBatchDecisionReq(r) => &r.workspace_root,
        P::AgentPatchRebaseReq(r) => &r.workspace_root,
        P::AgentGrantDecisionReq(r) => &r.workspace_root,
        P::AgentAuditExportReq(r) => &r.workspace_root,
        P::AgentRollbackReq(r) => &r.workspace_root,
        P::AgentSessionTurnReq(r) => &r.workspace_root,
        P::AgentProviderConfigReq(r)
            if r.save || r.save_roles || r.save_provider_only || r.clear_api_key =>
        {
            &r.workspace_root
        }
        P::AgentSessionDeleteReq(r) => &r.workspace_root,
        P::AgentMcpUpsertReq(r) => &r.workspace_root,
        P::AgentMcpTrustReq(r) => &r.workspace_root,
        P::AgentMcpDeleteReq(r) => &r.workspace_root,
        P::AgentSessionCompactReq(r) => &r.workspace_root,
        P::AgentSessionBranchReq(r) => &r.workspace_root,
        P::AgentSteerReq(r) => &r.workspace_root,
        P::AgentQuestionAnswerReq(r) => &r.workspace_root,
        P::AgentBgProcStopReq(r) => &r.workspace_root,
        P::PluginPreviewReq(r) => {
            return st.access.whole(client, &r.workspace_root, false).map(Some);
        }
        P::PluginApplyReq(r) => return st.access.whole(client, &r.workspace_root, false).map(Some),
        P::PluginInvokeReq(r) => {
            return st.access.whole(client, &r.workspace_root, false).map(Some);
        }
        _ => return Ok(None),
    };
    st.access.whole(client, root, true).map(Some)
}

async fn dispatch_control_payload(
    st: &Arc<ServerState>,
    conn_id: u64,
    plugin_negotiated: bool,
    distribution: bool,
    plugin_ui: bool,
    payload: Option<control_envelope::Payload>,
) -> DispatchReply {
    let Some(p) = payload else {
        return DispatchReply::Send(Box::new(error_payload(
            "UNSUPPORTED_PAYLOAD",
            "unsupported control payload",
        )));
    };
    if matches!(p, control_envelope::Payload::PluginManageReq(_)) && !distribution {
        return DispatchReply::Send(Box::new(error_payload(
            "PLUGIN_NOT_NEGOTIATED",
            "当前控制流未协商插件分发",
        )));
    }
    if matches!(
        p,
        control_envelope::Payload::PluginUiSnapshotReq(_)
            | control_envelope::Payload::PluginUiActionReq(_)
    ) && !plugin_ui
    {
        return DispatchReply::Send(Box::new(error_payload(
            "PLUGIN_NOT_NEGOTIATED",
            "当前控制流未协商声明式插件 UI",
        )));
    }
    if crate::plugins::rpc::classify(&p).is_some() {
        let (_kind, canon_root, permit) = match crate::plugins::rpc::check_plugin_access(
            &st.access,
            conn_id,
            plugin_negotiated,
            &p,
        ) {
            Ok(ok) => ok,
            Err(err) => {
                return DispatchReply::Send(Box::new(control_envelope::Payload::Error(err)));
            }
        };
        let reply = crate::plugins::rpc::handle_plugin_payload_async(
            st.plugins.as_ref(),
            &st.agent,
            &st.events,
            &st.access,
            conn_id,
            &canon_root,
            permit,
            p,
        )
        .await;
        return DispatchReply::Send(Box::new(reply));
    }
    let permit = match write_permission(st, conn_id, Some(&p)) {
        Ok(permit) => permit,
        Err(reason) => {
            return DispatchReply::Send(Box::new(error_payload("WORKSPACE_READ_ONLY", reason)));
        }
    };
    dispatch_non_plugin_control_payload(st, conn_id, p, permit).await
}

async fn dispatch_non_plugin_control_payload(
    st: &Arc<ServerState>,
    _conn_id: u64,
    payload: control_envelope::Payload,
    permit: Option<access::Write>,
) -> DispatchReply {
    let payload = Some(payload);
    let reply = match payload {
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
        Some(control_envelope::Payload::Cancel(_)) => return DispatchReply::Skip,
        Some(control_envelope::Payload::SearchReq(req)) => match run_ripgrep_search(&req).await {
            Ok(resp) => control_envelope::Payload::SearchResp(resp),
            Err(msg) => error_payload("SEARCH_FAILED", msg),
        },
        Some(control_envelope::Payload::GitStatusReq(req)) => match handle_git_status(&req).await {
            Ok(resp) => control_envelope::Payload::GitStatusResp(resp),
            Err(msg) => error_payload("GIT_STATUS_FAILED", msg),
        },
        Some(control_envelope::Payload::GitDiffReq(req)) => match handle_git_diff(&req).await {
            Ok(resp) => control_envelope::Payload::GitDiffResp(resp),
            Err(msg) => error_payload("GIT_DIFF_FAILED", msg),
        },
        Some(control_envelope::Payload::GitActionReq(req)) => match handle_git_action(&req).await {
            Ok(resp) => {
                if resp.ok
                    && matches!(
                        req.action.as_str(),
                        "commit" | "commit_signed" | "branch_create" | "checkout"
                    )
                    && let Some(host) = &st.plugins
                {
                    let payload = serde_json::json!({ "action": req.action }).to_string();
                    host.emit_workspace_event(
                        Path::new(&req.workspace_root),
                        "git_head_changed",
                        &payload,
                    );
                }
                control_envelope::Payload::GitActionResp(resp)
            }
            Err(msg) => error_payload("GIT_ACTION_FAILED", msg),
        },
        Some(control_envelope::Payload::LspEnsureReq(req)) => match st.lsp.ensure(&req).await {
            Ok(resp) => {
                #[cfg(feature = "wasm-plugins")]
                if let Some(host) = &st.plugins
                    && let Some(ev) = crate::plugins::wasm::language_activation_event(&req.language)
                {
                    host.spawn_auto_activate(PathBuf::from(&req.workspace_root), vec![ev]);
                }
                control_envelope::Payload::LspEnsureResp(resp)
            }
            Err(msg) => error_payload("LSP_ENSURE_FAILED", msg),
        },
        Some(control_envelope::Payload::LspDocSyncReq(req)) => match st.lsp.doc_sync(&req).await {
            Ok(resp) => {
                if resp.ok
                    && let Some(host) = &st.plugins
                {
                    let payload = serde_json::json!({ "path": req.file_path }).to_string();
                    host.emit_workspace_event(
                        Path::new(&req.workspace_root),
                        "diagnostics_updated",
                        &payload,
                    );
                    #[cfg(feature = "wasm-plugins")]
                    if let Some(ev) =
                        crate::plugins::wasm::language_activation_event(&req.file_path)
                    {
                        host.spawn_auto_activate(PathBuf::from(&req.workspace_root), vec![ev]);
                    }
                }
                control_envelope::Payload::LspDocSyncResp(resp)
            }
            Err(msg) => error_payload("LSP_SYNC_FAILED", msg),
        },
        Some(control_envelope::Payload::LspQueryReq(req)) => match st.lsp.query(&req).await {
            Ok(resp) => {
                if req.kind == "diagnostics"
                    && let Some(host) = &st.plugins
                {
                    let payload = serde_json::json!({ "path": req.file_path }).to_string();
                    host.emit_workspace_event(
                        Path::new(&req.workspace_root),
                        "diagnostics_updated",
                        &payload,
                    );
                }
                control_envelope::Payload::LspQueryResp(resp)
            }
            Err(msg) => error_payload("LSP_QUERY_FAILED", msg),
        },
        Some(control_envelope::Payload::PtyListReq(PtyListReq { workspace_root })) => {
            control_envelope::Payload::PtyListResp(PtyListResp {
                sessions: st.pty.list_sessions(&workspace_root),
            })
        }
        Some(control_envelope::Payload::PtyKillReq(PtyKillReq { session_id })) => {
            control_envelope::Payload::PtyKillResp(PtyKillResp {
                killed: st.pty.kill_session(session_id),
            })
        }
        Some(control_envelope::Payload::ConfigInspectReq(req)) => handle_config_inspect(&req),
        Some(control_envelope::Payload::FsListReq(req)) => match handle_fs_list(&req) {
            Ok(resp) => control_envelope::Payload::FsListResp(resp),
            Err(msg) => error_payload("FS_LIST_FAILED", msg),
        },
        Some(control_envelope::Payload::FsReadReq(req)) => match handle_fs_read(&req) {
            Ok(resp) => {
                #[cfg(feature = "wasm-plugins")]
                if let Some(host) = &st.plugins
                    && let Some(ev) = crate::plugins::wasm::language_activation_event(&req.rel_path)
                {
                    host.spawn_auto_activate(PathBuf::from(&req.workspace_root), vec![ev]);
                }
                control_envelope::Payload::FsReadResp(resp)
            }
            Err(msg) => error_payload("FS_READ_FAILED", msg),
        },
        Some(control_envelope::Payload::FsWriteReq(req)) => {
            match handle_fs_write(&req, &st.events) {
                Ok(resp) => {
                    if resp.ok
                        && !resp.conflict
                        && let Some(host) = &st.plugins
                    {
                        let payload = serde_json::json!({ "path": req.rel_path }).to_string();
                        host.emit_workspace_event(
                            Path::new(&req.workspace_root),
                            "file_saved",
                            &payload,
                        );
                    }
                    control_envelope::Payload::FsWriteResp(resp)
                }
                Err(msg) => error_payload("FS_WRITE_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::EventPollReq(req)) => {
            control_envelope::Payload::EventPollResp(st.events.poll(req.since_seq, req.limit))
        }
        Some(control_envelope::Payload::PortForwardReq(req)) => {
            control_envelope::Payload::PortForwardResp(
                st.forwards.handle_control(&req, &st.events).await,
            )
        }
        Some(control_envelope::Payload::AgentRunReq(req)) => {
            match st.agent.handle_run(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentRunResp(resp),
                Err(msg) => error_payload("AGENT_RUN_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentCancelReq(req)) => {
            match st.agent.handle_cancel(&req).await {
                Ok(resp) => control_envelope::Payload::AgentCancelResp(resp),
                Err(msg) => error_payload("AGENT_CANCEL_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentPatchDecisionReq(req)) => {
            match st.agent.handle_patch_decision(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentPatchDecisionResp(resp),
                Err(msg) => error_payload("AGENT_PATCH_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentPatchBatchDecisionReq(req)) => {
            match st.agent.handle_patch_batch_decision(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentPatchBatchDecisionResp(resp),
                Err(msg) => error_payload("AGENT_PATCH_BATCH_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentPatchRebaseReq(req)) => {
            match st.agent.handle_patch_rebase(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentPatchRebaseResp(resp),
                Err(msg) => error_payload("AGENT_PATCH_REBASE_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentGrantDecisionReq(req)) => {
            match st.agent.handle_grant_decision(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentGrantDecisionResp(resp),
                Err(msg) => error_payload("AGENT_GRANT_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentStatusReq(req)) => {
            match st.agent.handle_status(&req).await {
                Ok(resp) => control_envelope::Payload::AgentStatusResp(resp),
                Err(msg) => error_payload("AGENT_STATUS_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentAuditVerifyReq(req)) => {
            match st.agent.handle_audit_verify(&req).await {
                Ok(resp) => control_envelope::Payload::AgentAuditVerifyResp(resp),
                Err(msg) => error_payload("AGENT_AUDIT_VERIFY_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentAuditExportReq(req)) => {
            match st.agent.handle_audit_export(&req).await {
                Ok(resp) => control_envelope::Payload::AgentAuditExportResp(resp),
                Err(msg) => error_payload("AGENT_AUDIT_EXPORT_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentProvenanceReq(req)) => {
            match st.agent.handle_provenance(&req).await {
                Ok(resp) => control_envelope::Payload::AgentProvenanceResp(resp),
                Err(msg) => error_payload("AGENT_PROVENANCE_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentRollbackReq(req)) => {
            match st.agent.handle_rollback(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentRollbackResp(resp),
                Err(msg) => error_payload("AGENT_ROLLBACK_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentSessionListReq(req)) => {
            match st.agent.handle_session_list(&req).await {
                Ok(resp) => control_envelope::Payload::AgentSessionListResp(resp),
                Err(msg) => error_payload("AGENT_SESSION_LIST_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentSessionGetReq(req)) => {
            match st.agent.handle_session_get(&req).await {
                Ok(resp) => control_envelope::Payload::AgentSessionGetResp(resp),
                Err(msg) => error_payload("AGENT_SESSION_GET_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentSessionTurnReq(req)) => {
            match st.agent.handle_session_turn(&req, &st.events, permit).await {
                Ok(resp) => control_envelope::Payload::AgentSessionTurnResp(resp),
                Err(msg) => error_payload("AGENT_SESSION_TURN_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentProviderConfigReq(req)) => {
            match st.agent.handle_provider_config(&req).await {
                Ok(resp) => control_envelope::Payload::AgentProviderConfigResp(resp),
                Err(msg) => error_payload("AGENT_PROVIDER_CONFIG_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentSessionDeleteReq(req)) => {
            match st.agent.handle_session_delete(&req).await {
                Ok(resp) => control_envelope::Payload::AgentSessionDeleteResp(resp),
                Err(msg) => error_payload("AGENT_SESSION_DELETE_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentMcpListReq(req)) => {
            match st.agent.handle_mcp_list(&req).await {
                Ok(resp) => control_envelope::Payload::AgentMcpListResp(resp),
                Err(msg) => error_payload("AGENT_MCP_LIST_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentMcpUpsertReq(req)) => {
            match st.agent.handle_mcp_upsert(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentMcpUpsertResp(resp),
                Err(msg) => error_payload("AGENT_MCP_UPSERT_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentMcpTrustReq(req)) => {
            match st.agent.handle_mcp_trust(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentMcpTrustResp(resp),
                Err(msg) => error_payload("AGENT_MCP_TRUST_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentMcpDeleteReq(req)) => {
            match st.agent.handle_mcp_delete(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentMcpDeleteResp(resp),
                Err(msg) => error_payload("AGENT_MCP_DELETE_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentMcpResourceReadReq(req)) => {
            match st.agent.handle_mcp_resource_read(&req).await {
                Ok(resp) => control_envelope::Payload::AgentMcpResourceReadResp(resp),
                Err(msg) => error_payload("AGENT_MCP_RESOURCE_READ_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentMcpPromptGetReq(req)) => {
            match st.agent.handle_mcp_prompt_get(&req).await {
                Ok(resp) => control_envelope::Payload::AgentMcpPromptGetResp(resp),
                Err(msg) => error_payload("AGENT_MCP_PROMPT_GET_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentSessionCompactReq(req)) => {
            match st.agent.handle_session_compact(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentSessionCompactResp(resp),
                Err(msg) => error_payload("AGENT_SESSION_COMPACT_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentSessionSearchReq(req)) => {
            match st.agent.handle_session_search(&req).await {
                Ok(resp) => control_envelope::Payload::AgentSessionSearchResp(resp),
                Err(msg) => error_payload("AGENT_SESSION_SEARCH_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentSessionBranchReq(req)) => {
            match st.agent.handle_session_branch(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentSessionBranchResp(resp),
                Err(msg) => error_payload("AGENT_SESSION_BRANCH_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentSteerReq(req)) => {
            match st.agent.handle_steer(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentSteerResp(resp),
                Err(msg) => error_payload("AGENT_STEER_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentQuestionAnswerReq(req)) => {
            match st.agent.handle_question_answer(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentQuestionAnswerResp(resp),
                Err(msg) => error_payload("AGENT_QUESTION_ANSWER_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentBgProcStopReq(req)) => {
            match st.agent.handle_bg_proc_stop(&req, &st.events).await {
                Ok(resp) => control_envelope::Payload::AgentBgProcStopResp(resp),
                Err(msg) => error_payload("AGENT_BG_PROC_STOP_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentGitDraftReq(req)) => {
            match st.agent.handle_git_draft(&req).await {
                Ok(resp) => control_envelope::Payload::AgentGitDraftResp(resp),
                Err(msg) => error_payload("AGENT_GIT_DRAFT_FAILED", msg),
            }
        }
        Some(control_envelope::Payload::AgentInlineEditReq(req)) => {
            match st.agent.handle_inline_edit(&req).await {
                Ok(resp) => control_envelope::Payload::AgentInlineEditResp(resp),
                Err(msg) => error_payload("AGENT_INLINE_EDIT_FAILED", msg),
            }
        }
        _ => error_payload("UNSUPPORTED_PAYLOAD", "unsupported control payload"),
    };
    DispatchReply::Send(Box::new(reply))
}

fn error_payload(code: &str, message: impl Into<String>) -> control_envelope::Payload {
    control_envelope::Payload::Error(ErrorResp {
        code: code.to_string(),
        message: message.into(),
    })
}

fn handle_config_inspect(req: &ConfigInspectReq) -> control_envelope::Payload {
    let root = Path::new(&req.workspace_root);
    if !root.is_dir() {
        return error_payload(
            "CONFIG_INVALID_ROOT",
            format!("工作区目录不存在: {}", req.workspace_root),
        );
    }
    if req.set_trust
        && let Err(err) = save_workspace_trust(
            root,
            req.trusted,
            req.allow_build_scripts,
            req.allow_proc_macros,
        )
    {
        return error_payload(
            "CONFIG_SAVE_FAILED",
            format!("保存工作区信任配置失败: {err}"),
        );
    }

    let user_dir = default_runtime_dir()
        .ok()
        .and_then(|d| d.parent().map(Path::to_path_buf));
    let resolved = load_resolved_config(user_dir.as_deref(), root);
    let effective_json = serde_json::to_string_pretty(&resolved.effective).unwrap_or_default();
    let schema_json =
        serde_json::to_string_pretty(&HarnixConfig::json_schema()).unwrap_or_default();
    let sources = resolved
        .loaded_sources
        .into_iter()
        .map(|(layer, path)| format!("{layer:?}: {}", path.display()))
        .collect();
    let diagnostics = resolved
        .diagnostics
        .into_iter()
        .map(|d| ConfigDiagnosticProto {
            level: d.level,
            source: d.source,
            path: d.path,
            message: d.message,
        })
        .collect();

    control_envelope::Payload::ConfigInspectResp(ConfigInspectResp {
        effective_json,
        schema_json,
        sources,
        diagnostics,
        trusted: resolved.effective.workspace.trusted,
        allow_build_scripts: resolved.effective.workspace.allow_build_scripts,
        allow_proc_macros: resolved.effective.workspace.allow_proc_macros,
        allow_osc52: resolved.effective.terminal.allow_osc52,
    })
}

async fn handle_pty_stream(
    mut stream: harnix_protocol::MuxStream,
    st: Arc<ServerState>,
    conn_id: u64,
    mut rbuf: Vec<u8>,
    mut wbuf: Vec<u8>,
) {
    let req: PtyOpenReq = match read_frame(&mut stream, &mut rbuf).await {
        Ok(Some(r)) => r,
        _ => return,
    };

    let opened = if req.session_id == 0 {
        st.access
            .whole(conn_id, &req.workspace_root, true)
            .and_then(|_permit| st.pty.open_or_reattach(&req))
    } else {
        st.pty.open_or_reattach(&req)
    };
    let (session, mut resp) = match opened {
        Ok(res) => res,
        Err(msg) => {
            let err_resp = PtyOpenResp {
                accepted: false,
                session_id: 0,
                pid: 0,
                reattached: false,
                allow_osc52: false,
                scrollback: Vec::new(),
                error_message: msg,
            };
            let _ = write_frame(&mut stream, &err_resp, &mut wbuf).await;
            return;
        }
    };

    let (scrollback, mut rx, exit_code) = session.subscribe_with_scrollback();
    resp.scrollback = scrollback;
    if !resp.reattached {
        st.events.record(
            "pty_open",
            &req.workspace_root,
            format!("打开 PTY 会话 #{} (pid={})", resp.session_id, resp.pid),
        );
    } else {
        st.events.record(
            "pty_reattach",
            &req.workspace_root,
            format!("重连附着 PTY 会话 #{} (pid={})", resp.session_id, resp.pid),
        );
    }
    if write_frame(&mut stream, &resp, &mut wbuf).await.is_err() {
        session.detach_client();
        return;
    }
    if let Some(code) = exit_code {
        let frame = PtyFrame {
            payload: Some(pty_frame::Payload::Exit(code)),
        };
        let _ = write_frame(&mut stream, &frame, &mut wbuf).await;
        session.detach_client();
        return;
    }

    // 输出和键盘输入可以同时到来，保留每个方向正在读写的半帧。
    let (mut reader, mut writer) = tokio::io::split(stream);
    let receive = async {
        while let Ok(Some(frame)) = read_frame::<_, PtyFrame>(&mut reader, &mut rbuf).await {
            match frame.payload {
                Some(pty_frame::Payload::Input(data)) => {
                    if let Ok(_permit) = st.access.whole(conn_id, &session.cwd, false) {
                        let _ = session.write_input(&data);
                    }
                }
                Some(pty_frame::Payload::Resize(sz)) => {
                    if let Ok(_permit) = st.access.whole(conn_id, &session.cwd, false) {
                        let _ = session.resize(sz.cols, sz.rows);
                    }
                }
                Some(pty_frame::Payload::Detach(true)) => break,
                _ => {}
            }
        }
    };
    let send = async {
        loop {
            let payload = match rx.recv().await {
                Ok(PtyEvent::Output(bytes)) => {
                    st.priority_gate.yield_for_high().await;
                    pty_frame::Payload::Output(bytes)
                }
                Ok(PtyEvent::Exited(code)) => pty_frame::Payload::Exit(code),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            };
            let exited = matches!(payload, pty_frame::Payload::Exit(_));
            let frame = PtyFrame {
                payload: Some(payload),
            };
            if write_frame(&mut writer, &frame, &mut wbuf).await.is_err() || exited {
                break;
            }
        }
    };
    tokio::select! {
        _ = receive => {}
        _ = send => {}
    }
    session.detach_client();
}

/// 供 `--health-check` 使用：读取 `runtime_dir` 下的 `harnix.json` 与令牌并完成一次握手+Ping。
pub async fn run_health_check(runtime_dir: &Path) -> io::Result<ServerInfoResp> {
    use harnix_protocol::MuxClient;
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

/// `--ensure-daemon` 返回给客户端的连接引导信息。
#[derive(Debug, Clone)]
pub struct EnsureDaemonInfo {
    pub endpoint: String,
    pub endpoint_kind: EndpointKind,
    pub token: String,
    pub pid: u32,
    pub version: String,
    pub protocol_version: u32,
    pub reused: bool,
}

impl EnsureDaemonInfo {
    /// 序列化为单行 JSON，便于通过系统 SSH `exec` 输出回传。
    pub fn to_json_line(&self) -> String {
        let kind = match self.endpoint_kind {
            EndpointKind::UnixSocket => "unix_socket",
            EndpointKind::TcpLoopback => "tcp_loopback",
        };
        serde_json::json!({
            "endpoint": self.endpoint,
            "endpoint_kind": kind,
            "token": self.token,
            "pid": self.pid,
            "version": self.version,
            "protocol_version": self.protocol_version,
            "reused": self.reused,
        })
        .to_string()
    }
}

struct EnsureLockGuard(PathBuf);

impl Drop for EnsureLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

async fn acquire_ensure_lock(lock_path: &Path) -> io::Result<EnsureLockGuard> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path)
        {
            Ok(_) => return Ok(EnsureLockGuard(lock_path.to_path_buf())),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if Instant::now() >= deadline {
                    // 若锁文件陈旧超 5 秒则回收接管，防止并发崩溃残留死锁
                    let _ = fs::remove_file(lock_path);
                    continue;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

/// 确保指定运行目录下存在健康的常驻 `harnixd`（未启动时以常驻模式拉起），返回 UDS 与令牌信息。
pub async fn ensure_daemon_running(runtime_dir: &Path) -> io::Result<EnsureDaemonInfo> {
    ensure_secure_dir(runtime_dir)?;
    let lock_path = runtime_dir.join(LOCK_FILENAME);
    let _lock = acquire_ensure_lock(&lock_path).await?;

    let info_path = runtime_dir.join(RUNTIME_INFO_FILENAME);
    if run_health_check(runtime_dir).await.is_ok()
        && let Ok(rt) = read_runtime_info(&info_path)
        && let Ok(token) = fs::read_to_string(&rt.token_file)
    {
        return Ok(EnsureDaemonInfo {
            endpoint: rt.endpoint,
            endpoint_kind: rt.endpoint_kind,
            token: token.trim().to_string(),
            pid: rt.pid,
            version: rt.version,
            protocol_version: rt.protocol_version,
            reused: true,
        });
    }

    // 清理失效运行信息与残留 UDS，准备拉起常驻实例
    let _ = fs::remove_file(&info_path);
    let _ = fs::remove_file(runtime_dir.join(SOCKET_FILENAME));

    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--runtime-dir")
        .arg(runtime_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn()?;

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "harnixd 常驻启动提前退出 ({status})"
            )));
        }
        if run_health_check(runtime_dir).await.is_ok()
            && let Ok(rt) = read_runtime_info(&info_path)
            && let Ok(token) = fs::read_to_string(&rt.token_file)
        {
            return Ok(EnsureDaemonInfo {
                endpoint: rt.endpoint,
                endpoint_kind: rt.endpoint_kind,
                token: token.trim().to_string(),
                pid: rt.pid,
                version: rt.version,
                protocol_version: rt.protocol_version,
                reused: false,
            });
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "等待远端常驻 harnixd 就绪超时",
            ));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
