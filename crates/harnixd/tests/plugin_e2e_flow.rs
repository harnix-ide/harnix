//! 端到端插件调用流程验收：
//! 安装 -> 启用 -> 授权 -> ToolSearch 懒加载 -> 真实 WASM 工具执行 -> 上下文/Hook/事件投递
//! -> 双窗口外部插件 UI 动作分发与控制权交接 -> 撤销权限 -> 停用失效。

#![cfg(feature = "wasm-plugins")]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_agent::contributions::{ContributionSource, PluginToolCall};
use harnix_agent::runtime::DeferredToolRegistry;
use harnix_plugin::ui::{UiAction, UiViewIdentity};
use harnix_plugin::{CapabilityGrant, GrantEffect};
use harnix_protocol::{
    ControlEnvelope, FEATURE_PLUGIN_CATALOG_V1, FEATURE_PLUGIN_UI_V1, HelloReq, HelloResp,
    MuxClient, PluginApplyReq, PluginUiActionReq, PluginUiSnapshotReq, StreamKind, WorkspaceAccess,
    WorkspaceRequest, control_envelope::Payload as P, read_frame, write_frame,
};
use harnixd::plugins::agent::WorkspaceSource;
use harnixd::plugins::{PluginHost, RequestContext, RuntimeCapabilities};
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

/// 真实 WASM 组件：导出 activate/deactivate/tools/context/hooks/events/views，
/// 并在 tools.invoke-tool 中真实回调 host-workspace.read-files-batch 和 host-storage.kv-set。
fn e2e_component_wat() -> &'static str {
    r#"(component
        (type $host_ws_ty (instance
            (type $fs_rec' (record (field "path" string) (field "start-line" u32) (field "end-line" u32) (field "content" string)))
            (export "file-slice" (type $fs_rec (eq $fs_rec')))
            (export "read-files-batch" (func
                (param "paths" (list string))
                (param "max-bytes-each" u32)
                (result (result (list $fs_rec) (error string)))
            ))
        ))
        (import "harnix:plugin/host-workspace@1.0.0" (instance $host_ws (type $host_ws_ty)))
        (alias export $host_ws "read-files-batch" (func $read_files))

        (type $res_unit_str (result (error string)))
        (type $host_st_ty (instance
            (export "kv-set" (func (param "key" string) (param "value" string) (result $res_unit_str)))
        ))
        (import "harnix:plugin/host-storage@1.0.0" (instance $host_st (type $host_st_ty)))
        (alias export $host_st "kv-set" (func $kv_set))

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
        (core func $lower_read (canon lower (func $read_files) (memory $mem) (realloc $realloc)))
        (core func $lower_kv_set (canon lower (func $kv_set) (memory $mem) (realloc $realloc)))

        (core module $m
            (import "env" "read" (func $read (param i32 i32 i32 i32)))
            (import "env" "kv_set" (func $kv_set (param i32 i32 i32 i32 i32)))
            (import "env" "mem" (memory 2))

            (data (i32.const 16) "hello.txt")      ;; len 9
            (data (i32.const 48) "last_tool")      ;; len 9
            (data (i32.const 64) "e2e_ok")         ;; len 6
            (data (i32.const 96) "ctx-from-wasm")  ;; len 13
            (data (i32.const 128) "deny")          ;; len 4
            (data (i32.const 144) "blocked-by-wasm") ;; len 15
            (data (i32.const 192) "ask")
            (data (i32.const 176) "read-failed")   ;; len 11

            (func (export "activate") (result i32)
                (i32.store (i32.const 256) (i32.const 0))
                (i32.const 256)
            )
            (func (export "deactivate"))

            (func (export "run-command") (param i32 i32 i32 i32) (result i32)
                (i32.store (i32.const 384) (i32.const 0))
                (i32.store (i32.const 388) (i32.const 64))
                (i32.store (i32.const 392) (i32.const 6))
                (i32.const 384)
            )

            (func (export "invoke-tool") (param i32 i32 i32 i32 i32 i32) (result i32)
                ;; list<string> with 1 item: [ptr=16, len=9] at 512
                (i32.store (i32.const 512) (i32.const 16))
                (i32.store (i32.const 516) (i32.const 9))
                ;; call read-files-batch(ptr=512, len=1, max_bytes=4096, retptr=600)
                (call $read (i32.const 512) (i32.const 1) (i32.const 4096) (i32.const 600))
                ;; if err discriminant != 0, return tool-output error
                (if (i32.ne (i32.load (i32.const 600)) (i32.const 0))
                    (then
                        (i32.store (i32.const 800) (i32.const 0))
                        (i32.store (i32.const 804) (i32.const 176))
                        (i32.store (i32.const 808) (i32.const 11))
                        (i32.store8 (i32.const 812) (i32.const 1)) ;; is-error = true
                        (i32.store8 (i32.const 816) (i32.const 0)) ;; ui-card-json = none
                        (return (i32.const 800))
                    )
                )
                ;; write private KV
                (call $kv_set (i32.const 48) (i32.const 9) (i32.const 64) (i32.const 6) (i32.const 700))
                ;; read list pointer from 604 -> file_slice { path(0,4), start(8), end(12), content(16,20) }
                (i32.store (i32.const 800) (i32.const 0))
                (i32.store (i32.const 804) (i32.load (i32.add (i32.load (i32.const 604)) (i32.const 16))))
                (i32.store (i32.const 808) (i32.load (i32.add (i32.load (i32.const 604)) (i32.const 20))))
                (i32.store8 (i32.const 812) (i32.const 0))
                (i32.store8 (i32.const 816) (i32.const 0))
                (i32.const 800)
            )

            (func (export "resolve-context") (param i32 i32) (result i32)
                (i32.store (i32.const 840) (i32.const 0))
                (i32.store (i32.const 844) (i32.const 96))
                (i32.store (i32.const 848) (i32.const 13))
                (i32.const 840)
            )

            (func (export "on-hook") (param i32 i32 i32 i32) (result i32)
                (i32.store (i32.const 880) (i32.const 0))
                (i32.store (i32.const 884) (i32.const 128))
                (i32.store (i32.const 888) (i32.const 4))
                (i32.store8 (i32.const 892) (i32.const 1))
                (i32.store (i32.const 896) (i32.const 144))
                (i32.store (i32.const 900) (i32.const 15))
                (i32.store8 (i32.const 904) (i32.const 0))
                (i32.store8 (i32.const 916) (i32.const 0))
                ;; UserPromptSubmit 请求确认，但不提供理由。
                (if (i32.eq (local.get 1) (i32.const 16)) (then
                    (i32.store (i32.const 884) (i32.const 192))
                    (i32.store (i32.const 888) (i32.const 3))
                    (i32.store8 (i32.const 892) (i32.const 0))
                ))
                (i32.const 880)
            )

            (func (export "on-events-batch") (param i32 i32))

            (func (export "on-ui-action") (param i32 i32 i64 i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
                (i32.store (i32.const 940) (i32.const 0))
                (i32.const 940)
            )
        )
        (core instance $i (instantiate $m (with "env" (instance
            (export "read" (func $lower_read))
            (export "kv_set" (func $lower_kv_set))
            (export "mem" (memory $mem))
        ))))

        (func (export "activate") (result $res_unit_str)
            (canon lift (core func $i "activate") (memory $mem) (realloc $realloc))
        )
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

        (type $res_str (result string (error string)))
        (func $cmd_lift (param "cmd-id" string) (param "args-json" string) (result $res_str)
            (canon lift (core func $i "run-command") (memory $mem) (realloc $realloc))
        )
        (instance $cmd_inst (export "run-command" (func $cmd_lift)))
        (export "harnix:plugin/commands@1.0.0" (instance $cmd_inst))

        (func $ctx_lift (param "query" string) (result $res_str)
            (canon lift (core func $i "resolve-context") (memory $mem) (realloc $realloc))
        )
        (instance $ctx_inst (export "resolve-context" (func $ctx_lift)))
        (export "harnix:plugin/context@1.0.0" (instance $ctx_inst))

        (type $hook_ev' (record (field "kind" string) (field "payload-json" string)))
        (export $hook_ev "hook-event" (type $hook_ev'))
        (type $hook_dec' (record (field "decision" string) (field "reason" (option string)) (field "updated-input-json" (option string)) (field "additional-context" (option string))))
        (export $hook_dec "hook-decision" (type $hook_dec'))
        (func $hook_lift (param "ev" $hook_ev) (result (result $hook_dec (error string)))
            (canon lift (core func $i "on-hook") (memory $mem) (realloc $realloc))
        )
        (instance $hook_inst (export "on-hook" (func $hook_lift)))
        (export "harnix:plugin/hooks@1.0.0" (instance $hook_inst))

        (type $host_ev' (record (field "kind" string) (field "timestamp-ms" u64) (field "payload-json" string)))
        (export $host_ev "host-event" (type $host_ev'))
        (func $ev_lift (param "batch" (list $host_ev))
            (canon lift (core func $i "on-events-batch") (memory $mem) (realloc $realloc))
        )
        (instance $ev_inst (export "on-events-batch" (func $ev_lift)))
        (export "harnix:plugin/events@1.0.0" (instance $ev_inst))

        (type $kv' (record (field "key" string) (field "value" string)))
        (export $kv "kv" (type $kv'))
        (type $ui_act' (record (field "view-id" string) (field "revision" u64) (field "request-id" string) (field "action-id" string) (field "form-values" (list $kv)) (field "selected-ids" (list string))))
        (export $ui_act "ui-action" (type $ui_act'))
        (func $ui_lift (param "act" $ui_act) (result $res_unit_str)
            (canon lift (core func $i "on-ui-action") (memory $mem) (realloc $realloc))
        )
        (instance $ui_inst (export "on-ui-action" (func $ui_lift)))
        (export "harnix:plugin/views@1.0.0" (instance $ui_inst))
    )"#
}

fn write_e2e_plugin_package(dir: &std::path::Path) {
    // 子代理和命令各有自己的名字空间。
    fs::create_dir_all(dir.join("agents")).unwrap();
    fs::write(dir.join("agents/inspect.md"), "检查文件").unwrap();
    fs::create_dir_all(dir.join("schemas")).unwrap();
    let wasm = wat::parse_str(e2e_component_wat()).unwrap();
    fs::write(dir.join("plugin.wasm"), wasm).unwrap();
    fs::write(
        dir.join("schemas/tool.json"),
        serde_json::to_string_pretty(&json!({
            "type": "object",
            "properties": { "note": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();
    let manifest = json!({
        "schema_version": 1,
        "id": "acme.e2e",
        "name": "E2E WASM 插件",
        "version": "1.0.0",
        "api_version": "^1.0.0",
        "activation_events": ["onCommand:acme.e2e:inspect"],
        "capabilities": [
            { "resource": "fs", "action": "read", "scope": ["hello.txt"] },
            { "resource": "storage", "action": "kv", "scope": ["last_tool"] },
            { "resource": "agent", "action": "tool.register", "scope": ["inspect_file"] },
            { "resource": "agent", "action": "context", "scope": ["hello"] },
            { "resource": "hook", "action": "intercept", "scope": ["PreToolUse","UserPromptSubmit"] },
            { "resource": "events", "action": "subscribe", "scope": ["file_saved"] },
            { "resource": "ui", "action": "panel", "scope": ["drawer_tab:main_panel"] }
        ],
        "contributions": {
            "agents": ["agents"],
            "palette_commands": [{"id":"inspect","handler":"wasm","title":"检查文件","default_key":"ctrl+shift+i"}],
            "tools": [
                {
                    "name": "inspect_file",
                    "summary": "读取 hello.txt 并记录私有状态",
                    "read_only": true,
                    "handler": "wasm",
                    "input_schema": "schemas/tool.json"
                }
            ],
            "views": [
                {
                    "id": "main_panel",
                    "slot": "drawer_tab",
                    "title": "E2E 面板",
                    "handler": "wasm"
                }
            ]
        },
        "runtime": {
            "wasm": {
                "entry": "plugin.wasm",
                "memory_limit_mb": 16,
                "timeout_ms": 2000
            }
        }
    });
    fs::write(
        dir.join(harnix_plugin::MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest).unwrap(),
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
                harnix_protocol::FEATURE_PLUGIN_DISTRIBUTION_V1.into(),
            ],
        },
        &mut wbuf,
    )
    .await
    .unwrap();
    let hello: HelloResp = read_frame(&mut ctrl, &mut rbuf).await.unwrap().unwrap();
    assert!(hello.accepted);
    assert!(hello.features.iter().any(|f| f == FEATURE_PLUGIN_UI_V1));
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

async fn ws_action(mux: &MuxClient, root: &str, action: &str, ticket: u64) -> WorkspaceAccess {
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

#[tokio::test]
async fn e2e_agent_wasm_tool_hook_context_event_grant_revoke_and_disable() {
    let home = TempDir::new("e2e-home");
    let ws = TempDir::new("e2e-ws");
    let pkg_dir = TempDir::new("e2e-pkg");
    fs::write(ws.0.join("hello.txt"), "from-workspace-file").unwrap();
    write_e2e_plugin_package(&pkg_dir.0);
    let ws_canon = ws.0.canonicalize().unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();

    // 默认 declarative_only 宿主必须拒绝安装 WASM 包
    let default_host = PluginHost::open(&home.0).unwrap();
    let ctx_def = RequestContext {
        user_id: harnixd::plugins::current_host_user(),
        client_id: 1,
        workspace_root: ws_canon.clone(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let prev_def = default_host.preview(&ctx_def, &pkg_dir.0).unwrap();
    let err = default_host
        .apply(
            &ctx_def,
            &PluginApplyReq {
                workspace_root: ws_str.clone(),
                action: "install_enable".into(),
                ticket: prev_def.ticket,
                package: None,
                expected_revision: Some(0),
                request_id: "e2e-def-reject".into(),
                local_proof: String::new(),
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "RUNTIME_UNAVAILABLE");

    // 显式开启全部能力的宿主完成预览、安装、启用、授权
    let host =
        Arc::new(PluginHost::open_with_runtimes(&home.0, RuntimeCapabilities::all()).unwrap());
    let ctx = RequestContext {
        user_id: harnixd::plugins::current_host_user(),
        client_id: 1,
        workspace_root: ws_canon.clone(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let preview = host.preview(&ctx, &pkg_dir.0).unwrap();
    let applied = host
        .apply(
            &ctx,
            &PluginApplyReq {
                workspace_root: ws_str.clone(),
                action: "install_enable".into(),
                ticket: preview.ticket.clone(),
                package: None,
                expected_revision: Some(0),
                request_id: "e2e-inst-1".into(),
                local_proof: String::new(),
            },
        )
        .unwrap();
    assert!(applied.enabled);

    // 写入明确授权（使用已安装包的真实 source 与 content_sha256）
    let mut batch = host.store().batch(&ws_canon).unwrap();
    let installed_ref = host
        .snapshot(&ws_canon)
        .resources
        .get("acme.e2e")
        .unwrap()
        .package
        .package_ref
        .clone();
    let make_grant = |res: &str, act: &str, scope: &str| CapabilityGrant {
        user_id: ctx.user_id.clone(),
        workspace: ws_str.clone(),
        source: installed_ref.source.clone(),
        plugin_id: installed_ref.id.clone(),
        content_sha256: installed_ref.content_sha256.clone(),
        resource: res.into(),
        action: act.into(),
        scope: vec![scope.into()],
        effect: GrantEffect::Allow,
        revoked: false,
    };
    let source = WorkspaceSource::new(Arc::clone(&host), ws_canon.clone());
    assert!(source.plugin_tools().is_empty());
    assert!(!source.is_plugin_tool("acme.e2e:inspect_file"));
    assert!(!source.has_context_plugin("acme.e2e"));
    assert!(
        source
            .resolve_plugin_context("acme.e2e", "hello")
            .await
            .is_err()
    );
    assert!(
        source
            .run_plugin_hooks("PreToolUse", "{}")
            .await
            .unwrap()
            .is_none()
    );
    let live = RequestContext {
        catalog_revision: host.snapshot(&ws_canon).revision,
        ..ctx.clone()
    };
    assert_eq!(
        host.invoke_wasm_tool(
            &live,
            "acme.e2e",
            "inspect_file",
            "{}",
            "unauthorized",
            true,
            true
        )
        .await
        .unwrap_err()
        .code,
        "CAPABILITY_DENIED"
    );
    assert!(!host.wasm_runtime().status(&ws_canon, "acme.e2e").0);

    batch.grants.grants.insert(
        "acme.e2e".into(),
        vec![
            make_grant("agent", "tool.register", "inspect_file"),
            make_grant("agent", "context", "hello"),
            make_grant("hook", "intercept", "PreToolUse"),
            make_grant("hook", "intercept", "UserPromptSubmit"),
            make_grant("events", "subscribe", "file_saved"),
            make_grant("fs", "read", "hello.txt"),
            make_grant("storage", "kv", "last_tool"),
            make_grant("ui", "panel", "drawer_tab:main_panel"),
        ],
    );
    host.store()
        .write_workspace_grants(&ws_canon, &batch.grants)
        .unwrap();

    assert!(source.has_context_plugin("acme.e2e"));
    assert!(
        source
            .resolve_plugin_context("acme.e2e", "not-granted")
            .await
            .is_err()
    );
    assert!(
        source
            .run_plugin_hooks("PostToolUse", "{}")
            .await
            .unwrap()
            .is_none()
    );
    for args in [r#"{"note":42}"#, r#"{"note":"a","note":"b"}"#, "[]", "{"] {
        assert_eq!(
            host.invoke_wasm_tool(
                &live,
                "acme.e2e",
                "inspect_file",
                args,
                "invalid",
                true,
                true
            )
            .await
            .unwrap_err()
            .code,
            "INVALID_ARGUMENTS"
        );
    }
    // 核验后替换磁盘文件，运行时仍须使用已核验的字节。
    let entry = host
        .store()
        .object_dir(&installed_ref.content_sha256)
        .join("plugin.wasm");
    let original = fs::read(&entry).unwrap();
    let saved_mode = fs::metadata(&entry).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(windows)]
    {
        let mut writable = saved_mode.clone();
        writable.set_readonly(false);
        fs::set_permissions(&entry, writable).unwrap();
    }
    fs::write(&entry, b"modified").unwrap();
    let runtime = host.wasm_runtime();
    let (one, two) = tokio::join!(
        runtime.ensure_instance(&host, &live, "acme.e2e", true, false),
        runtime.ensure_instance(&host, &live, "acme.e2e", true, false)
    );
    fs::write(&entry, original).unwrap();
    fs::set_permissions(&entry, saved_mode).unwrap();
    let mut instance = one.unwrap();
    assert!(Arc::ptr_eq(&instance, &two.unwrap()));
    assert!(
        runtime
            .ensure_instance(&host, &ctx, "acme.e2e", true, false)
            .await
            .is_err()
    );
    let other = RequestContext {
        user_id: "another-user".into(),
        ..live.clone()
    };
    for (request, write, local) in [
        (&live, false, false),
        (&live, false, true),
        (&other, false, true),
    ] {
        let next = runtime
            .ensure_instance(&host, request, "acme.e2e", write, local)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&instance, &next));
        instance = next;
    }

    // 1. ToolSearch 发现并加载完整 Schema
    let specs = source.plugin_tools();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "acme.e2e:inspect_file");
    assert!(source.is_plugin_tool("acme.e2e:inspect_file"));
    let (mut active, mut registry) = DeferredToolRegistry::with_plugin_tools(vec![], specs);
    assert!(active.is_empty());
    let _ = registry
        .search_and_hydrate(&json!({ "query": "inspect_file" }), &mut active)
        .unwrap();
    assert_eq!(active.len(), 1);

    // 2. 实际调用 WASM 工具：读工作区文件 + 写私有 KV
    let tool_res = source
        .invoke_plugin_tool(PluginToolCall {
            full_name: "acme.e2e:inspect_file".into(),
            call_id: "call-1".into(),
            arguments_json: "{}".into(),
        })
        .await
        .unwrap();
    assert!(!tool_res.is_error, "unexpected error: {}", tool_res.output);
    assert_eq!(tool_res.output, "from-workspace-file");

    // 3. 上下文解析 & Hook 拦截
    let ctx_text = source
        .resolve_plugin_context("acme.e2e", "hello")
        .await
        .unwrap();
    assert_eq!(ctx_text, "ctx-from-wasm");

    let hook = source
        .run_plugin_hooks("PreToolUse", r#"{"tool":"fs_write"}"#)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hook.decision, "deny");
    assert_eq!(hook.reason.as_deref(), Some("blocked-by-wasm"));

    let ask = source
        .run_plugin_hooks("UserPromptSubmit", "{}")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ask.decision, "ask");
    assert!(
        host.run_wasm_hooks(&live, "PreToolUse", "{}", false, true)
            .await
            .is_err()
    );

    // 4. 事件 150ms 去抖批处理投递
    source.emit_host_event("file_saved", r#"{"path":"hello.txt"}"#);
    source.emit_host_event("file_saved", r#"{"path":"secret.txt"}"#);
    source.emit_host_event("session_started", "{}");
    let snap = host.snapshot(&ws_canon);
    let ctx_live = RequestContext {
        catalog_revision: snap.revision,
        ..ctx.clone()
    };
    let delivered = host
        .flush_plugin_events(
            &ctx_live,
            Instant::now() + Duration::from_millis(200),
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(delivered, 1);

    // 5. 撤销 fs.read 权限后，再次调用工具读取工作区文件必须立刻失败
    source.emit_host_event("file_saved", r#"{"path":"hello.txt"}"#);
    let mut batch_rev = host.store().batch(&ws_canon).unwrap();
    if let Some(grants) = batch_rev.grants.grants.get_mut("acme.e2e") {
        for g in grants.iter_mut() {
            if g.resource == "fs" && g.action == "read" {
                g.revoked = true;
            }
        }
    }
    host.store()
        .write_workspace_grants(&ws_canon, &batch_rev.grants)
        .unwrap();
    assert_eq!(
        host.flush_all_ready_events(Instant::now() + Duration::from_secs(1))
            .await,
        0
    );
    let revoked_res = source
        .invoke_plugin_tool(PluginToolCall {
            full_name: "acme.e2e:inspect_file".into(),
            call_id: "call-2".into(),
            arguments_json: "{}".into(),
        })
        .await
        .unwrap();
    assert!(revoked_res.is_error);
    assert_eq!(revoked_res.output, "read-failed");

    let mut revoked = host.store().batch(&ws_canon).unwrap().grants;
    revoked.grants.clear();
    host.store()
        .write_workspace_grants(&ws_canon, &revoked)
        .unwrap();
    assert!(!source.is_plugin_tool("acme.e2e:inspect_file"));
    assert!(source.plugin_tools().is_empty());
    assert!(
        host.invoke_wasm_tool(
            &live,
            "acme.e2e",
            "inspect_file",
            "{}",
            "old-catalog",
            true,
            true
        )
        .await
        .is_err()
    );
    assert!(
        source
            .resolve_plugin_context("acme.e2e", "hello")
            .await
            .is_err()
    );
    assert!(
        source
            .run_plugin_hooks("PreToolUse", "{}")
            .await
            .unwrap()
            .is_none()
    );

    // 6. 停用后旧实例立即驱逐，调用返回 PLUGIN_STALE
    let _ = host
        .apply(
            &ctx_live,
            &PluginApplyReq {
                workspace_root: ws_str,
                action: "disable".into(),
                ticket: String::new(),
                package: Some(harnix_protocol::PluginPackageIdentityProto {
                    plugin_id: "acme.e2e".into(),
                    source: preview.source,
                    version: "1.0.0".into(),
                    content_sha256: preview.digest,
                }),
                expected_revision: Some(snap.revision),
                request_id: "e2e-dis-1".into(),
                local_proof: String::new(),
            },
        )
        .unwrap();
    assert!(!source.is_plugin_tool("acme.e2e:inspect_file"));
    let stale_err = source
        .invoke_plugin_tool(PluginToolCall {
            full_name: "acme.e2e:inspect_file".into(),
            call_id: "call-3".into(),
            arguments_json: "{}".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(stale_err.code, "PLUGIN_STALE");
}

#[tokio::test]
async fn e2e_dual_window_external_wasm_ui_action_and_handover() {
    let rt = TempDir::new("e2e-ui-rt");
    let ws = TempDir::new("e2e-ui-ws");
    let pkg_dir = TempDir::new("e2e-ui-pkg");
    write_e2e_plugin_package(&pkg_dir.0);
    let ws_canon = ws.0.canonicalize().unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();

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
    let import_proof =
        fs::read_to_string(rt.0.join(harnixd::plugins::PLUGIN_IMPORT_TOKEN_FILENAME))
            .unwrap()
            .trim()
            .to_owned();
    let socket = PathBuf::from(&info.endpoint);

    let (mux_a, mut ctrl_a) = connect_hello(&socket, &token, "win-a").await;
    let (mux_b, mut ctrl_b) = connect_hello(&socket, &token, "win-b").await;
    let (_ws_a, acc_a) = watch_ws(&mux_a, &ws_str).await;
    let (_ws_b, _acc_b) = watch_ws(&mux_b, &ws_str).await;
    if acc_a.writer_id != acc_a.client_id {
        ws_action(&mux_a, &ws_str, "request", 0).await;
    }

    // 窗口 A 预览并安装启用外部 WASM 插件
    let prev = match send_ctrl(
        &mut ctrl_a,
        1,
        P::PluginPreviewReq(harnix_protocol::PluginPreviewReq {
            workspace_root: ws_str.clone(),
            source_dir: pkg_dir.0.to_string_lossy().into_owned(),
            local_proof: import_proof.clone(),
        }),
    )
    .await
    {
        P::PluginPreviewResp(r) => r,
        other => panic!("expected preview resp, got {other:?}"),
    };
    let applied = match send_ctrl(
        &mut ctrl_a,
        2,
        P::PluginApplyReq(PluginApplyReq {
            workspace_root: ws_str.clone(),
            action: "install_enable".into(),
            ticket: prev.ticket,
            package: None,
            expected_revision: Some(0),
            request_id: "ui-e2e-inst".into(),
            local_proof: import_proof,
        }),
    )
    .await
    {
        P::PluginApplyResp(r) => r,
        other => panic!("expected apply resp, got {other:?}"),
    };
    assert!(applied.enabled);

    let P::PluginCatalogResp(catalog) = send_ctrl(
        &mut ctrl_a,
        30,
        P::PluginCatalogReq(harnix_protocol::PluginCatalogReq {
            workspace_root: ws_str.clone(),
            known_revision: None,
        }),
    )
    .await
    else {
        panic!("目录读取失败")
    };
    let command = catalog
        .entries
        .iter()
        .find(|e| e.kind == "palette_command" && e.full_name == "acme.e2e:inspect")
        .unwrap();
    assert!(
        catalog
            .entries
            .iter()
            .any(|e| e.kind == "agent" && e.full_name == command.full_name)
    );
    assert_eq!(command.default_key, "ctrl+shift+i");
    assert_eq!(command.title, "检查文件");
    let mut req = harnix_protocol::PluginInvokeReq {
        workspace_root: ws_str.clone(),
        request_id: "palette-1".into(),
        args: "{}".into(),
        command: Some(harnix_protocol::PluginTarget {
            full_name: command.full_name.clone(),
            instance: command.instance.clone(),
        }),
        ..Default::default()
    };
    assert!(
        matches!(send_ctrl(&mut ctrl_b, 31, P::PluginInvokeReq(req.clone())).await, P::Error(e) if e.code == "WORKSPACE_READ_ONLY")
    );
    let edits = harnix_protocol::PluginManageReq {
        workspace_root: ws_str.clone(),
        op: harnix_protocol::ManageOp::ListEdits as i32,
        request_id: "edit-query-1".into(),
        ..Default::default()
    };
    assert!(matches!(
        send_ctrl(&mut ctrl_b, 36, P::PluginManageReq(edits.clone())).await,
        P::Error(e) if e.code == "WORKSPACE_READ_ONLY"
    ));
    assert!(matches!(
        send_ctrl(&mut ctrl_a, 37, P::PluginManageReq(edits)).await,
        P::PluginManageResp(r) if r.items.is_empty()
    ));
    for seq in [32, 33] {
        let reply = send_ctrl(&mut ctrl_a, seq, P::PluginInvokeReq(req.clone())).await;
        assert!(
            matches!(&reply, P::PluginInvokeResp(r) if r.turn.is_none() && r.command_output.as_deref()==Some("e2e_ok")),
            "{reply:?}"
        );
    }
    req.args = r#"{"other":true}"#.into();
    assert!(
        matches!(send_ctrl(&mut ctrl_a, 34, P::PluginInvokeReq(req.clone())).await, P::Error(e) if e.code == "REQUEST_CONFLICT")
    );
    req.request_id = "palette-2".into();
    req.command
        .as_mut()
        .unwrap()
        .instance
        .as_mut()
        .unwrap()
        .generation += 1;
    assert!(
        matches!(send_ctrl(&mut ctrl_a, 35, P::PluginInvokeReq(req)).await, P::Error(e) if e.code == "PLUGIN_STALE")
    );

    // 窗口 B（只读）可读取包含外部插件 main_panel 的共享快照
    let snaps_b = match send_ctrl(
        &mut ctrl_b,
        3,
        P::PluginUiSnapshotReq(PluginUiSnapshotReq {
            workspace_root: ws_str.clone(),
            plugin_id: "acme.e2e".into(),
            view_id: "main_panel".into(),
            known_revision: None,
        }),
    )
    .await
    {
        P::PluginUiSnapshotResp(r) => r,
        other => panic!("expected snapshots, got {other:?}"),
    };
    assert_eq!(snaps_b.snapshots_json.len(), 1);
    let view_snap = harnix_plugin::ui::parse_snapshot_json(&snaps_b.snapshots_json[0]).unwrap();
    let act_json = serde_json::to_string(&UiAction {
        request_id: "wasm-ui-act-1".into(),
        identity: UiViewIdentity {
            revision: view_snap.identity.revision,
            ..view_snap.identity.clone()
        },
        action_id: "refresh".into(),
        form_values: BTreeMap::new(),
        selected_ids: vec![],
        readonly_query: false,
    })
    .unwrap();

    // 默认卡片只有第 1 版，不能自行指定新版本或把共享视图当作私有表单。
    for (offset, revision, client_id) in [(0, 999, None), (1, 1, Some(acc_a.client_id))] {
        let request_id = format!("invalid-ui-{offset}");
        let mut forged = harnix_plugin::ui::parse_action_json(&act_json).unwrap();
        forged.request_id = request_id.clone();
        forged.identity.revision = revision;
        forged.identity.client_id = client_id;
        let result = send_ctrl(
            &mut ctrl_a,
            20 + offset,
            P::PluginUiActionReq(PluginUiActionReq {
                workspace_root: ws_str.clone(),
                request_id,
                action_json: serde_json::to_string(&forged).unwrap(),
            }),
        )
        .await;
        assert!(
            matches!(result, P::Error(ref e) if e.code == "PLUGIN_STALE"),
            "{result:?}"
        );
    }

    // 窗口 A 真正把 UI 动作路由到 WASM views.on-ui-action
    let act_resp = match send_ctrl(
        &mut ctrl_a,
        4,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str.clone(),
            request_id: "wasm-ui-act-1".into(),
            action_json: act_json.clone(),
        }),
    )
    .await
    {
        P::PluginUiActionResp(r) => r,
        other => panic!("expected wasm ui action resp, got {other:?}"),
    };
    assert!(act_resp.accepted);

    // 控制权交接给窗口 B -> 窗口 A 再发动作被拒
    let req_b = ws_action(&mux_b, &ws_str, "request", 0).await;
    ws_action(&mux_a, &ws_str, "accept", req_b.ticket).await;
    match send_ctrl(
        &mut ctrl_a,
        5,
        P::PluginUiActionReq(PluginUiActionReq {
            workspace_root: ws_str,
            request_id: "wasm-ui-act-2".into(),
            action_json: act_json,
        }),
    )
    .await
    {
        P::Error(e) => assert_eq!(e.code, "WORKSPACE_READ_ONLY"),
        other => panic!("expected WORKSPACE_READ_ONLY, got {other:?}"),
    }

    let _ = stop_tx.send(());
    server.await.unwrap();
}

#[tokio::test]
async fn e2e_wasm_host_callbacks_propose_edit_diagnostics_command_and_http_redirect() {
    use harnix_plugin_wasm::HostBackend;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let home = TempDir::new("e2e-cb-home");
    let ws = TempDir::new("e2e-cb-ws");
    let pkg_dir = TempDir::new("e2e-cb-pkg");
    fs::write(ws.0.join("src_a.rs"), "fn main() { println!(\"old\"); }\n").unwrap();
    fs::write(pkg_dir.0.join("schemas").join("noop.txt"), "ok").ok();
    fs::create_dir_all(pkg_dir.0.join("schemas")).unwrap();
    let wasm = wat::parse_str(e2e_component_wat()).unwrap();
    fs::write(pkg_dir.0.join("plugin.wasm"), wasm).unwrap();
    let manifest = json!({
        "schema_version": 1,
        "id": "acme.cb",
        "name": "CB Test",
        "version": "1.0.0",
        "api_version": "^1.0.0",
        "activation_events": ["onStartupFinished"],
        "capabilities": [
            { "resource": "fs", "action": "write", "scope": ["src_a.rs","sub/created.rs"] },
            { "resource": "lsp", "action": "query", "scope": ["src_a.rs"] },
            { "resource": "proc", "action": "exec", "scope": ["/bin/echo"] },
            { "resource": "net", "action": "fetch", "scope": ["127.0.0.1", "example.com"] }
        ],
        "contributions": {
            "palette_commands": [
                { "id": "run", "title": "Run CB", "handler": "wasm" }
            ]
        },
        "runtime": { "wasm": { "entry": "plugin.wasm", "memory_limit_mb": 16, "timeout_ms": 2000 } }
    });
    fs::write(
        pkg_dir.0.join(harnix_plugin::MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let host =
        Arc::new(PluginHost::open_with_runtimes(&home.0, RuntimeCapabilities::all()).unwrap());
    let ws_canon = ws.0.canonicalize().unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();
    let ctx = RequestContext {
        user_id: harnixd::plugins::current_host_user(),
        client_id: 1,
        workspace_root: ws_canon.clone(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let prev = host.preview(&ctx, &pkg_dir.0).unwrap();
    host.apply(
        &ctx,
        &PluginApplyReq {
            workspace_root: ws_str.clone(),
            action: "install_enable".into(),
            ticket: prev.ticket,
            package: None,
            expected_revision: Some(0),
            request_id: "cb-inst-1".into(),
            local_proof: String::new(),
        },
    )
    .unwrap();
    let snap = host.snapshot(&ws_canon);
    let installed_ref = snap
        .resources
        .get("acme.cb")
        .unwrap()
        .package
        .package_ref
        .clone();
    let mut batch = host.store().batch(&ws_canon).unwrap();
    let grant = |res: &str, act: &str, scope: Vec<&str>| CapabilityGrant {
        user_id: ctx.user_id.clone(),
        workspace: ws_str.clone(),
        source: installed_ref.source.clone(),
        plugin_id: "acme.cb".into(),
        content_sha256: installed_ref.content_sha256.clone(),
        resource: res.into(),
        action: act.into(),
        scope: scope.into_iter().map(str::to_owned).collect(),
        effect: GrantEffect::Allow,
        revoked: false,
    };
    batch.grants.grants.insert(
        "acme.cb".into(),
        vec![
            grant("fs", "write", vec!["src_a.rs", "sub/created.rs"]),
            grant("lsp", "query", vec!["src_a.rs"]),
            grant("proc", "exec", vec!["/bin/echo"]),
            grant("net", "fetch", vec!["127.0.0.1", "example.com"]),
        ],
    );
    host.store()
        .write_workspace_grants(&ws_canon, &batch.grants)
        .unwrap();

    let ctx_live = RequestContext {
        catalog_revision: snap.revision,
        ..ctx.clone()
    };

    // activation_events 自动激活 & palette_commands 调用
    let activated = host
        .activate_matching_plugins(&ctx_live, "onStartupFinished", true, true)
        .await
        .unwrap();
    assert_eq!(activated, vec!["acme.cb"]);
    let cmd_out = host
        .run_wasm_command(&ctx_live, "acme.cb", "run", "{}", true, true)
        .await
        .unwrap();
    assert_eq!(cmd_out, "e2e_ok");

    let backend = host.wasm_backend(&ctx_live, "acme.cb", true, true).unwrap();

    // 1. propose_edit: 生成 diff 并入审批队列，绝不直接改工作区文件
    let prop_json = backend
        .propose_edit(
            "src_a.rs".into(),
            "fn main() { println!(\"new\"); }\n".into(),
            "update".into(),
        )
        .await
        .unwrap();
    let prop_val: serde_json::Value = serde_json::from_str(&prop_json).unwrap();
    assert_eq!(prop_val["status"], "pending_approval");
    assert!(
        prop_val["diff"]
            .as_str()
            .unwrap()
            .contains("+fn main() { println!(\"new\"); }")
    );
    assert!(
        fs::read_to_string(ws_canon.join("src_a.rs"))
            .unwrap()
            .contains("old")
    );
    let proposals = host.pending_edit_proposals(&ws_canon);
    assert_eq!(proposals.len(), 1);
    use harnix_protocol::{ManageOp, PluginManageReq};
    let list = || {
        let response = host
            .manage(
                &ctx_live,
                &PluginManageReq {
                    op: ManageOp::ListEdits as i32,
                    workspace_root: ws_str.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
        let item = serde_json::from_str::<serde_json::Value>(&response.items[0]).unwrap();
        assert!(item.get("diff").is_none() && item.get("digest").is_none());
        let preview = host
            .manage(
                &ctx_live,
                &PluginManageReq {
                    op: ManageOp::ListEdits as i32,
                    target: item["proposal_id"].as_str().unwrap().into(),
                    workspace_root: ws_str.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&preview.items[0]).unwrap()
    };
    let decision = |op: ManageOp, request: &str| {
        let item = list();
        assert!(item["diff"].as_str().unwrap().contains("-fn main()"));
        PluginManageReq {
            workspace_root: ws_str.clone(),
            request_id: request.into(),
            op: op as i32,
            target: item["proposal_id"].as_str().unwrap().into(),
            digest: item["digest"].as_str().unwrap().into(),
            ..Default::default()
        }
    };
    assert!(!prop_val["diff"].as_str().unwrap_or("").contains("old"));
    let reject = decision(ManageOp::RejectEdit, "reject-1");
    assert!(host.manage(&ctx_live, &reject).is_ok());
    assert!(host.pending_edit_proposals(&ws_canon).is_empty());
    assert!(
        fs::read_to_string(ws_canon.join("src_a.rs"))
            .unwrap()
            .contains("old")
    );
    backend
        .propose_edit("src_a.rs".into(), "new".into(), "preview".into())
        .await
        .unwrap();
    let approve = decision(ManageOp::ApproveEdit, "approve-1");
    let mut wrong = approve.clone();
    wrong.digest = "changed".into();
    wrong.request_id = "wrong".into();
    assert!(host.manage(&ctx_live, &wrong).is_err());
    let other = RequestContext {
        user_id: "other".into(),
        ..ctx_live.clone()
    };
    assert!(host.manage(&other, &approve).is_err());
    fs::write(ws_canon.join("src_a.rs"), "fn main() { /* changed */ }").unwrap();
    assert_eq!(
        host.manage(&ctx_live, &approve).unwrap_err().code,
        "EDIT_CONFLICT"
    );
    assert!(
        fs::read_to_string(ws_canon.join("src_a.rs"))
            .unwrap()
            .contains("changed")
    );
    let new_content = format!("{}last line", "line\n".repeat(240));
    backend
        .propose_edit("src_a.rs".into(), new_content.clone(), "preview".into())
        .await
        .unwrap();
    assert!(list()["diff"].as_str().unwrap().contains("+last line"));
    let approve = decision(ManageOp::ApproveEdit, "approve-2");
    assert_eq!(host.manage(&ctx_live, &approve).unwrap().state, "completed");
    assert_eq!(
        fs::read_to_string(ws_canon.join("src_a.rs")).unwrap(),
        new_content
    );
    fs::write(ws_canon.join("src_a.rs"), "independent change").unwrap();
    assert_eq!(host.manage(&ctx_live, &approve).unwrap().state, "completed");
    assert_eq!(
        fs::read_to_string(ws_canon.join("src_a.rs")).unwrap(),
        "independent change"
    );

    backend
        .propose_edit("sub/created.rs".into(), "created".into(), "new".into())
        .await
        .unwrap();
    let item = list();
    assert_eq!(item["create"], true);
    let create = PluginManageReq {
        workspace_root: ws_str.clone(),
        request_id: "create-1".into(),
        op: ManageOp::ApproveEdit as i32,
        target: item["proposal_id"].as_str().unwrap().into(),
        digest: item["digest"].as_str().unwrap().into(),
        ..Default::default()
    };
    let transferred = RequestContext {
        control_generation: ctx_live.control_generation + 1,
        ..ctx_live.clone()
    };
    let mut stale = create.clone();
    stale.request_id = "transferred".into();
    assert!(host.manage(&transferred, &stale).is_err());
    assert!(!ws_canon.join("sub/created.rs").exists());
    host.manage(&ctx_live, &create).unwrap();
    assert_eq!(
        fs::read_to_string(ws_canon.join("sub/created.rs")).unwrap(),
        "created"
    );

    #[cfg(unix)]
    {
        backend
            .propose_edit("sub/created.rs".into(), "overwrite".into(), "edit".into())
            .await
            .unwrap();
        let item = list();
        fs::rename(ws_canon.join("sub"), ws_canon.join("moved")).unwrap();
        std::os::unix::fs::symlink(ws_canon.join("moved"), ws_canon.join("sub")).unwrap();
        let swap = PluginManageReq {
            request_id: "symlink-swap".into(),
            target: item["proposal_id"].as_str().unwrap().into(),
            digest: item["digest"].as_str().unwrap().into(),
            ..create
        };
        assert_eq!(
            host.manage(&ctx_live, &swap).unwrap_err().code,
            "INVALID_PATH"
        );
        assert_eq!(
            fs::read_to_string(ws_canon.join("moved/created.rs")).unwrap(),
            "created"
        );
    }

    // 2. query_diagnostics_batch: 未绑定 LSP 时安全返回空列表
    let diag_json = backend
        .query_diagnostics_batch(vec!["src_a.rs".into()])
        .await
        .unwrap();
    assert_eq!(diag_json, r#"{"items":[]}"#);

    // 3. run_allowed_command: 在真实插件沙箱里执行 /bin/echo
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let cmd_res = backend
            .run_allowed_command("/bin/echo".into(), vec!["sandbox-ok".into()], None)
            .await
            .unwrap();
        let val: serde_json::Value = serde_json::from_str(&cmd_res).unwrap();
        assert_eq!(val["exit_code"], 0);
        assert_eq!(val["stdout"].as_str().unwrap().trim(), "sandbox-ok");
    }

    // 4. http_fetch: 真实本机回环 HTTP 重定向 + D60 阻断外网
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let http_srv = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let resp = if req.starts_with("GET /r1 ") {
                "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nloop-ok"
            };
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    let (status, body) = backend
        .http_fetch("GET".into(), format!("http://{addr}/r1"), vec![], None)
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body, b"loop-ok");
    http_srv.await.unwrap();

    let blocked = backend
        .http_fetch("GET".into(), "https://example.com/".into(), vec![], None)
        .await
        .unwrap_err();
    assert!(blocked.contains("LocalOnly"), "got: {blocked}");
}

#[tokio::test]
async fn e2e_daemon_background_events_and_ui_coalesced_push() {
    let home = TempDir::new("e2e-push-home");
    let ws = TempDir::new("e2e-push-ws");
    let pkg_dir = TempDir::new("e2e-push-pkg");
    write_e2e_plugin_package(&pkg_dir.0);
    let ws_canon = ws.0.canonicalize().unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();

    let host =
        Arc::new(PluginHost::open_with_runtimes(&home.0, RuntimeCapabilities::all()).unwrap());
    let pushed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pushed_cb = Arc::clone(&pushed);
    host.bind_ui_notify(Arc::new(move |_, _| {
        pushed_cb.fetch_add(1, Ordering::SeqCst);
    }));

    // 首次推送立即发出；33ms 内重复变更合并，33ms 后 flush 发出
    let t0 = Instant::now();
    host.notify_ui_view_updated(&ws_canon, "acme.e2e", "main_panel", t0);
    assert_eq!(pushed.load(Ordering::SeqCst), 1);
    host.notify_ui_view_updated(
        &ws_canon,
        "acme.e2e",
        "main_panel",
        t0 + Duration::from_millis(5),
    );
    assert_eq!(
        host.flush_coalesced_ui_pushes(t0 + Duration::from_millis(10)),
        0
    );
    assert_eq!(
        host.flush_coalesced_ui_pushes(t0 + Duration::from_millis(45)),
        1
    );
    assert_eq!(pushed.load(Ordering::SeqCst), 2);

    // 安装启用插件后验证后台事件冲刷
    let ctx = RequestContext {
        user_id: harnixd::plugins::current_host_user(),
        client_id: 1,
        workspace_root: ws_canon.clone(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let prev = host.preview(&ctx, &pkg_dir.0).unwrap();
    host.apply(
        &ctx,
        &PluginApplyReq {
            workspace_root: ws_str,
            action: "install_enable".into(),
            ticket: prev.ticket,
            package: None,
            expected_revision: Some(0),
            request_id: "bg-ev-inst".into(),
            local_proof: String::new(),
        },
    )
    .unwrap();
    host.emit_workspace_event(&ws_canon, "file_saved", r#"{"path":"a.rs"}"#);
    host.emit_workspace_event(&ws_canon, "git_head_changed", r#"{"action":"commit"}"#);
    let delivered = host
        .flush_all_ready_events(Instant::now() + Duration::from_millis(200))
        .await;
    assert_eq!(delivered, 0);
    let snap = host.snapshot(&ws_canon);
    let package = &snap.resources["acme.e2e"].package.package_ref;
    let mut batch = host.store().batch(&ws_canon).unwrap();
    let grants = [
        ("events", "subscribe", "file_saved"),
        ("fs", "read", "hello.txt"),
        ("agent", "context", "hello"),
    ]
    .into_iter()
    .map(|(resource, action, target)| CapabilityGrant {
        user_id: ctx.user_id.clone(),
        workspace: ws_canon.to_string_lossy().into_owned(),
        source: package.source.clone(),
        plugin_id: package.id.clone(),
        content_sha256: package.content_sha256.clone(),
        resource: resource.into(),
        action: action.into(),
        scope: vec![target.into()],
        effect: GrantEffect::Allow,
        revoked: false,
    })
    .collect();
    batch.grants.grants.insert(package.id.clone(), grants);
    host.store()
        .write_workspace_grants(&ws_canon, &batch.grants)
        .unwrap();
    host.emit_workspace_event(&ws_canon, "file_saved", r#"{"path":"hello.txt"}"#);
    assert_eq!(
        host.flush_all_ready_events(Instant::now() + Duration::from_millis(200))
            .await,
        1
    );

    // AgentRuntime @plugin:query 仅匹配启用了上下文插件的 ID，不误伤普通 @file:line
    let rt_dir = TempDir::new("e2e-agent-ctx");
    let source = Arc::new(WorkspaceSource::new(Arc::clone(&host), ws_canon.clone()));
    let agent_rt = harnix_agent::AgentRuntime::open(
        ws_canon.clone(),
        rt_dir.0.join("state"),
        rt_dir.0.join("checkpoint.json"),
        harnix_agent::AgentRuntimeConfig::default(),
    )
    .unwrap();
    agent_rt.set_contribution_source(source).unwrap();
    let (expanded, keys) = agent_rt
        .expand_plugin_context_mentions("请看 @acme.e2e:hello 和 @src/lib.rs:1-2")
        .await;
    assert_eq!(keys, vec!["plugin:acme.e2e:hello"]);
    assert!(expanded.contains("ctx-from-wasm"));
    assert!(expanded.contains("@src/lib.rs:1-2"));
}

#[tokio::test]
async fn e2e_security_review_regressions() {
    use harnix_plugin_wasm::HostBackend;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let home = TempDir::new("e2e-sec-home");
    let ws = TempDir::new("e2e-sec-ws");
    let outside = TempDir::new("e2e-sec-out");
    let pkg_dir = TempDir::new("e2e-sec-pkg");
    let ws_canon = ws.0.canonicalize().unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside.0, ws_canon.join("linkdir")).unwrap();

    let wasm = wat::parse_str(e2e_component_wat()).unwrap();
    fs::write(pkg_dir.0.join("plugin.wasm"), wasm).unwrap();
    let manifest = json!({
        "schema_version": 1,
        "id": "acme.sec",
        "name": "Sec Reg",
        "version": "1.0.0",
        "api_version": "^1.0.0",
        "activation_events": ["onStartupFinished"],
        "capabilities": [
            { "resource": "fs", "action": "write", "scope": ["**"] },
            { "resource": "proc", "action": "exec", "scope": ["/bin/echo"], "args_allow": ["allowed"] },
            { "resource": "net", "action": "fetch", "scope": ["127.0.0.1", "localhost"] }
        ],
        "contributions": {},
        "runtime": { "wasm": { "entry": "plugin.wasm", "memory_limit_mb": 16, "timeout_ms": 2000 } }
    });
    fs::write(
        pkg_dir.0.join(harnix_plugin::MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let host =
        Arc::new(PluginHost::open_with_runtimes(&home.0, RuntimeCapabilities::all()).unwrap());
    let ctx = RequestContext {
        user_id: harnixd::plugins::current_host_user(),
        client_id: 1,
        workspace_root: ws_canon.clone(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let prev = host.preview(&ctx, &pkg_dir.0).unwrap();
    host.apply(
        &ctx,
        &PluginApplyReq {
            workspace_root: ws_str.clone(),
            action: "install_enable".into(),
            ticket: prev.ticket,
            package: None,
            expected_revision: Some(0),
            request_id: "sec-inst".into(),
            local_proof: String::new(),
        },
    )
    .unwrap();
    let snap = host.snapshot(&ws_canon);
    let installed_ref = snap
        .resources
        .get("acme.sec")
        .unwrap()
        .package
        .package_ref
        .clone();
    let mut batch = host.store().batch(&ws_canon).unwrap();
    let grant = |res: &str, act: &str, scope: Vec<&str>| CapabilityGrant {
        user_id: ctx.user_id.clone(),
        workspace: ws_str.clone(),
        source: installed_ref.source.clone(),
        plugin_id: "acme.sec".into(),
        content_sha256: installed_ref.content_sha256.clone(),
        resource: res.into(),
        action: act.into(),
        scope: scope.into_iter().map(str::to_owned).collect(),
        effect: GrantEffect::Allow,
        revoked: false,
    };
    batch.grants.grants.insert(
        "acme.sec".into(),
        vec![
            grant("fs", "write", vec!["**"]),
            grant("proc", "exec", vec!["/bin/echo"]),
            grant("net", "fetch", vec!["127.0.0.1", "localhost"]),
        ],
    );
    host.store()
        .write_workspace_grants(&ws_canon, &batch.grants)
        .unwrap();
    let ctx_live = RequestContext {
        catalog_revision: snap.revision,
        ..ctx.clone()
    };
    let backend = host
        .wasm_backend(&ctx_live, "acme.sec", true, true)
        .unwrap();

    // 1. propose_edit 必须拒绝父目录是符号链接的不存在目标文件
    #[cfg(unix)]
    {
        let err = backend
            .propose_edit("linkdir/new.txt".into(), "escape".into(), "test".into())
            .await
            .unwrap_err();
        assert!(err.contains("符号链接"), "unexpected err: {err}");
    }

    // 2. run_allowed_command 校验 args_allow 并拒绝显式 cwd
    let arg_err = backend
        .run_allowed_command("/bin/echo".into(), vec!["forbidden".into()], None)
        .await
        .unwrap_err();
    assert!(arg_err.contains("允许列表"), "unexpected err: {arg_err}");
    let cwd_err = backend
        .run_allowed_command(
            "/bin/echo".into(),
            vec!["allowed".into()],
            Some("sub".into()),
        )
        .await
        .unwrap_err();
    assert!(cwd_err.contains("私有目录"), "unexpected err: {cwd_err}");

    // 3. http_fetch 拒绝 URL userinfo
    let cred_err = backend
        .http_fetch(
            "GET".into(),
            "http://user:pass@127.0.0.1:1/".into(),
            vec![],
            None,
        )
        .await
        .unwrap_err();
    assert!(cred_err.contains("凭据"), "unexpected err: {cred_err}");

    // 4. http_fetch 跨源重定向必须剥离 Authorization 头
    let dst = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dst_port = dst.local_addr().unwrap().port();
    let src = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let src_port = src.local_addr().unwrap().port();
    let src_task = tokio::spawn(async move {
        let (mut sock, _) = src.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = sock.read(&mut buf).await.unwrap();
        let resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://localhost:{dst_port}/ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
    });
    let dst_task = tokio::spawn(async move {
        let (mut sock, _) = dst.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let n = sock.read(&mut buf).await.unwrap();
        let req_text = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
        assert!(
            !req_text.contains("authorization:") && !req_text.contains("cookie:"),
            "cross-origin redirect leaked credentials: {req_text}"
        );
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });
    let (status, body) = backend
        .http_fetch(
            "GET".into(),
            format!("http://127.0.0.1:{src_port}/start"),
            vec![
                ("Authorization".into(), "Bearer secret".into()),
                ("Cookie".into(), "sid=abc".into()),
            ],
            None,
        )
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body, b"ok");
    src_task.await.unwrap();
    dst_task.await.unwrap();

    // 5. http_fetch 拒绝超过上限的响应体
    let big = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let big_addr = big.local_addr().unwrap();
    let big_task = tokio::spawn(async move {
        let (mut sock, _) = big.accept().await.unwrap();
        let mut buf = [0u8; 512];
        let _ = sock.read(&mut buf).await.unwrap();
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\nConnection: close\r\n\r\n")
            .await;
    });
    let big_err = backend
        .http_fetch("GET".into(), format!("http://{big_addr}/big"), vec![], None)
        .await
        .unwrap_err();
    assert!(big_err.contains("上限"), "unexpected err: {big_err}");
    big_task.await.unwrap();
}
