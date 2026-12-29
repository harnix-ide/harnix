//! P0 与 P1a 共用的服务端插件测试夹具：托管临时目录、真实 `run_daemon_until`、双连接与工作区订阅。

#![allow(dead_code)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    ControlEnvelope, EndpointKind, HelloResp, MuxClient, MuxStream, RuntimeInfo, StreamKind,
    TOKEN_FILENAME, WorkspaceAccess, WorkspaceRequest, control_envelope, read_frame, write_frame,
};
use harnixd::{DaemonConfig, run_daemon_until};

pub struct PluginHarness {
    pub root: PathBuf,
    pub runtime_dir: PathBuf,
    pub workspace_a: PathBuf,
    pub workspace_b: PathBuf,
    pub info: RuntimeInfo,
    pub mux_a: MuxClient,
    pub ctrl_a: MuxStream,
    pub hello_a: HelloResp,
    pub mux_b: MuxClient,
    pub ctrl_b: MuxStream,
    pub hello_b: HelloResp,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    server: Option<tokio::task::JoinHandle<io::Result<()>>>,
    next_id: u64,
}

impl PluginHarness {
    pub async fn start(tag: &str, features: &[String]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() % 1_000_000_000)
            .unwrap_or(0);
        #[cfg(unix)]
        let base = PathBuf::from("/tmp");
        #[cfg(not(unix))]
        let base = std::env::temp_dir();
        let root = base.join(format!("hx-plug-{tag}-{}-{nanos}", std::process::id()));
        let runtime_dir = root.join("rt");
        let workspace_a = root.join("ws-a");
        let workspace_b = root.join("ws-b");
        fs::create_dir_all(&workspace_a).unwrap();
        fs::create_dir_all(&workspace_b).unwrap();

        let (info, shutdown_tx, server) = spawn_daemon(&runtime_dir).await;
        let (mux_a, ctrl_a, hello_a) =
            connect_client(&runtime_dir, &info, "client-a", features).await;
        let (mux_b, ctrl_b, hello_b) =
            connect_client(&runtime_dir, &info, "client-b", features).await;

        Self {
            root,
            runtime_dir,
            workspace_a,
            workspace_b,
            info,
            mux_a,
            ctrl_a,
            hello_a,
            mux_b,
            ctrl_b,
            hello_b,
            shutdown_tx: Some(shutdown_tx),
            server: Some(server),
            next_id: 1,
        }
    }

    pub async fn watch(
        mux: &MuxClient,
        root: &Path,
        watch_plugins: bool,
    ) -> (MuxStream, WorkspaceAccess) {
        let mut stream = mux.open_stream(StreamKind::Workspace, 0).await.unwrap();
        write_frame(
            &mut stream,
            &WorkspaceRequest {
                workspace_root: root.display().to_string(),
                action: "watch".into(),
                watch_plugins,
                ..Default::default()
            },
            &mut Vec::new(),
        )
        .await
        .unwrap();
        let state = tokio::time::timeout(
            Duration::from_secs(5),
            read_frame::<_, WorkspaceAccess>(&mut stream, &mut Vec::new()),
        )
        .await
        .expect("workspace watch timeout")
        .unwrap()
        .unwrap();
        (stream, state)
    }

    pub async fn rpc(
        stream: &mut MuxStream,
        id: u64,
        payload: control_envelope::Payload,
    ) -> control_envelope::Payload {
        write_frame(
            stream,
            &ControlEnvelope {
                id,
                payload: Some(payload),
            },
            &mut Vec::new(),
        )
        .await
        .unwrap();
        let reply = tokio::time::timeout(
            Duration::from_secs(5),
            read_frame::<_, ControlEnvelope>(stream, &mut Vec::new()),
        )
        .await
        .expect("control rpc timeout")
        .unwrap()
        .unwrap();
        reply.payload.expect("control reply payload")
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// 关闭当前服务，保留用户目录，以一个新客户端和一个旧客户端重连。
    pub async fn restart(&mut self) -> io::Result<()> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(server) = self.server.take() {
            server.await.map_err(io::Error::other)??;
        }
        let (info, tx, server) = spawn_daemon(&self.runtime_dir).await;
        self.info = info;
        self.shutdown_tx = Some(tx);
        self.server = Some(server);
        (self.mux_a, self.ctrl_a, self.hello_a) = connect_client(
            &self.runtime_dir,
            &self.info,
            "new-client",
            &[harnix_protocol::FEATURE_PLUGIN_CATALOG_V1.into()],
        )
        .await;
        (self.mux_b, self.ctrl_b, self.hello_b) =
            connect_client(&self.runtime_dir, &self.info, "legacy-client", &[]).await;
        Ok(())
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(srv) = self.server.take() {
            let _ = srv.await;
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Drop for PluginHarness {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn spawn_daemon(
    runtime_dir: &Path,
) -> (
    RuntimeInfo,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<io::Result<()>>,
) {
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let rt_clone = runtime_dir.to_path_buf();
    let server = tokio::spawn(async move {
        run_daemon_until(
            DaemonConfig {
                runtime_dir: rt_clone,
                exit_with_clients: false,
            },
            Some(ready_tx),
            Some(shutdown_rx),
        )
        .await
    });
    let info = ready_rx.await.expect("daemon ready");
    (info, shutdown_tx, server)
}

async fn connect_client(
    runtime_dir: &Path,
    info: &RuntimeInfo,
    client_id: &str,
    features: &[String],
) -> (MuxClient, MuxStream, HelloResp) {
    let token = fs::read_to_string(runtime_dir.join(TOKEN_FILENAME))
        .expect("token file")
        .trim()
        .to_string();
    let mux = match info.endpoint_kind {
        EndpointKind::UnixSocket => {
            #[cfg(unix)]
            {
                let stream = tokio::net::UnixStream::connect(&info.endpoint)
                    .await
                    .expect("connect uds");
                MuxClient::connect(stream)
            }
            #[cfg(not(unix))]
            panic!("unix socket unsupported");
        }
        EndpointKind::TcpLoopback => {
            let stream = tokio::net::TcpStream::connect(&info.endpoint)
                .await
                .expect("connect tcp");
            MuxClient::connect(stream)
        }
    };
    let (ctrl, hello) = mux
        .open_control_with_features(client_id, "0.3.2", &token, features)
        .await
        .expect("hello handshake");
    (mux, ctrl, hello)
}
impl PluginHarness {
    pub fn root_a(&self) -> String {
        self.workspace_a
            .canonicalize()
            .unwrap()
            .display()
            .to_string()
    }
    pub async fn send(&mut self, p: control_envelope::Payload) -> control_envelope::Payload {
        let id = self.alloc_id();
        Self::rpc(&mut self.ctrl_a, id, p).await
    }
    pub async fn catalog(&mut self) -> harnix_protocol::PluginCatalogResp {
        use control_envelope::Payload as P;
        match self
            .send(P::PluginCatalogReq(harnix_protocol::PluginCatalogReq {
                workspace_root: self.root_a(),
                known_revision: None,
            }))
            .await
        {
            P::PluginCatalogResp(c) => c,
            r => panic!("目录请求失败 {r:?}"),
        }
    }
    pub async fn install(&mut self, source: &Path, id: &str) {
        use control_envelope::Payload as P;
        let local_proof = fs::read_to_string(self.runtime_dir.join("plugin-import.token"))
            .unwrap()
            .trim()
            .to_string();
        let workspace_root = self.root_a();
        let rev = self.catalog().await.revision;
        let req = harnix_protocol::PluginPreviewReq {
            workspace_root: workspace_root.clone(),
            source_dir: source.display().to_string(),
            local_proof: local_proof.clone(),
        };
        let preview = match self.send(P::PluginPreviewReq(req)).await {
            P::PluginPreviewResp(x) => x,
            r => panic!("预览失败 {r:?}"),
        };
        assert!(!preview.runs_external_code);
        let req = harnix_protocol::PluginApplyReq {
            workspace_root,
            action: "install_enable".into(),
            ticket: preview.ticket,
            request_id: id.into(),
            expected_revision: Some(rev),
            local_proof,
            ..Default::default()
        };
        match self.send(P::PluginApplyReq(req)).await {
            P::PluginApplyResp(x) => assert!(x.enabled, "{x:?}"),
            r => panic!("安装失败 {r:?}"),
        };
    }
}
impl PluginHarness {
    pub async fn attach_observer(&self, root: &Path) -> io::Result<(MuxClient, MuxStream)> {
        let (mux, ctrl, _) = connect_client(
            &self.runtime_dir,
            &self.info,
            "observer",
            &[
                harnix_protocol::FEATURE_PLUGIN_CATALOG_V1.into(),
                harnix_protocol::FEATURE_PLUGIN_DISTRIBUTION_V1.into(),
            ],
        )
        .await;
        let (watch, state) = Self::watch(&mux, root, true).await;
        assert_ne!(state.writer_id, state.client_id);
        drop(ctrl);
        Ok((mux, watch))
    }
    pub async fn restart_distribution(&mut self) -> io::Result<()> {
        self.restart().await?;
        let both = [
            harnix_protocol::FEATURE_PLUGIN_CATALOG_V1.into(),
            harnix_protocol::FEATURE_PLUGIN_DISTRIBUTION_V1.into(),
        ];
        (self.mux_a, self.ctrl_a, self.hello_a) =
            connect_client(&self.runtime_dir, &self.info, "a", &both).await;
        (self.mux_b, self.ctrl_b, self.hello_b) =
            connect_client(&self.runtime_dir, &self.info, "b", &both).await;
        Ok(())
    }
}
impl PluginHarness {
    pub async fn reconnect_a(&mut self, features: &[String]) -> MuxStream {
        (self.mux_a, self.ctrl_a, self.hello_a) =
            connect_client(&self.runtime_dir, &self.info, "client-a", features).await;
        let (mut watch, mut state) = Self::watch(&self.mux_a, &self.workspace_a, true).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while state.writer_id != 0 && state.writer_id != state.client_id {
                state = read_frame::<_, WorkspaceAccess>(&mut watch, &mut Vec::new())
                    .await
                    .unwrap()
                    .unwrap();
            }
        })
        .await
        .unwrap();
        if state.writer_id == 0 {
            let mut s = self
                .mux_a
                .open_stream(StreamKind::Workspace, 0)
                .await
                .unwrap();
            write_frame(
                &mut s,
                &WorkspaceRequest {
                    workspace_root: self.root_a(),
                    action: "request".into(),
                    ..Default::default()
                },
                &mut Vec::new(),
            )
            .await
            .unwrap();
            let granted = read_frame::<_, WorkspaceAccess>(&mut s, &mut Vec::new())
                .await
                .unwrap()
                .unwrap();
            assert!(
                granted.error.is_empty() && granted.writer_id == state.client_id,
                "{granted:?}"
            );
        }
        watch
    }
}
