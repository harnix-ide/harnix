use super::*;
use harnix_protocol::{WorkspaceAccess, WorkspaceRequest};
use tokio::sync::oneshot;

// 文件操作结束时释放发送端，后台任务随即通知服务端允许交接。
pub(crate) type LocalPermit = oneshot::Sender<()>;
pub(super) type Reply = mpsc::Sender<Result<LocalPermit, String>>;

impl DaemonClientHandle {
    pub(crate) fn workspace_request(&self, epoch: u64, req: WorkspaceRequest) {
        let _ = self.cmd_tx.send(ClientCommand::Workspace {
            epoch,
            req,
            reply: None,
        });
    }

    pub(crate) fn local_write(&self, root: String, paths: &[&Path]) -> Result<LocalPermit, String> {
        let paths = paths
            .iter()
            .map(|path| path.to_str().map(String::from).ok_or("无法核对文件路径"))
            .collect::<Result<_, _>>()?;
        let (tx, rx) = mpsc::channel();
        let req = WorkspaceRequest {
            action: "local_write".into(),
            workspace_root: root,
            paths,
            ..Default::default()
        };
        self.cmd_tx
            .send(ClientCommand::Workspace {
                epoch: 0,
                req,
                reply: Some(tx),
            })
            .map_err(|_| "服务端未连接")?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "未收到写入许可，请检查本机连接")?
    }
}

async fn open(
    mux: MuxClient,
    req: &WorkspaceRequest,
) -> Result<(MuxStream, WorkspaceAccess), String> {
    let mut stream = mux
        .open_stream(StreamKind::Workspace, 0)
        .await
        .map_err(|e| e.to_string())?;
    write_frame(&mut stream, req, &mut Vec::new())
        .await
        .map_err(|e| e.to_string())?;
    let access = read_frame::<_, WorkspaceAccess>(&mut stream, &mut Vec::new())
        .await
        .map_err(|e| e.to_string())?
        .ok_or("服务端未返回控制权，请检查版本")?;
    if !access.error.is_empty() {
        return Err(access.error);
    }
    Ok((stream, access))
}

// 使用本机传输或直连 SFTP 写文件时，持有对应工作区的许可直到操作结束。
pub(super) async fn transfer_permit(
    mux: &MuxClient,
    root: &str,
    dest: &Path,
) -> Result<MuxStream, String> {
    let request = WorkspaceRequest {
        workspace_root: root.into(),
        paths: vec![dest.to_str().ok_or("无法核对目标路径")?.to_string()],
        action: "local_write".into(),
        ..Default::default()
    };
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), open(mux.clone(), &request))
        .await
        .map_err(|_| "等待写入许可超时")??;
    Ok(stream)
}

pub(super) async fn run(
    mux: MuxClient,
    epoch: u64,
    req: WorkspaceRequest,
    reply: Option<Reply>,
    events: mpsc::Sender<ClientEvent>,
) {
    let watch = req.action == "watch";
    let result = tokio::time::timeout(Duration::from_secs(5), open(mux, &req))
        .await
        .unwrap_or_else(|_| Err("等待工作区控制权超时".into()));
    if let Some(reply) = reply {
        match result {
            Ok((mut stream, _)) => {
                let (tx, rx) = oneshot::channel();
                let _ = reply.send(Ok(tx));
                let _ = rx.await;
                let _ =
                    write_frame(&mut stream, &WorkspaceRequest::default(), &mut Vec::new()).await;
            }
            Err(e) => {
                let _ = reply.send(Err(e));
            }
        }
        return;
    }
    let error = match result {
        Ok((mut stream, mut state)) if watch => {
            let mut buf = Vec::new();
            loop {
                if events.send(ClientEvent::Workspace(epoch, state)).is_err() {
                    return;
                }
                match read_frame(&mut stream, &mut buf).await {
                    Ok(Some(next)) => state = next,
                    _ => break "工作区控制权同步已断开".to_owned(),
                }
            }
        }
        Ok(_) => return,
        Err(e) => e,
    };
    let event = if watch {
        ClientEvent::Workspace(
            epoch,
            WorkspaceAccess {
                error,
                ..Default::default()
            },
        )
    } else {
        ClientEvent::BackendError(error)
    };
    let _ = events.send(event);
}
