//! WASM 启动事件（`activation_events`）自动激活端到端测试。
#![cfg(feature = "wasm-plugins")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use harnix_plugin::{CapabilityGrant, GrantEffect};
use harnix_protocol::{
    ControlEnvelope, FEATURE_PLUGIN_CATALOG_V1, FEATURE_PLUGIN_DISTRIBUTION_V1,
    FEATURE_PLUGIN_UI_V1, FsReadReq, HelloReq, HelloResp, ManageOp, MuxClient, PluginApplyReq,
    PluginCatalogReq, PluginManageReq, PluginPreviewReq, PluginUiSnapshotReq, StreamKind,
    WorkspaceAccess, WorkspaceRequest, control_envelope::Payload as P, read_frame, write_frame,
};
use harnixd::plugins::wasm::{
    language_activation_event, language_from_path, matches_activation_event,
    workspace_contains_safe,
};
use harnixd::plugins::{PluginHost, RequestContext, RuntimeCapabilities, current_host_user};
use harnixd::{DaemonConfig, run_daemon_until_with_runtimes};
use serde_json::json;
use tokio::net::UnixStream;
use tokio::sync::oneshot;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("harnix-{prefix}-{id}-{ts}"));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn minimal_wasm(trap_on_activate: bool) -> Vec<u8> {
    let body = if trap_on_activate {
        "(unreachable)"
    } else {
        "(i32.store (i32.const 64) (i32.const 0)) (i32.const 64)"
    };
    let wat = format!(
        r#"(component
            (core module $m
                (memory (export "mem") 1)
                (global $bump (mut i32) (i32.const 4096))
                (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $bump))
                    (global.set $bump (i32.add (local.get $ptr) (i32.and (i32.add (local.get 3) (i32.const 7)) (i32.const -8))))
                    (local.get $ptr)
                )
                (func (export "activate") (result i32) {body})
                (func (export "deactivate"))
                (func (export "invoke-tool") (param i32 i32 i32 i32 i32 i32) (result i32)
                    (i32.store (i32.const 800) (i32.const 0))
                    (i32.store (i32.const 804) (i32.const 0))
                    (i32.store (i32.const 808) (i32.const 0))
                    (i32.store8 (i32.const 812) (i32.const 0))
                    (i32.store8 (i32.const 816) (i32.const 0))
                    (i32.const 800)
                )
            )
            (core instance $i (instantiate $m))
            (alias core export $i "mem" (core memory $mem))
            (alias core export $i "cabi_realloc" (core func $realloc))
            (type $res (result (error string)))
            (func (export "activate") (result $res) (canon lift (core func $i "activate") (memory $mem)))
            (func (export "deactivate") (canon lift (core func $i "deactivate")))
            (type $tool_call' (record (field "name" string) (field "arguments-json" string) (field "call-id" string)))
            (export $tool_call "tool-call" (type $tool_call'))
            (type $tool_output' (record (field "content" string) (field "is-error" bool) (field "ui-card-json" (option string))))
            (export $tool_output "tool-output" (type $tool_output'))
            (func $invoke_lift (param "req" $tool_call) (result (result $tool_output (error string)))
                (canon lift (core func $i "invoke-tool") (memory $mem) (realloc $realloc))
            )
            (instance $tools_inst (export "invoke-tool" (func $invoke_lift)))
            (export "harnix:plugin/tools@1.0.0" (instance $tools_inst))
        )"#
    );
    wat::parse_str(wat).unwrap()
}

/// 真实 WASM 组件：在 `activate()` 中调用 `host-ui.update-statusbar` 自动发布状态栏徽章。
fn view_publishing_wasm(item_id: &str, badge_text: &str) -> Vec<u8> {
    let iid_len = item_id.len();
    let txt_offset = 192;
    let txt_len = badge_text.len();
    let tone = "success";
    let tone_offset = 320;
    let tone_len = tone.len();
    let wat = format!(
        r#"(component
            (type $res_unit_str (result (error string)))
            (type $host_ui_ty (instance
                (export "update-statusbar" (func
                    (param "item-id" string)
                    (param "text" string)
                    (param "tooltip" (option string))
                    (param "tone" string)
                    (result $res_unit_str)
                ))
            ))
            (import "harnix:plugin/host-ui@1.0.0" (instance $host_ui (type $host_ui_ty)))
            (alias export $host_ui "update-statusbar" (func $update_sb))

            (core module $mem_mod
                (memory (export "mem") 2)
                (global $bump (mut i32) (i32.const 4096))
                (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $bump))
                    (global.set $bump (i32.add (local.get $ptr) (i32.and (i32.add (local.get 3) (i32.const 7)) (i32.const -8))))
                    (local.get $ptr)
                )
            )
            (core instance $mem_inst (instantiate $mem_mod))
            (alias core export $mem_inst "mem" (core memory $mem))
            (alias core export $mem_inst "cabi_realloc" (core func $realloc))
            (core func $lower_sb (canon lower (func $update_sb) (memory $mem) (realloc $realloc)))

            (core module $m
                (import "env" "update_sb" (func $update_sb (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32)))
                (import "env" "mem" (memory 2))
                (data (i32.const 64) "{item_id}")
                (data (i32.const {txt_offset}) "{badge_text}")
                (data (i32.const {tone_offset}) "{tone}")
                (func (export "activate") (result i32)
                    (call $update_sb
                        (i32.const 64) (i32.const {iid_len})
                        (i32.const {txt_offset}) (i32.const {txt_len})
                        (i32.const 0) (i32.const 0) (i32.const 0)
                        (i32.const {tone_offset}) (i32.const {tone_len})
                        (i32.const 512)
                    )
                    (i32.const 512)
                )
                (func (export "deactivate"))
                (func (export "invoke-tool") (param i32 i32 i32 i32 i32 i32) (result i32)
                    (i32.store (i32.const 800) (i32.const 0))
                    (i32.store (i32.const 804) (i32.const 0))
                    (i32.store (i32.const 808) (i32.const 0))
                    (i32.store8 (i32.const 812) (i32.const 0))
                    (i32.store8 (i32.const 816) (i32.const 0))
                    (i32.const 800)
                )
            )
            (core instance $i (instantiate $m (with "env" (instance
                (export "update_sb" (func $lower_sb))
                (export "mem" (memory $mem))
            ))))
            (func (export "activate") (result $res_unit_str) (canon lift (core func $i "activate") (memory $mem)))
            (func (export "deactivate") (canon lift (core func $i "deactivate")))
            (type $tool_call' (record (field "name" string) (field "arguments-json" string) (field "call-id" string)))
            (export $tool_call "tool-call" (type $tool_call'))
            (type $tool_output' (record (field "content" string) (field "is-error" bool) (field "ui-card-json" (option string))))
            (export $tool_output "tool-output" (type $tool_output'))
            (func $invoke_lift (param "req" $tool_call) (result (result $tool_output (error string)))
                (canon lift (core func $i "invoke-tool") (memory $mem) (realloc $realloc))
            )
            (instance $tools_inst (export "invoke-tool" (func $invoke_lift)))
            (export "harnix:plugin/tools@1.0.0" (instance $tools_inst))
        )"#
    );
    wat::parse_str(wat).unwrap()
}

fn install_wasm_plugin(
    host: &PluginHost,
    ws_canon: &Path,
    id: &str,
    activation_events: Vec<&str>,
    wasm_bytes: &[u8],
) {
    let pkg = TempDir::new(&format!("pkg-{id}"));
    fs::write(pkg.0.join("plugin.wasm"), wasm_bytes).unwrap();
    let manifest = json!({
        "schema_version": 1,
        "id": id,
        "name": id,
        "version": "1.0.0",
        "api_version": "^1.0.0",
        "activation_events": activation_events,
        "capabilities": [],
        "contributions": {},
        "runtime": { "wasm": { "entry": "plugin.wasm", "memory_limit_mb": 16, "timeout_ms": 2000 } }
    });
    fs::write(
        pkg.0.join(harnix_plugin::MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let snap = host.snapshot(ws_canon);
    let ctx = RequestContext {
        user_id: current_host_user(),
        client_id: 1,
        workspace_root: ws_canon.to_path_buf(),
        catalog_revision: snap.revision,
        control_generation: 1,
    };
    let prev = host.preview(&ctx, &pkg.0).unwrap();
    host.apply(
        &ctx,
        &PluginApplyReq {
            workspace_root: ws_canon.to_string_lossy().into_owned(),
            action: "install_enable".into(),
            ticket: prev.ticket,
            package: None,
            expected_revision: Some(snap.revision),
            request_id: format!("inst-{id}"),
            local_proof: String::new(),
        },
    )
    .unwrap();
}

async fn connect_hello(
    socket: &PathBuf,
    token: &str,
    client_id: &str,
) -> (MuxClient, harnix_protocol::MuxStream) {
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
            features: vec![
                FEATURE_PLUGIN_CATALOG_V1.into(),
                FEATURE_PLUGIN_UI_V1.into(),
                FEATURE_PLUGIN_DISTRIBUTION_V1.into(),
            ],
        },
        &mut wbuf,
    )
    .await
    .unwrap();
    let hello: HelloResp = read_frame(&mut ctrl, &mut rbuf).await.unwrap().unwrap();
    assert!(hello.accepted);
    (mux, ctrl)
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

async fn watch_ws(mux: &MuxClient, root: &str) -> (harnix_protocol::MuxStream, WorkspaceAccess) {
    let mut s = mux.open_stream(StreamKind::Workspace, 0).await.unwrap();
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        &mut s,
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
    let acc: WorkspaceAccess = read_frame(&mut s, &mut rbuf).await.unwrap().unwrap();
    (s, acc)
}

#[test]
fn activation_helpers_validate_paths_and_languages() {
    let ws = TempDir::new("act-helper-ws");
    let outside = TempDir::new("act-helper-out");
    fs::write(ws.0.join("Cargo.toml"), "[package]\n").unwrap();
    fs::create_dir(ws.0.join(".svn")).unwrap();
    fs::write(outside.0.join("secret.txt"), "nope").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.0.join("secret.txt"), ws.0.join("escape.txt")).unwrap();

    assert!(workspace_contains_safe(&ws.0, "Cargo.toml"));
    assert!(workspace_contains_safe(&ws.0, ".svn"));
    assert!(!workspace_contains_safe(&ws.0, "missing.toml"));
    assert!(!workspace_contains_safe(&ws.0, "../escape"));
    assert!(!workspace_contains_safe(&ws.0, "/etc/passwd"));
    #[cfg(unix)]
    assert!(!workspace_contains_safe(&ws.0, "escape.txt"));

    assert_eq!(language_from_path("src/main.rs"), Some("rust"));
    assert_eq!(language_from_path("web/app.TSX"), Some("typescript"));
    assert_eq!(language_from_path("notes.unknownext"), None);
    assert_eq!(
        language_activation_event("src/lib.go").as_deref(),
        Some("onLanguage:go")
    );
    assert_eq!(
        language_activation_event("Rust").as_deref(),
        Some("onLanguage:rust")
    );
    assert!(matches_activation_event(
        &ws.0,
        "onWorkspaceContains:.svn",
        "onWorkspaceOpen"
    ));
    assert!(!matches_activation_event(
        &ws.0,
        "onWorkspaceContains:missing.toml",
        "onWorkspaceOpen"
    ));
}

#[tokio::test]
async fn auto_activation_handles_startup_contains_fault_isolation_and_declarative_only() {
    let home = TempDir::new("act-home");
    let ws = TempDir::new("act-ws");
    let ws_canon = ws.0.canonicalize().unwrap();
    fs::write(ws_canon.join("Cargo.toml"), "[package]\n").unwrap();

    // 默认 declarative_only 宿主绝不自动激活任何 WASM 插件
    let decl_host = PluginHost::open(&home.0).unwrap();
    assert!(
        decl_host
            .activate_for_workspace_open(&ws_canon)
            .await
            .is_empty()
    );
    assert!(
        decl_host
            .activate_for_language(&ws_canon, "src/main.rs")
            .await
            .is_empty()
    );

    let host = PluginHost::open_with_runtimes(&home.0, RuntimeCapabilities::all()).unwrap();
    install_wasm_plugin(
        &host,
        &ws_canon,
        "acme.faulty",
        vec!["onStartupFinished"],
        &minimal_wasm(true),
    );
    install_wasm_plugin(
        &host,
        &ws_canon,
        "acme.startup",
        vec!["onStartupFinished"],
        &minimal_wasm(false),
    );
    install_wasm_plugin(
        &host,
        &ws_canon,
        "acme.contains_ok",
        vec!["onWorkspaceContains:Cargo.toml"],
        &minimal_wasm(false),
    );
    install_wasm_plugin(
        &host,
        &ws_canon,
        "acme.contains_miss",
        vec!["onWorkspaceContains:pom.xml"],
        &minimal_wasm(false),
    );
    install_wasm_plugin(
        &host,
        &ws_canon,
        "acme.lang_rs",
        vec!["onLanguage:rust"],
        &minimal_wasm(false),
    );

    // 故障插件不影响其余匹配插件正常激活；不匹配的插件不激活
    let mut first = host.activate_for_workspace_open(&ws_canon).await;
    first.sort();
    assert_eq!(first, vec!["acme.contains_ok", "acme.startup"]);

    // 同一代次不会重复激活，且失败的故障插件也不会死循环重试
    let second = host.activate_for_workspace_open(&ws_canon).await;
    assert!(second.is_empty());

    // 审计链完整且记录成功与失败条目
    assert!(host.journal().verify().ok);
    let audit = harnix_agent::audit::TamperEvidentAuditLog::open(
        home.0.join("plugins/audit/plugin-audit.jsonl"),
        home.0.join("plugins/audit/plugin-audit.ckpt"),
        &home.0.join("plugins/audit/plugin-audit.key"),
        1,
    )
    .unwrap();
    let records = audit.read_decrypted_records().unwrap();
    assert!(records.iter().any(|r| {
        r.event_type == "wasm_auto_activated"
            && r.payload["plugin_id"] == "acme.startup"
            && r.payload["outcome"] == "ok"
    }));
    assert!(records.iter().any(|r| {
        r.event_type == "wasm_auto_activated"
            && r.payload["plugin_id"] == "acme.faulty"
            && r.payload["outcome"] == "failed"
    }));

    // onLanguage:rust 不受 txt 文件影响，打开 .rs 才激活
    assert!(
        host.activate_for_language(&ws_canon, "README.txt")
            .await
            .is_empty()
    );
    assert_eq!(
        host.activate_for_language(&ws_canon, "src/lib.rs").await,
        vec!["acme.lang_rs"]
    );
    assert!(
        host.activate_for_language(&ws_canon, "src/main.rs")
            .await
            .is_empty()
    );

    // activate_for_views 指定 plugin_filter 时，不能顺带激活其他声明 "*" 的无关插件
    install_wasm_plugin(
        &host,
        &ws_canon,
        "acme.wildcard",
        vec!["*"],
        &minimal_wasm(false),
    );
    assert!(
        host.activate_for_views(&ws_canon, "acme.lang_rs", "any_view")
            .await
            .is_empty()
    );
    let _ = fs::write(ws_canon.join("noop.txt"), "ok");
    assert_eq!(
        host.activate_for_workspace_open(&ws_canon).await,
        vec!["acme.wildcard"]
    );
}

#[tokio::test]
async fn daemon_triggers_on_language_via_fs_read_and_on_view_via_snapshot_req() {
    let rt = TempDir::new("wa");
    let ws = TempDir::new("ww");
    let ws_canon = ws.0.canonicalize().unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();
    fs::write(ws_canon.join("main.rs"), "fn main() {}\n").unwrap();

    let (ready_tx, ready_rx) = oneshot::channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let rt_path = rt.0.clone();
    let server = tokio::spawn(async move {
        run_daemon_until_with_runtimes(
            DaemonConfig {
                runtime_dir: rt_path,
                exit_with_clients: false,
            },
            RuntimeCapabilities::all(),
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
    let token = fs::read_to_string(rt.0.join(harnix_protocol::TOKEN_FILENAME))
        .unwrap()
        .trim()
        .to_owned();
    let proof = fs::read_to_string(rt.0.join(harnixd::plugins::PLUGIN_IMPORT_TOKEN_FILENAME))
        .unwrap()
        .trim()
        .to_owned();
    let socket = PathBuf::from(&info.endpoint);

    let (mux, mut ctrl) = connect_hello(&socket, &token, "act-test").await;
    let (_ws_stream, _acc) = watch_ws(&mux, &ws_str).await;

    // 1. 安装 onView:auto_badge 插件（在 activate 中调用 update-statusbar 发布徽章）
    let pkg_view = TempDir::new("pkg-onview");
    fs::write(
        pkg_view.0.join("plugin.wasm"),
        view_publishing_wasm("auto_badge", "AUTO_ON"),
    )
    .unwrap();
    let manifest_view = json!({
        "schema_version": 1,
        "id": "acme.onview",
        "name": "OnView",
        "version": "1.0.0",
        "api_version": "^1.0.0",
        "activation_events": ["onView:auto_badge"],
        "capabilities": [
            { "resource": "ui", "action": "statusbar", "scope": ["statusbar_item:auto_badge"] }
        ],
        "contributions": {
            "views": [
                { "id": "auto_badge", "slot": "statusbar_item", "title": "自动徽章", "handler": "wasm" }
            ]
        },
        "runtime": { "wasm": { "entry": "plugin.wasm", "memory_limit_mb": 16, "timeout_ms": 2000 } }
    });
    fs::write(
        pkg_view.0.join(harnix_plugin::MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest_view).unwrap(),
    )
    .unwrap();
    let P::PluginPreviewResp(preview) = send_ctrl(
        &mut ctrl,
        1,
        P::PluginPreviewReq(PluginPreviewReq {
            workspace_root: ws_str.clone(),
            source_dir: pkg_view.0.to_string_lossy().into_owned(),
            local_proof: proof.clone(),
        }),
    )
    .await
    else {
        panic!("expected preview resp");
    };
    let P::PluginApplyResp(applied) = send_ctrl(
        &mut ctrl,
        2,
        P::PluginApplyReq(PluginApplyReq {
            workspace_root: ws_str.clone(),
            action: "install_enable".into(),
            ticket: preview.ticket,
            package: None,
            expected_revision: Some(0),
            request_id: "view-inst-1".into(),
            local_proof: proof.clone(),
        }),
    )
    .await
    else {
        panic!("expected apply resp");
    };
    assert!(applied.enabled);

    // 写入 ui.statusbar 授权，让 activate() 里的 update-statusbar 获放行
    let plugin_home = rt.0.join("plugin-home");
    let helper_host =
        PluginHost::open_with_runtimes(&plugin_home, RuntimeCapabilities::all()).unwrap();
    let mut batch = helper_host.store().batch(&ws_canon).unwrap();
    let snap = helper_host.snapshot(&ws_canon);
    let pkg_ref = snap
        .resources
        .get("acme.onview")
        .unwrap()
        .package
        .package_ref
        .clone();
    batch.grants.grants.insert(
        "acme.onview".into(),
        vec![CapabilityGrant {
            user_id: current_host_user(),
            workspace: ws_str.clone(),
            source: pkg_ref.source.clone(),
            plugin_id: "acme.onview".into(),
            content_sha256: pkg_ref.content_sha256.clone(),
            resource: "ui".into(),
            action: "statusbar".into(),
            scope: vec!["statusbar_item:auto_badge".into()],
            effect: GrantEffect::Allow,
            revoked: false,
        }],
    );
    helper_host
        .store()
        .write_workspace_grants(&ws_canon, &batch.grants)
        .unwrap();

    // 2. 安装 onLanguage:rust 插件
    let pkg_lang = TempDir::new("pkg-onlang");
    fs::write(pkg_lang.0.join("plugin.wasm"), minimal_wasm(false)).unwrap();
    let manifest_lang = json!({
        "schema_version": 1,
        "id": "acme.onlang",
        "name": "OnLang",
        "version": "1.0.0",
        "api_version": "^1.0.0",
        "activation_events": ["onLanguage:rust"],
        "capabilities": [],
        "contributions": {},
        "runtime": { "wasm": { "entry": "plugin.wasm", "memory_limit_mb": 16, "timeout_ms": 2000 } }
    });
    fs::write(
        pkg_lang.0.join(harnix_plugin::MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest_lang).unwrap(),
    )
    .unwrap();
    let P::PluginPreviewResp(prev_lang) = send_ctrl(
        &mut ctrl,
        3,
        P::PluginPreviewReq(PluginPreviewReq {
            workspace_root: ws_str.clone(),
            source_dir: pkg_lang.0.to_string_lossy().into_owned(),
            local_proof: proof.clone(),
        }),
    )
    .await
    else {
        panic!("expected preview lang resp");
    };
    let P::PluginApplyResp(applied_lang) = send_ctrl(
        &mut ctrl,
        4,
        P::PluginApplyReq(PluginApplyReq {
            workspace_root: ws_str.clone(),
            action: "install_enable".into(),
            ticket: prev_lang.ticket,
            package: None,
            expected_revision: Some(applied.revision),
            request_id: "lang-inst-1".into(),
            local_proof: proof,
        }),
    )
    .await
    else {
        panic!("expected apply lang resp");
    };
    assert!(applied_lang.enabled);

    // 3. 请求 PluginUiSnapshotReq 触发 onView:auto_badge 自动激活并返回 activate() 发布的徽章
    let P::PluginUiSnapshotResp(ui_resp) = send_ctrl(
        &mut ctrl,
        5,
        P::PluginUiSnapshotReq(PluginUiSnapshotReq {
            workspace_root: ws_str.clone(),
            plugin_id: "acme.onview".into(),
            view_id: "auto_badge".into(),
            known_revision: None,
        }),
    )
    .await
    else {
        panic!("expected ui snapshot resp");
    };
    assert_eq!(ui_resp.snapshots_json.len(), 1);
    assert!(
        ui_resp.snapshots_json[0].contains("AUTO_ON"),
        "expected badge published during activate(), got: {}",
        ui_resp.snapshots_json[0]
    );

    // 4. 通过真实 FsReadReq 打开 main.rs 触发 onLanguage:rust 自动激活
    let fs_resp = send_ctrl(
        &mut ctrl,
        6,
        P::FsReadReq(FsReadReq {
            workspace_root: ws_str.clone(),
            rel_path: "main.rs".into(),
            max_bytes: 4096,
        }),
    )
    .await;
    assert!(
        matches!(fs_resp, P::FsReadResp(_)),
        "expected FsReadResp, got {fs_resp:?}"
    );

    let mut activated_lang = false;
    let mut last_status = String::new();
    for _ in 0..40 {
        let st_resp = send_ctrl(
            &mut ctrl,
            7,
            P::PluginManageReq(PluginManageReq {
                workspace_root: ws_str.clone(),
                op: ManageOp::Inspect as i32,
                target: "acme.onlang".into(),
                ..Default::default()
            }),
        )
        .await;
        last_status = format!("{st_resp:?}");
        if let P::PluginManageResp(resp) = st_resp
            && resp.items.iter().any(|s| {
                serde_json::from_str::<serde_json::Value>(s)
                    .is_ok_and(|v| v["id"] == "acme.onlang" && v["runtime"]["wasm_loaded"] == true)
            })
        {
            activated_lang = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        activated_lang,
        "expected FsReadReq(main.rs) to auto-activate acme.onlang; last_status={last_status}"
    );

    // 5. 拉取目录不报错且幂等
    let P::PluginCatalogResp(_) = send_ctrl(
        &mut ctrl,
        8,
        P::PluginCatalogReq(PluginCatalogReq {
            workspace_root: ws_str,
            known_revision: None,
        }),
    )
    .await
    else {
        panic!("expected catalog resp");
    };

    let _ = stop_tx.send(());
    server.await.unwrap();
}
