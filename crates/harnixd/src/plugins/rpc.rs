//! 服务端插件 RPC 分类、访问控制门控与目录/预览/应用分发（先验协商、再验订阅、再取写许可）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use harnix_protocol::{ErrorResp, PluginRequestStatusResp, control_envelope};

use super::{PluginError, PluginHost, RequestContext, current_host_user};
use crate::access::{Access, Write};

/// 插件控制请求的访问级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginAccess {
    Read,
    Manage,
    Invoke,
}

/// 将插件控制载荷分类为只读、管理或调用；非插件载荷返回 `None`。
pub fn classify(p: &control_envelope::Payload) -> Option<PluginAccess> {
    use control_envelope::Payload as P;
    match p {
        P::PluginCatalogReq(_) | P::PluginRequestStatusReq(_) => Some(PluginAccess::Read),
        P::PluginPreviewReq(_) | P::PluginApplyReq(_) => Some(PluginAccess::Manage),
        P::PluginInvokeReq(_) => Some(PluginAccess::Invoke),
        _ => None,
    }
}

/// 提取插件请求携带的目标 `workspace_root`。
pub fn workspace_root_of(p: &control_envelope::Payload) -> Option<&str> {
    use control_envelope::Payload as P;
    match p {
        P::PluginCatalogReq(r) => Some(&r.workspace_root),
        P::PluginPreviewReq(r) => Some(&r.workspace_root),
        P::PluginApplyReq(r) => Some(&r.workspace_root),
        P::PluginInvokeReq(r) => Some(&r.workspace_root),
        P::PluginRequestStatusReq(r) => Some(&r.workspace_root),
        _ => None,
    }
}

/// 统一的插件访问前置检查（顺序：控制流协商 -> 活跃工作区订阅 -> 写许可 `Access::whole(..., false)`）。
pub(crate) fn check_plugin_access(
    access: &Arc<Access>,
    conn_id: u64,
    plugin_negotiated: bool,
    payload: &control_envelope::Payload,
) -> Result<(PluginAccess, PathBuf, Option<Write>), ErrorResp> {
    let Some(kind) = classify(payload) else {
        return Err(ErrorResp {
            code: "UNSUPPORTED_CONTROL".into(),
            message: "非插件控制消息".into(),
        });
    };
    if !plugin_negotiated {
        return Err(ErrorResp {
            code: "PLUGIN_NOT_NEGOTIATED".into(),
            message: "当前控制流未协商 plugin_catalog_v1 能力".into(),
        });
    }
    let root_raw = workspace_root_of(payload).unwrap_or("");
    let canon_root = access
        .watched_root(conn_id, root_raw)
        .map_err(|msg| ErrorResp {
            code: "WORKSPACE_NOT_WATCHED".into(),
            message: msg,
        })?;
    let permit = match kind {
        PluginAccess::Read => None,
        PluginAccess::Manage | PluginAccess::Invoke => {
            let w = access
                .whole(conn_id, root_raw, false)
                .map_err(|msg| ErrorResp {
                    code: "WORKSPACE_READ_ONLY".into(),
                    message: msg,
                })?;
            Some(w)
        }
    };
    Ok((kind, canon_root, permit))
}

/// 服务端已通过访问控制门控后的插件 RPC 分发（目录、预览、取消与应用）。
/// 注意：预览和取消返回后立即释放写许可，等待确认期间允许正常控制权交接。
pub(crate) fn handle_plugin_payload(
    plugins: Option<&Arc<PluginHost>>,
    access: &Arc<Access>,
    conn_id: u64,
    canon_root: &Path,
    payload: control_envelope::Payload,
) -> control_envelope::Payload {
    use control_envelope::Payload as P;
    let Some(host) = plugins else {
        return P::Error(ErrorResp {
            code: "PLUGIN_HOST_UNAVAILABLE".into(),
            message: "插件宿主初始化失败，当前处于降级模式（编辑器和内置功能不受影响）".into(),
        });
    };

    let ctx = RequestContext {
        user_id: current_host_user(),
        client_id: conn_id,
        workspace_root: canon_root.to_path_buf(),
        catalog_revision: host.snapshot(canon_root).revision,
        control_generation: access.control_generation(canon_root),
    };

    match payload {
        P::PluginCatalogReq(req) => {
            P::PluginCatalogResp(host.catalog_proto(canon_root, req.known_revision))
        }
        P::PluginPreviewReq(req) => {
            if let Err(err) = host.verify_local_proof(&req.local_proof) {
                return plugin_err_payload(err);
            }
            match host.preview(&ctx, Path::new(&req.source_dir)) {
                Ok(preview) => P::PluginPreviewResp(PluginHost::preview_to_proto(preview)),
                Err(err) => plugin_err_payload(err),
            }
        }
        P::PluginApplyReq(req) => {
            if matches!(req.action.as_str(), "install" | "install_enable")
                && let Err(err) = host.verify_local_proof(&req.local_proof)
            {
                return plugin_err_payload(err);
            }
            match host.apply(&ctx, &req) {
                Ok(resp) => P::PluginApplyResp(resp),
                Err(err) => plugin_err_payload(err),
            }
        }
        P::PluginRequestStatusReq(_req) => P::PluginRequestStatusResp(PluginRequestStatusResp {
            state: "unknown".into(),
            apply: None,
            invoke: None,
            error_code: String::new(),
            error_message: String::new(),
        }),
        P::PluginInvokeReq(_) => P::Error(ErrorResp {
            code: "PLUGIN_INVOKE_UNAVAILABLE".into(),
            message: "插件会话调用尚未接入".into(),
        }),
        _ => P::Error(ErrorResp {
            code: "UNSUPPORTED_CONTROL".into(),
            message: "非插件控制消息".into(),
        }),
    }
}

fn plugin_err_payload(err: PluginError) -> control_envelope::Payload {
    control_envelope::Payload::Error(ErrorResp {
        code: err.code,
        message: err.message,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use harnix_protocol::{
        PluginApplyReq, PluginCatalogReq, PluginInvokeReq, PluginPreviewReq, PluginTarget,
        WorkspaceRequest, control_envelope::Payload as P,
    };

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!(
                "harnix-plugin-rpc-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct FakeCounters {
        file_writes: AtomicUsize,
        model_requests: AtomicUsize,
    }

    impl FakeCounters {
        fn new() -> Self {
            Self {
                file_writes: AtomicUsize::new(0),
                model_requests: AtomicUsize::new(0),
            }
        }
        fn dispatch(
            &self,
            access: &Arc<Access>,
            conn_id: u64,
            negotiated: bool,
            payload: &P,
        ) -> Result<(), ErrorResp> {
            let (kind, _root, _permit) = check_plugin_access(access, conn_id, negotiated, payload)?;
            match kind {
                PluginAccess::Read => {}
                PluginAccess::Manage => {
                    self.file_writes.fetch_add(1, Ordering::SeqCst);
                }
                PluginAccess::Invoke => {
                    self.model_requests.fetch_add(1, Ordering::SeqCst);
                }
            }
            Ok(())
        }
    }

    #[test]
    fn watch_required() {
        let tmp = TempDir::new("watch-required");
        let root = tmp.path().display().to_string();
        let access = Arc::new(Access::default());
        let unsubscribed = 11u64;
        access.connect(unsubscribed);
        access.mark_plugin_negotiated(unsubscribed);

        assert!(access.watched_root(unsubscribed, &root).is_err());

        let counters = FakeCounters::new();
        let cat = P::PluginCatalogReq(PluginCatalogReq {
            workspace_root: root.clone(),
            known_revision: None,
        });
        let err = counters
            .dispatch(&access, unsubscribed, true, &cat)
            .unwrap_err();
        assert_eq!(err.code, "WORKSPACE_NOT_WATCHED");
        // 未订阅调用绝不能把连接自动加入工作区
        assert!(access.watched_root(unsubscribed, &root).is_err());

        // 同一连接另开未协商的控制流同样被拦截
        let _w = access.register_watch_for_test(unsubscribed, &root).unwrap();
        let unneg = counters
            .dispatch(&access, unsubscribed, false, &cat)
            .unwrap_err();
        assert_eq!(unneg.code, "PLUGIN_NOT_NEGOTIATED");
        assert_eq!(
            (
                counters.file_writes.load(Ordering::SeqCst),
                counters.model_requests.load(Ordering::SeqCst),
            ),
            (0, 0)
        );
    }

    #[test]
    fn nested_writer() {
        let tmp = TempDir::new("nested-writer");
        let child = tmp.path().join("child");
        fs::create_dir_all(&child).unwrap();
        let root_str = tmp.path().display().to_string();
        let child_str = child.display().to_string();

        let access = Arc::new(Access::default());
        let child_writer = 1u64;
        let parent_writer = 2u64;
        access.connect(child_writer);
        access.connect(parent_writer);

        // 子工作区先建立独立写权，再打开父工作区
        let _w_child = access
            .register_watch_for_test(child_writer, &child_str)
            .unwrap();
        let _w_parent = access
            .register_watch_for_test(parent_writer, &root_str)
            .unwrap();

        assert!(access.whole(parent_writer, &root_str, false).is_err());

        let counters = FakeCounters::new();
        let invoke = P::PluginInvokeReq(PluginInvokeReq {
            workspace_root: root_str.clone(),
            command: Some(PluginTarget {
                full_name: "acme.review:check".into(),
                instance: None,
            }),
            args: String::new(),
            role: None,
            request_id: "req-1".into(),
            turn: None,
        });
        let err = counters
            .dispatch(&access, parent_writer, true, &invoke)
            .unwrap_err();
        assert_eq!(err.code, "WORKSPACE_READ_ONLY");
        assert_eq!(
            (
                counters.file_writes.load(Ordering::SeqCst),
                counters.model_requests.load(Ordering::SeqCst),
            ),
            (0, 0)
        );
    }

    #[test]
    fn handover_invalidates_preview() {
        let tmp = TempDir::new("handover");
        let root_str = tmp.path().display().to_string();
        let canon = tmp.path().canonicalize().unwrap();

        let access = Arc::new(Access::default());
        let owner = 1u64;
        let observer = 2u64;
        access.connect(owner);
        access.connect(observer);
        access.mark_plugin_negotiated(owner);
        access.mark_plugin_negotiated(observer);

        let _w_owner = access.register_watch_for_test(owner, &root_str).unwrap();
        let _w_obs = access.register_watch_for_test(observer, &root_str).unwrap();

        let counters = FakeCounters::new();
        let preview = P::PluginPreviewReq(PluginPreviewReq {
            workspace_root: root_str.clone(),
            source_dir: "/tmp/acme.review".into(),
            local_proof: String::new(),
        });
        let apply = P::PluginApplyReq(PluginApplyReq {
            workspace_root: root_str.clone(),
            action: "install_enable".into(),
            ticket: "tkt-1".into(),
            package: None,
            expected_revision: Some(0),
            request_id: "req-apply-1".into(),
            local_proof: String::new(),
        });

        // 旁观者不能管理或调用
        let observer_error = counters
            .dispatch(&access, observer, true, &apply)
            .unwrap_err();
        assert_eq!(observer_error.code, "WORKSPACE_READ_ONLY");
        assert_eq!(
            (
                counters.file_writes.load(Ordering::SeqCst),
                counters.model_requests.load(Ordering::SeqCst),
            ),
            (0, 0)
        );

        // 原持有者预览时拿到许可，但写许可不会增加文件 revision
        let before = access.snapshot_for_test(owner, &canon, true).unwrap();
        assert!(check_plugin_access(&access, owner, true, &preview).is_ok());
        access.notify_plugin_catalog_changed(&canon, 1);
        let after = access.snapshot_for_test(owner, &canon, true).unwrap();
        assert_eq!(before.revision, after.revision);
        assert_eq!(after.plugin_catalog_changed.unwrap().revision, 1);

        // 控制权从 owner 交接给 observer
        let req_state = access
            .process_for_test(
                observer,
                &canon,
                &WorkspaceRequest {
                    action: "request".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let _ = access
            .process_for_test(
                owner,
                &canon,
                &WorkspaceRequest {
                    action: "accept".into(),
                    ticket: req_state.ticket,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(access.control_generation(&canon) >= 1);

        // 交接后原预览者提交应用必须被拒，且零副作用
        let old_owner_error = counters.dispatch(&access, owner, true, &apply).unwrap_err();
        assert_eq!(old_owner_error.code, "WORKSPACE_READ_ONLY");
        assert_eq!(
            (
                counters.file_writes.load(Ordering::SeqCst),
                counters.model_requests.load(Ordering::SeqCst),
            ),
            (0, 0)
        );
    }

    #[test]
    fn rpc_local_proof_and_handover_reacquire_invalidates_ticket() {
        let tmp = TempDir::new("rpc-proof");
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let canon = ws.canonicalize().unwrap();
        let root_str = canon.display().to_string();
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/acme.review");

        let host = Arc::new(PluginHost::open(&home).unwrap());
        let proof = "a".repeat(64);
        host.set_import_proof(proof.clone());

        let access = Arc::new(Access::default());
        let access_notify = Arc::clone(&access);
        let access_gen = Arc::clone(&access);
        host.bind_access_hooks(
            Arc::new(move |r, rev| access_notify.notify_plugin_catalog_changed(r, rev)),
            Arc::new(move |r| access_gen.control_generation(r)),
        );

        let owner = 1u64;
        let peer = 2u64;
        access.connect(owner);
        access.connect(peer);
        access.mark_plugin_negotiated(owner);
        access.mark_plugin_negotiated(peer);
        let _w1 = access.register_watch_for_test(owner, &root_str).unwrap();
        let _w2 = access.register_watch_for_test(peer, &root_str).unwrap();

        // 缺少 local_proof 的预览被拒绝
        let missing = handle_plugin_payload(
            Some(&host),
            &access,
            owner,
            &canon,
            P::PluginPreviewReq(PluginPreviewReq {
                workspace_root: root_str.clone(),
                source_dir: fixture.display().to_string(),
                local_proof: String::new(),
            }),
        );
        match missing {
            P::Error(e) => assert_eq!(e.code, "LOCAL_PROOF_REQUIRED"),
            other => panic!("expected LOCAL_PROOF_REQUIRED, got {other:?}"),
        }

        // 正确 local_proof 预览成功，且预览返回后写许可已释放，允许控制权交接
        let preview_reply = handle_plugin_payload(
            Some(&host),
            &access,
            owner,
            &canon,
            P::PluginPreviewReq(PluginPreviewReq {
                workspace_root: root_str.clone(),
                source_dir: fixture.display().to_string(),
                local_proof: proof.clone(),
            }),
        );
        let ticket = match preview_reply {
            P::PluginPreviewResp(r) => r.ticket,
            other => panic!("expected PluginPreviewResp, got {other:?}"),
        };

        // 原写入者释放控制权再重新获取：控制权代次已递增，旧票据不可复用
        access
            .process_for_test(
                owner,
                &canon,
                &WorkspaceRequest {
                    action: "release".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        access
            .process_for_test(
                owner,
                &canon,
                &WorkspaceRequest {
                    action: "request".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(access.control_generation(&canon) >= 2);

        let stale_apply = handle_plugin_payload(
            Some(&host),
            &access,
            owner,
            &canon,
            P::PluginApplyReq(PluginApplyReq {
                workspace_root: root_str.clone(),
                action: "install_enable".into(),
                ticket,
                package: None,
                expected_revision: Some(0),
                request_id: "req-stale".into(),
                local_proof: proof,
            }),
        );
        match stale_apply {
            P::Error(e) => assert_eq!(e.code, "TICKET_CONTEXT_MISMATCH"),
            other => panic!("expected TICKET_CONTEXT_MISMATCH, got {other:?}"),
        }
    }
}
