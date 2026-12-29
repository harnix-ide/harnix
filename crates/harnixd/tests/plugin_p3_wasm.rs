//! P3 服务端 L2 WASM 集成测试：授权放行/拒绝与审计、D60 LocalOnly 拦截、私有 KV 隔离、ToolSearch 懒加载与 150ms 事件去抖。

#![cfg(feature = "wasm-plugins")]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_agent::provider::ToolSpec;
use harnix_agent::runtime::DeferredToolRegistry;
use harnix_plugin::manifest::CapabilityDecl;
use harnix_plugin::{CapabilityGrant, GrantEffect, InstanceRef, PackageRef};
use harnix_plugin_wasm::HostBackend;
use harnixd::plugins::journal::AuditJournal;
use harnixd::plugins::ui::PluginUiHost;
use harnixd::plugins::wasm::{
    DaemonHostBackend, EVENT_BATCH_DEBOUNCE_MS, EventScopeKey, PendingHostEvent, PluginEventBatcher,
};
use harnixd::plugins::{PluginHost, RuntimeCapabilities};
use serde_json::json;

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

#[tokio::test]
async fn daemon_host_backend_enforces_grants_d60_local_only_and_private_kv() {
    let home = TempDir::new("p3-home");
    let ws = TempDir::new("p3-ws");
    fs::write(ws.0.join("hello.txt"), "world\n").unwrap();
    let ws_canon = ws.0.canonicalize().unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();

    let host = PluginHost::open_with_runtimes(&home.0, RuntimeCapabilities::p3()).unwrap();
    assert!(host.runtimes().wasm);

    let pkg = PackageRef {
        id: "acme.wasm".into(),
        version: "1.0.0".into(),
        source: "local".into(),
        content_sha256: "a".repeat(64),
    };
    let inst = InstanceRef {
        workspace: ws_str.clone(),
        plugin_id: pkg.id.clone(),
        instance_id: "inst-1".into(),
        generation: 1,
    };
    let grants = vec![
        CapabilityGrant {
            user_id: "u1".into(),
            workspace: ws_str.clone(),
            source: "local".into(),
            plugin_id: pkg.id.clone(),
            content_sha256: pkg.content_sha256.clone(),
            resource: "fs".into(),
            action: "read".into(),
            scope: vec!["hello.txt".into()],
            effect: GrantEffect::Allow,
            revoked: false,
        },
        CapabilityGrant {
            user_id: "u1".into(),
            workspace: ws_str.clone(),
            source: "local".into(),
            plugin_id: pkg.id.clone(),
            content_sha256: pkg.content_sha256.clone(),
            resource: "storage".into(),
            action: "kv".into(),
            scope: vec!["*".into()],
            effect: GrantEffect::Allow,
            revoked: false,
        },
        CapabilityGrant {
            user_id: "u1".into(),
            workspace: ws_str.clone(),
            source: "local".into(),
            plugin_id: pkg.id.clone(),
            content_sha256: pkg.content_sha256.clone(),
            resource: "net".into(),
            action: "fetch".into(),
            scope: vec!["*".into()],
            effect: GrantEffect::Allow,
            revoked: false,
        },
    ];
    let decls = vec![
        CapabilityDecl {
            resource: "fs".into(),
            action: "read".into(),
            scope: vec!["hello.txt".into()],
            args_allow: vec![],
        },
        CapabilityDecl {
            resource: "storage".into(),
            action: "kv".into(),
            scope: vec!["*".into()],
            args_allow: vec![],
        },
        CapabilityDecl {
            resource: "net".into(),
            action: "fetch".into(),
            scope: vec!["*".into()],
            args_allow: vec![],
        },
    ];

    let journal = Arc::new(AuditJournal::open(&home.0).unwrap());
    let ui = Arc::new(PluginUiHost::new());
    let backend = DaemonHostBackend::new(
        &home.0,
        ws_canon.clone(),
        pkg.clone(),
        inst.clone(),
        "u1".into(),
        decls,
        grants,
        true,
        true, // D60 LocalOnly
        r#"{"mode":"strict"}"#.into(),
        Arc::clone(&journal),
        ui,
    )
    .unwrap();

    // 1. 允许读取授权文件
    let slices = backend
        .read_files_batch(vec!["hello.txt".into()], 1024)
        .await
        .unwrap();
    assert_eq!(slices[0].content, "world\n");

    fs::create_dir(ws.0.join("workspace")).unwrap();
    fs::write(ws.0.join("workspace/hello.txt"), "another file").unwrap();
    assert!(
        backend
            .read_files_batch(vec!["workspace/hello.txt".into()], 64)
            .await
            .is_err()
    );
    #[cfg(unix)]
    {
        fs::write(ws.0.join("private.txt"), "private").unwrap();
        fs::remove_file(ws.0.join("hello.txt")).unwrap();
        std::os::unix::fs::symlink("private.txt", ws.0.join("hello.txt")).unwrap();
        assert!(
            backend
                .read_files_batch(vec!["hello.txt".into()], 64)
                .await
                .is_err()
        );
    }

    // 2. 拒绝越界路径穿越
    assert!(
        backend
            .read_files_batch(vec!["../secret".into()], 1024)
            .await
            .is_err()
    );

    // 3. 拒绝未授权的命令执行并记审计
    assert!(
        backend
            .run_allowed_command("echo".into(), vec![], None)
            .await
            .is_err()
    );

    // 4. D60 LocalOnly 拦截外网 URL
    let net_err = backend
        .http_fetch(
            "GET".into(),
            "https://example.com/data".into(),
            vec![],
            None,
        )
        .await
        .unwrap_err();
    assert!(net_err.contains("LocalOnly"));

    // 5. 私有 KV 读写隔离
    backend.kv_set("k1".into(), "v1".into()).await.unwrap();
    assert_eq!(backend.kv_get("k1".into()).await.as_deref(), Some("v1"));
    assert_eq!(backend.get_config_json().await, r#"{"mode":"strict"}"#);
}

#[test]
fn tool_search_defers_plugin_tools_and_hydrates_on_query() {
    let plugin_tools = vec![ToolSpec {
        name: "acme.lint:check_style".into(),
        description: "检查代码风格并输出修复建议".into(),
        input_schema: json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        }),
    }];
    let (mut active, mut registry) = DeferredToolRegistry::with_plugin_tools(vec![], plugin_tools);
    assert!(active.is_empty());
    let index = registry.render_catalog_index();
    assert!(index.contains("acme.lint:check_style"));

    let _msg = registry
        .search_and_hydrate(&json!({ "query": "check_style" }), &mut active)
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].name, "acme.lint:check_style");
}

#[test]
fn event_batcher_debounces_150ms_and_clears_on_reload() {
    let batcher = PluginEventBatcher::new();
    let scope_v1 = EventScopeKey {
        workspace_root: PathBuf::from("/ws/a"),
        plugin_id: "acme.lint".into(),
        instance_id: "inst-v1".into(),
        generation: 1,
    };
    let t0 = Instant::now();
    batcher.enqueue(
        scope_v1.clone(),
        PendingHostEvent {
            kind: "file_saved".into(),
            timestamp_ms: 1,
            payload_json: "{}".into(),
        },
        t0,
    );
    batcher.enqueue(
        scope_v1.clone(),
        PendingHostEvent {
            kind: "diag_changed".into(),
            timestamp_ms: 2,
            payload_json: "{}".into(),
        },
        t0 + Duration::from_millis(50),
    );
    assert!(
        batcher
            .take_ready(t0 + Duration::from_millis(EVENT_BATCH_DEBOUNCE_MS - 1))
            .is_empty()
    );
    let ready = batcher.take_ready(t0 + Duration::from_millis(EVENT_BATCH_DEBOUNCE_MS));
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].1.len(), 2);

    // 单工作区冲刷不能取走另一个工作区的事件。积压过多时保留最新的一批。
    let other = EventScopeKey {
        workspace_root: "/ws/b".into(),
        ..scope_v1.clone()
    };
    for scope in [&scope_v1, &other] {
        for timestamp_ms in 0..100 {
            batcher.enqueue(
                scope.clone(),
                PendingHostEvent {
                    kind: "file_saved".into(),
                    timestamp_ms,
                    payload_json: "{}".into(),
                },
                t0,
            );
        }
    }
    let now = t0 + Duration::from_secs(1);
    let a = batcher.take_ready_for(now, Some(&scope_v1.workspace_root));
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].0, scope_v1);
    assert_eq!(
        a[0].1.len(),
        harnix_plugin_wasm::WasmLimits::default().max_batch_items
    );
    assert_eq!(a[0].1.last().unwrap().timestamp_ms, 99);
    let b = batcher.take_ready(now);
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].0, other);

    // 重载清空旧实例事件
    batcher.enqueue(
        scope_v1,
        PendingHostEvent {
            kind: "stale".into(),
            timestamp_ms: 3,
            payload_json: "{}".into(),
        },
        t0,
    );
    assert_eq!(
        batcher.pending_count(std::path::Path::new("/ws/a"), "acme.lint"),
        1
    );
    batcher.clear_instance(std::path::Path::new("/ws/a"), "acme.lint");
    assert_eq!(
        batcher.pending_count(std::path::Path::new("/ws/a"), "acme.lint"),
        0
    );
}

#[path = "support/versioned.rs"]
mod fixture;

#[tokio::test]
async fn verified_tool_schema_and_live_backend_follow_install_and_revoke() {
    use harnixd::plugins::{
        import::Importer, source::SourceSpec, switch::SwitchPlan, verify::VerifyPolicy,
        wasm::deferred_plugin_tool_specs,
    };
    let home = tempfile::tempdir().unwrap();
    let host = PluginHost::open_with_runtimes(home.path(), RuntimeCapabilities::p3()).unwrap();
    let mut ctx = fixture::ctx(&home.path().join("ws"));
    let src = home.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("harnix-plugin.json"),json!({
        "schema_version":1,"id":"acme.reader","name":"Reader","version":"1.0.0","api_version":"^1",
        "capabilities":[{"resource":"agent","action":"tool.register","scope":["check"]},
            {"resource":"storage","action":"kv","scope":["*"]}],
        "runtime":{"wasm":{"entry":"component.wasm"}},
        "contributions":{"tools":[{"name":"check","summary":"Check","handler":"wasm","input_schema":"check.json"}]}
    }).to_string()).unwrap();
    fs::write(src.join("component.wasm"), b"\0asm\x0d\0\x01\0").unwrap();
    fs::write(
        src.join("check.json"),
        r#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}"#,
    )
    .unwrap();
    let importer = Importer::new(host.store().staging_dir());
    let candidate = importer
        .discover(&SourceSpec::Directory(src.clone()))
        .unwrap()
        .remove(0);
    let pkg = importer
        .stage_candidate_with_runtimes(&candidate, &VerifyPolicy::third_party(""), host.runtimes())
        .unwrap();
    let rec = pkg.install_record().unwrap();
    let key = host.store().register(pkg, rec.clone(), 0).unwrap();
    let mut plan = SwitchPlan::select(&host, &ctx, &key).unwrap();
    let grant = CapabilityGrant {
        user_id: ctx.user_id.clone(),
        workspace: plan.next.canonical_root.clone(),
        source: rec.package.source.clone(),
        plugin_id: rec.package.id.clone(),
        content_sha256: rec.package.content_sha256.clone(),
        resource: "storage".into(),
        action: "kv".into(),
        scope: vec!["*".into()],
        effect: GrantEffect::Allow,
        revoked: false,
    };
    plan.next
        .grants
        .grants
        .insert(rec.package.id.clone(), vec![grant]);
    ctx.catalog_revision = host.switch_batch(&ctx, plan).unwrap();
    fs::write(src.join("check.json"), "{}").unwrap();
    let specs = deferred_plugin_tool_specs(host.store(), &ctx.workspace_root);
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].input_schema["required"], json!(["path"]));

    let backend = host.wasm_backend(&ctx, "acme.reader", true, true).unwrap();
    backend.kv_set("k".into(), "v".into()).await.unwrap();
    assert_eq!(backend.kv_get("k".into()).await.as_deref(), Some("v"));
    let mut plan = SwitchPlan::current(&host, &ctx).unwrap();
    plan.next.grants.grants.clear();
    plan.refresh.insert(rec.package.id);
    host.switch_batch(&ctx, plan).unwrap();
    assert!(backend.kv_get("k".into()).await.is_none());
    assert!(backend.kv_set("k".into(), "stale".into()).await.is_err());
}
