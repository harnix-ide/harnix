//! P2 声明式插件 UI 服务端端到端测试（双窗口只读、控制权交接、私有表单隔离、幂等去重、陈旧实例拒绝与故障恢复）。

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use harnix_plugin::ui::{
    UiAction, UiButtonAction, UiSlot, UiViewIdentity, apply_patch, parse_patch_json,
    parse_snapshot_json,
};
use harnix_protocol::{
    ControlEnvelope, FEATURE_PLUGIN_CATALOG_V1, FEATURE_PLUGIN_UI_V1, HelloReq, HelloResp,
    MuxClient, PluginUiActionReq, PluginUiSnapshotReq, StreamKind, WorkspaceAccess,
    WorkspaceRequest, control_envelope::Payload as P, read_frame, write_frame,
};
use harnixd::plugins::RuntimeCapabilities;
use harnixd::plugins::ui::{
    BUILTIN_DEMO_GENERATION, BUILTIN_DEMO_INSTANCE_ID, BUILTIN_DEMO_PLUGIN_ID, DEMO_VIEW_DRAWER,
    DEMO_VIEW_MODAL, DEMO_VIEW_TOAST,
};
use harnixd::{DaemonConfig, run_daemon_until_with_runtimes};
use tokio::net::UnixStream;
use tokio::sync::oneshot;

static NEXT_DIR_ID: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_DIR_ID.fetch_add(1, Ordering::SeqCst);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("harnix-{prefix}-{id}-{ts}"));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

async fn connect_and_hello(
    socket: &PathBuf,
    token: &str,
    client_id: &str,
    features: Vec<String>,
) -> (MuxClient, harnix_protocol::MuxStream, HelloResp) {
    let stream = UnixStream::connect(socket).await.unwrap();
    let mux = MuxClient::connect(stream);
    let mut ctrl = mux.open_stream(StreamKind::Control, 0).await.unwrap();
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        &mut ctrl,
        &HelloReq {
            min_version: 2,
            max_version: 2,
            client_id: client_id.into(),
            client_version: "0.3.2".into(),
            token: token.into(),
            features,
        },
        &mut wbuf,
    )
    .await
    .unwrap();
    let hello: HelloResp = read_frame(&mut ctrl, &mut rbuf).await.unwrap().unwrap();
    assert!(hello.accepted);
    (mux, ctrl, hello)
}

async fn send_ctrl(ctrl: &mut harnix_protocol::MuxStream, id: u64, payload: P) -> P {
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        ctrl,
        &ControlEnvelope {
            id,
            payload: Some(payload),
        },
        &mut wbuf,
    )
    .await
    .unwrap();
    let env: ControlEnvelope = read_frame(ctrl, &mut rbuf).await.unwrap().unwrap();
    env.payload.unwrap()
}

async fn watch_workspace(
    mux: &MuxClient,
    root: &str,
) -> (harnix_protocol::MuxStream, WorkspaceAccess) {
    let mut ws_stream = mux.open_stream(StreamKind::Workspace, 0).await.unwrap();
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        &mut ws_stream,
        &WorkspaceRequest {
            workspace_root: root.into(),
            action: "watch".into(),
            ticket: 0,
            paths: vec![],
            watch_plugins: true,
        },
        &mut wbuf,
    )
    .await
    .unwrap();
    let acc: WorkspaceAccess = read_frame(&mut ws_stream, &mut rbuf)
        .await
        .unwrap()
        .unwrap();
    (ws_stream, acc)
}

async fn send_ws_action(mux: &MuxClient, root: &str, action: &str, ticket: u64) -> WorkspaceAccess {
    let mut s = mux.open_stream(StreamKind::Workspace, 0).await.unwrap();
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        &mut s,
        &WorkspaceRequest {
            workspace_root: root.into(),
            action: action.into(),
            ticket,
            paths: vec![],
            watch_plugins: true,
        },
        &mut wbuf,
    )
    .await
    .unwrap();
    read_frame(&mut s, &mut rbuf).await.unwrap().unwrap()
}

fn demo_action_json(ws: &str, request_id: &str, action_id: &str, revision: u64) -> String {
    serde_json::to_string(&UiAction {
        request_id: request_id.into(),
        identity: UiViewIdentity {
            workspace_id: ws.into(),
            plugin_id: BUILTIN_DEMO_PLUGIN_ID.into(),
            instance_id: BUILTIN_DEMO_INSTANCE_ID.into(),
            generation: BUILTIN_DEMO_GENERATION,
            view_id: DEMO_VIEW_DRAWER.into(),
            revision,
            client_id: None,
        },
        action_id: action_id.into(),
        form_values: BTreeMap::new(),
        selected_ids: vec![],
        readonly_query: false,
    })
    .unwrap()
}

#[tokio::test]
async fn p2_dual_window_private_isolation_dedup_stale_and_fault_recovery() {
    let rt = TempDir::new("p2-rt");
    let ws = TempDir::new("p2-ws");
    let ws_canon = ws.path.canonicalize().unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();

    let (ready_tx, ready_rx) = oneshot::channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let rt_path = rt.path.clone();
    let server = tokio::spawn(async move {
        run_daemon_until_with_runtimes(
            DaemonConfig {
                runtime_dir: rt_path,
                exit_with_clients: false,
            },
            RuntimeCapabilities::p2(),
            Some(ready_tx),
            Some(stop_rx),
        )
        .await
        .unwrap();
    });

    let info = tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .unwrap()
        .unwrap();
    let token = fs::read_to_string(rt.path.join(harnix_protocol::TOKEN_FILENAME))
        .unwrap()
        .trim()
        .to_owned();
    let socket = PathBuf::from(&info.endpoint);

    let feats = vec![
        FEATURE_PLUGIN_CATALOG_V1.to_string(),
        FEATURE_PLUGIN_UI_V1.to_string(),
    ];
    let (mux_a, mut ctrl_a, hello_a) =
        connect_and_hello(&socket, &token, "win-a", feats.clone()).await;
    assert!(hello_a.features.iter().any(|f| f == FEATURE_PLUGIN_UI_V1));
    let (mux_b, mut ctrl_b, _hello_b) = connect_and_hello(&socket, &token, "win-b", feats).await;

    // 未协商 plugin_ui_v1 的连接应被拒绝
    let (_mux_c, mut ctrl_c, hello_c) = connect_and_hello(
        &socket,
        &token,
        "win-legacy",
        vec![FEATURE_PLUGIN_CATALOG_V1.to_string()],
    )
    .await;
    assert!(!hello_c.features.iter().any(|f| f == FEATURE_PLUGIN_UI_V1));
    match send_ctrl(
        &mut ctrl_c,
        1,
        P::PluginUiSnapshotReq(PluginUiSnapshotReq {
            workspace_root: ws_str.clone(),
            plugin_id: String::new(),
            view_id: String::new(),
            known_revision: None,
        }),
    )
    .await
    {
        P::Error(e) => assert_eq!(e.code, "PLUGIN_NOT_NEGOTIATED"),
        other => panic!("expected PLUGIN_NOT_NEGOTIATED, got {other:?}"),
    }

    let (ws_a, _acc_watch_a) = watch_workspace(&mux_a, &ws_str).await;
    let (ws_b, _acc_watch_b) = watch_workspace(&mux_b, &ws_str).await;

    // A 拿走控制权（watch 时默认无人持有，若已有则 request），B 为只读观察窗口
    let acc_a = if _acc_watch_a.writer_id == _acc_watch_a.client_id {
        _acc_watch_a
    } else {
        send_ws_action(&mux_a, &ws_str, "request", 0).await
    };
    assert_eq!(acc_a.client_id, acc_a.writer_id);

    // 两个窗口都可以读取 4 个共享槽位快照
    let snap_a = match send_ctrl(
        &mut ctrl_a,
        10,
        P::PluginUiSnapshotReq(PluginUiSnapshotReq {
            workspace_root: ws_str.clone(),
            plugin_id: String::new(),
            view_id: String::new(),
            known_revision: None,
        }),
    )
    .await
    {
        P::PluginUiSnapshotResp(r) => r,
        other => panic!("expected snapshot resp, got {other:?}"),
    };
    assert_eq!(snap_a.snapshots_json.len(), 4);
    let parsed_snaps: Vec<_> = snap_a
        .snapshots_json
        .iter()
        .map(|s| parse_snapshot_json(s).unwrap())
        .collect();
    assert!(parsed_snaps.iter().any(|s| s.slot == UiSlot::DrawerTab));
    assert!(
        parsed_snaps
            .iter()
            .any(|s| s.slot == UiSlot::SidebarSection)
    );
    assert!(parsed_snaps.iter().any(|s| s.slot == UiSlot::StatusbarItem));
    assert!(parsed_snaps.iter().any(|s| s.slot == UiSlot::AgentToolCard));

    // 只读窗口 B 提交动作被拒绝
    match send_ctrl(
        &mut ctrl_b,
        11,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "b-ro-1".into(),
            action_json: demo_action_json(&ws_str, "b-ro-1", "increment", 1),
        }),
    )
    .await
    {
        P::Error(e) => assert_eq!(e.code, "WORKSPACE_READ_ONLY"),
        other => panic!("expected WORKSPACE_READ_ONLY, got {other:?}"),
    }

    // 窗口 A 执行 increment，应返回有效增量补丁
    let drawer_v1 = parsed_snaps
        .iter()
        .find(|s| s.identity.view_id == DEMO_VIEW_DRAWER)
        .unwrap()
        .clone();
    let inc_resp = match send_ctrl(
        &mut ctrl_a,
        12,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "inc-1".into(),
            action_json: demo_action_json(&ws_str, "inc-1", "increment", 1),
        }),
    )
    .await
    {
        P::PluginUiActionResp(r) => r,
        other => panic!("expected action resp, got {other:?}"),
    };
    assert!(inc_resp.accepted);
    let patch = parse_patch_json(&inc_resp.patch_json).unwrap();
    let drawer_v2 = apply_patch(&drawer_v1, &patch).unwrap();
    assert_eq!(drawer_v2.identity.revision, 2);

    // 重复 request_id + 相同载荷 -> 幂等返回相同结果（不再次递增）
    let inc_dup = match send_ctrl(
        &mut ctrl_a,
        13,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "inc-1".into(),
            action_json: demo_action_json(&ws_str, "inc-1", "increment", 1),
        }),
    )
    .await
    {
        P::PluginUiActionResp(r) => r,
        other => panic!("expected dedup resp, got {other:?}"),
    };
    assert_eq!(inc_dup.patch_json, inc_resp.patch_json);

    // 重复 request_id + 不同载荷 -> REQUEST_CONFLICT
    match send_ctrl(
        &mut ctrl_a,
        14,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "inc-1".into(),
            action_json: demo_action_json(&ws_str, "inc-1", "open_modal", 1),
        }),
    )
    .await
    {
        P::Error(e) => assert_eq!(e.code, "REQUEST_CONFLICT"),
        other => panic!("expected REQUEST_CONFLICT, got {other:?}"),
    }

    // 陈旧 generation 动作 -> PLUGIN_STALE
    let stale_json = serde_json::to_string(&UiAction {
        request_id: "stale-1".into(),
        identity: UiViewIdentity {
            workspace_id: ws_str.clone(),
            plugin_id: BUILTIN_DEMO_PLUGIN_ID.into(),
            instance_id: BUILTIN_DEMO_INSTANCE_ID.into(),
            generation: 999,
            view_id: DEMO_VIEW_DRAWER.into(),
            revision: 2,
            client_id: None,
        },
        action_id: "increment".into(),
        form_values: BTreeMap::new(),
        selected_ids: vec![],
        readonly_query: false,
    })
    .unwrap();
    match send_ctrl(
        &mut ctrl_a,
        15,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "stale-1".into(),
            action_json: stale_json,
        }),
    )
    .await
    {
        P::Error(e) => assert_eq!(e.code, "PLUGIN_STALE"),
        other => panic!("expected PLUGIN_STALE, got {other:?}"),
    }

    // 窗口 A 打开私有 ModalForm/Toast，窗口 B 读取快照时绝不能看到 A 的私有视图
    let modal_resp = match send_ctrl(
        &mut ctrl_a,
        16,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "modal-open-a".into(),
            action_json: demo_action_json(&ws_str, "modal-open-a", "open_modal", 2),
        }),
    )
    .await
    {
        P::PluginUiActionResp(r) => r,
        other => panic!("expected modal resp, got {other:?}"),
    };
    assert!(!modal_resp.private_modal_json.is_empty());
    assert!(!modal_resp.private_toast_json.is_empty());

    let snap_a_with_modal = match send_ctrl(
        &mut ctrl_a,
        17,
        P::PluginUiSnapshotReq(PluginUiSnapshotReq {
            workspace_root: ws_str.clone(),
            plugin_id: String::new(),
            view_id: String::new(),
            known_revision: None,
        }),
    )
    .await
    {
        P::PluginUiSnapshotResp(r) => r,
        other => panic!("expected snap A, got {other:?}"),
    };
    assert!(
        snap_a_with_modal
            .snapshots_json
            .iter()
            .any(|s| s.contains(DEMO_VIEW_MODAL))
    );
    assert!(
        snap_a_with_modal
            .snapshots_json
            .iter()
            .any(|s| s.contains(DEMO_VIEW_TOAST))
    );

    let snap_b = match send_ctrl(
        &mut ctrl_b,
        18,
        P::PluginUiSnapshotReq(PluginUiSnapshotReq {
            workspace_root: ws_str.clone(),
            plugin_id: String::new(),
            view_id: String::new(),
            known_revision: None,
        }),
    )
    .await
    {
        P::PluginUiSnapshotResp(r) => r,
        other => panic!("expected snap B, got {other:?}"),
    };
    assert_eq!(snap_b.snapshots_json.len(), 4);
    assert!(
        !snap_b
            .snapshots_json
            .iter()
            .any(|s| s.contains(DEMO_VIEW_MODAL))
    );
    assert!(
        !snap_b
            .snapshots_json
            .iter()
            .any(|s| s.contains(DEMO_VIEW_TOAST))
    );

    // 模拟单槽位故障 -> 只有 drawer_inspector 进入 degraded，statusbar 正常；控制权交给 B 后 B 可恢复重载
    let fault_resp = match send_ctrl(
        &mut ctrl_a,
        19,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "fault-a".into(),
            action_json: demo_action_json(&ws_str, "fault-a", "trigger_fault", 2),
        }),
    )
    .await
    {
        P::PluginUiActionResp(r) => r,
        other => panic!("expected fault resp, got {other:?}"),
    };
    let fault_snap = parse_snapshot_json(&fault_resp.snapshot_json).unwrap();
    assert!(fault_snap.degraded.is_some());

    let req_b = send_ws_action(&mux_b, &ws_str, "request", 0).await;
    let _acc_a_accept = send_ws_action(&mux_a, &ws_str, "accept", req_b.ticket).await;
    let (_, acc_b) = watch_workspace(&mux_b, &ws_str).await;
    assert_eq!(acc_b.client_id, acc_b.writer_id);

    let reload_resp = match send_ctrl(
        &mut ctrl_b,
        20,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "reload-b".into(),
            action_json: demo_action_json(&ws_str, "reload-b", "reload_view", 3),
        }),
    )
    .await
    {
        P::PluginUiActionResp(r) => r,
        other => panic!("expected reload resp, got {other:?}"),
    };
    let reload_snap = parse_snapshot_json(&reload_resp.snapshot_json).unwrap();
    assert!(reload_snap.degraded.is_none());

    // 语义动作返回受控客户端效果
    let effect_resp = match send_ctrl(
        &mut ctrl_b,
        21,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "effect-b".into(),
            action_json: demo_action_json(&ws_str, "effect-b", "open_file_action", 4),
        }),
    )
    .await
    {
        P::PluginUiActionResp(r) => r,
        other => panic!("expected effect resp, got {other:?}"),
    };
    let effect: UiButtonAction = serde_json::from_str(&effect_resp.client_effect_json).unwrap();
    assert_eq!(
        effect,
        UiButtonAction::OpenFile {
            path: "src/lib.rs".into(),
            line: Some(1),
        }
    );

    drop(ws_a);
    drop(ws_b);
    let _ = stop_tx.send(());
    server.await.unwrap();
}

#[test]
fn ui_replay_is_bound_to_connection_and_full_payload() {
    let host = harnixd::plugins::ui::PluginUiHost::new();
    let mut ctx = harnixd::plugins::RequestContext {
        user_id: "u".into(),
        client_id: 11,
        workspace_root: "/ws".into(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let mut req = PluginUiActionReq {
        workspace_root: "/ws".into(),
        request_id: "shared-id".into(),
        action_json: demo_action_json("/ws", "shared-id", "open_modal", 1),
    };
    let first = host.handle_action(&ctx, &req).unwrap();
    assert_eq!(
        parse_snapshot_json(&first.private_modal_json)
            .unwrap()
            .identity
            .client_id,
        Some(11)
    );
    ctx.client_id = 12;
    let next = host.handle_action(&ctx, &req).unwrap();
    assert_eq!(
        parse_snapshot_json(&next.private_modal_json)
            .unwrap()
            .identity
            .client_id,
        Some(12)
    );
    let mut action: UiAction = serde_json::from_str(&req.action_json).unwrap();
    action.identity.revision += 1;
    req.action_json = serde_json::to_string(&action).unwrap();
    assert_eq!(
        host.handle_action(&ctx, &req).unwrap_err().code,
        "REQUEST_CONFLICT"
    );
}

#[test]
fn private_notes_stay_with_their_author_and_stale_actions_fail() {
    let host = harnixd::plugins::ui::PluginUiHost::new();
    let mut ctx = harnixd::plugins::RequestContext {
        user_id: "u".into(),
        client_id: 11,
        workspace_root: "/ws".into(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let open = |id: &str| PluginUiActionReq {
        workspace_root: "/ws".into(),
        request_id: id.into(),
        action_json: demo_action_json("/ws", id, "open_modal", 1),
    };
    let resp = host.handle_action(&ctx, &open("a")).unwrap();
    let action = UiAction {
        request_id: "save".into(),
        identity: parse_snapshot_json(&resp.private_modal_json)
            .unwrap()
            .identity,
        action_id: "submit_modal".into(),
        form_values: BTreeMap::from([("note".into(), "PRIVATE_NOTE".into())]),
        selected_ids: vec![],
        readonly_query: false,
    };
    let saved = host
        .handle_action(
            &ctx,
            &PluginUiActionReq {
                workspace_root: "/ws".into(),
                request_id: "save".into(),
                action_json: serde_json::to_string(&action).unwrap(),
            },
        )
        .unwrap();
    assert!(!saved.snapshot_json.contains("PRIVATE_NOTE"));
    assert!(
        host.handle_action(&ctx, &open("b"))
            .unwrap()
            .private_modal_json
            .contains("PRIVATE_NOTE")
    );
    ctx.client_id = 12;
    assert!(
        !host
            .handle_action(&ctx, &open("c"))
            .unwrap()
            .private_modal_json
            .contains("PRIVATE_NOTE")
    );
    let mut stale = open("d");
    let mut action: UiAction = serde_json::from_str(&stale.action_json).unwrap();
    action.identity.revision = 999;
    stale.action_json = serde_json::to_string(&action).unwrap();
    assert_eq!(
        host.handle_action(&ctx, &stale).unwrap_err().code,
        "PLUGIN_STALE"
    );
}

#[test]
fn external_view_rejects_rollbacks_and_unhandled_actions() {
    use harnix_plugin::ui::{SemanticTone, UiNode, UiPrimitive, UiViewSnapshot};
    let host = harnixd::plugins::ui::PluginUiHost::new();
    let ctx = harnixd::plugins::RequestContext {
        user_id: "u".into(),
        client_id: 11,
        workspace_root: "/ws".into(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let mut action: UiAction =
        serde_json::from_str(&demo_action_json("/ws", "a", "save", 2)).unwrap();
    action.identity.plugin_id = "acme.review".into();
    action.identity.instance_id = "review-1".into();
    let mut view = UiViewSnapshot {
        identity: action.identity.clone(),
        slot: UiSlot::DrawerTab,
        title: "Review".into(),
        degraded: None,
        root: UiNode {
            key: "text".into(),
            visible: true,
            primitive: UiPrimitive::Text {
                value: "review".into(),
                tone: SemanticTone::Primary,
                bold: false,
            },
        },
    };
    host.register_view(&ctx.workspace_root, view.clone())
        .unwrap();
    view.identity.revision = 1;
    assert_eq!(
        host.register_view(&ctx.workspace_root, view)
            .unwrap_err()
            .code,
        "PLUGIN_STALE"
    );
    let req = PluginUiActionReq {
        workspace_root: "/ws".into(),
        request_id: "a".into(),
        action_json: serde_json::to_string(&action).unwrap(),
    };
    assert_eq!(
        host.handle_action(&ctx, &req).unwrap_err().code,
        "RUNTIME_UNAVAILABLE"
    );
}
