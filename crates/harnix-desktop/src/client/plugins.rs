use super::*;
use harnix_protocol::{
    ErrorResp, PluginApplyReq, PluginCatalogReq, PluginInvokeReq, PluginPreviewReq,
    PluginRequestStatusReq, PluginUiActionReq, PluginUiSnapshotReq, control_envelope::Payload as P,
};
#[derive(Debug, Clone)]
pub enum PluginRequest {
    Manage(harnix_protocol::PluginManageReq),
    Catalog(PluginCatalogReq),
    Preview(PluginPreviewReq),
    Apply(PluginApplyReq),
    Invoke(PluginInvokeReq),
    Status(PluginRequestStatusReq),
    UiSnapshot(PluginUiSnapshotReq),
    UiAction(PluginUiActionReq),
}

#[derive(Debug, Clone)]
pub struct PluginReply {
    pub epoch: u64,
    pub root: String,
    pub id: String,
    pub result: Result<P, ErrorResp>,
}
impl DaemonClientHandle {
    pub fn request_plugin(&self, epoch: u64, req: PluginRequest) {
        let _ = self
            .cmd_tx
            .send(ClientCommand::Plugin(epoch, Box::new(req)));
    }
}
fn prepare_manage_req(
    mut r: harnix_protocol::PluginManageReq,
    is_remote: bool,
    read_proof: impl FnOnce() -> Result<String, ErrorResp>,
) -> Result<harnix_protocol::PluginManageReq, ErrorResp> {
    r.local_proof.clear();
    if !is_remote && std::path::Path::new(&r.source).is_absolute() {
        r.local_proof = read_proof()?;
    }
    Ok(r)
}
impl PluginRequest {
    fn root_id(&self) -> (&str, &str) {
        match self {
            Self::Manage(r) => (&r.workspace_root, &r.request_id),
            Self::Catalog(r) => (&r.workspace_root, ""),
            Self::Preview(r) => (&r.workspace_root, ""),
            Self::Apply(r) => (&r.workspace_root, &r.request_id),
            Self::Invoke(r) => (&r.workspace_root, &r.request_id),
            Self::Status(r) => (&r.workspace_root, &r.request_id),
            Self::UiSnapshot(r) => (&r.workspace_root, ""),
            Self::UiAction(r) => (&r.workspace_root, &r.request_id),
        }
    }
    fn prepare(self, c: &ActiveConn) -> Result<P, ErrorResp> {
        let proof = || {
            c.plugin_home
                .as_ref()
                .and_then(|dir| std::fs::read_to_string(dir.join("plugin-import.token")).ok())
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| ErrorResp {
                    code: "LOCAL_ONLY".into(),
                    message: "仅已连接本机服务的窗口可以导入插件".into(),
                })
        };
        Ok(match self {
            Self::Manage(r) => P::PluginManageReq(prepare_manage_req(r, c.is_remote, proof)?),
            Self::Catalog(r) => P::PluginCatalogReq(r),
            Self::Preview(mut r) => {
                r.local_proof = proof()?;
                P::PluginPreviewReq(r)
            }
            Self::Apply(mut r) => {
                if matches!(r.action.as_str(), "install" | "install_enable") {
                    r.local_proof = proof()?
                }
                P::PluginApplyReq(r)
            }
            Self::Invoke(r) => P::PluginInvokeReq(r),
            Self::Status(r) => P::PluginRequestStatusReq(r),
            Self::UiSnapshot(r) => P::PluginUiSnapshotReq(r),
            Self::UiAction(r) => P::PluginUiActionReq(r),
        })
    }
}
pub(super) async fn dispatch(
    c: Option<&mut ActiveConn>,
    next_id: &mut u64,
    epoch: u64,
    request: PluginRequest,
) -> PluginReply {
    let (root, id) = request.root_id();
    let (root, id) = (root.to_owned(), id.to_owned());
    let result = async {
        let c = c
            .filter(|c| c.plugin_epoch == Some(epoch))
            .ok_or_else(|| ErrorResp {
                code: "PLUGIN_STALE".into(),
                message: "工作区连接已变化，请重新选择插件".into(),
            })?;
        let payload = request.prepare(c)?;
        match send_control_envelope(&mut c.ctrl, next_id, payload).await {
            Ok(P::Error(err)) => Err(err),
            Ok(reply) => Ok(reply),
            Err(message) => Err(ErrorResp {
                code: "RESULT_UNKNOWN".into(),
                message,
            }),
        }
    }
    .await;
    PluginReply {
        epoch,
        root,
        id,
        result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_manage_clears_local_proof_and_allows_host_path() {
        let req = harnix_protocol::PluginManageReq {
            source: "/srv/approved/plugin".into(),
            local_proof: "leak".into(),
            ..Default::default()
        };
        let mut read_called = false;
        let out = prepare_manage_req(req, true, || {
            read_called = true;
            Ok("local-secret".into())
        })
        .unwrap();
        assert!(out.local_proof.is_empty());
        assert!(!read_called);

        let local = harnix_protocol::PluginManageReq {
            source: "/local/plugin".into(),
            ..Default::default()
        };
        let out_local = prepare_manage_req(local, false, || Ok("local-secret".into())).unwrap();
        assert_eq!(out_local.local_proof, "local-secret");
    }
}
