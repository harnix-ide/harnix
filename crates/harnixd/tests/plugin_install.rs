//! P1a-01 / P1a-02 插件导入与持久化集成测试。

#[path = "support/plugins.rs"]
mod plugin_support;

use std::path::Path;

use harnix_plugin::parse_manifest;
use harnix_protocol::{PluginPreviewReq, control_envelope::Payload as P};
use plugin_support::PluginHarness;

#[test]
fn review_fixture_matches_p0_spec_manifest() {
    let p1a_manifest_bytes = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/plugins/acme.review/harnix-plugin.json"),
    )
    .expect("read p1a review manifest");
    let p0_manifest_bytes = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../harnix-plugin/tests/fixtures/review.json"),
    )
    .expect("read p0 review manifest");
    assert_eq!(
        parse_manifest(&p1a_manifest_bytes).unwrap(),
        parse_manifest(&p0_manifest_bytes).unwrap()
    );
}

#[tokio::test]
async fn unnegotiated_preview_is_rejected_by_daemon() {
    let mut h = PluginHarness::start("p1a-install-unneg", &[]).await;
    assert!(h.hello_a.features.is_empty());
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/plugins/acme.review")
        .display()
        .to_string();
    let id = h.alloc_id();
    let reply = PluginHarness::rpc(
        &mut h.ctrl_a,
        id,
        P::PluginPreviewReq(PluginPreviewReq {
            workspace_root: h.workspace_a.display().to_string(),
            source_dir: fixture,
            local_proof: String::new(),
        }),
    )
    .await;
    match reply {
        P::Error(err) => assert_eq!(err.code, "PLUGIN_NOT_NEGOTIATED"),
        other => panic!("expected PLUGIN_NOT_NEGOTIATED, got {other:?}"),
    }
    h.shutdown().await;
}

#[tokio::test]
async fn import_token_is_rotated_not_in_runtime_info_and_cleaned_on_shutdown() {
    let h = PluginHarness::start("p1a-token", &[]).await;
    let import_token_path = h
        .runtime_dir
        .join(harnixd::plugins::PLUGIN_IMPORT_TOKEN_FILENAME);
    assert!(
        import_token_path.is_file(),
        "daemon startup must create plugin-import.token"
    );
    let proof = std::fs::read_to_string(&import_token_path)
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(proof.len(), 64);

    // 确认 import token 不在 runtime-info.json 中出现
    let info_raw =
        std::fs::read_to_string(h.runtime_dir.join(harnix_protocol::RUNTIME_INFO_FILENAME))
            .unwrap();
    assert!(!info_raw.contains(&proof));
    assert!(!info_raw.contains(harnixd::plugins::PLUGIN_IMPORT_TOKEN_FILENAME));

    // 自定义 runtime 使用其下 plugin-home，不污染真实主目录
    assert!(h.runtime_dir.join("plugin-home").is_dir());

    let rt_dir = h.runtime_dir.clone();
    h.shutdown().await;
    assert!(
        !rt_dir
            .join(harnixd::plugins::PLUGIN_IMPORT_TOKEN_FILENAME)
            .exists(),
        "shutdown must clean up plugin-import.token"
    );
}

#[test]
fn project_recommendation_does_not_auto_enable_or_install() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("harnix-p1a-rec-{}-{nanos}", std::process::id()));
    let home = base.join("home");
    let ws = base.join("ws");
    std::fs::create_dir_all(ws.join(".harnix")).unwrap();
    // 写入项目级推荐文件：P1a 绝不自动安装或启用
    std::fs::write(
        ws.join(".harnix/plugins.json"),
        r#"{"recommended":["acme.review"]}"#,
    )
    .unwrap();

    let host = harnixd::plugins::PluginHost::open(&home).unwrap();
    assert!(host.snapshot(&ws).enabled_ids().is_empty());
    assert!(host.store().read_lock().unwrap().plugins.is_empty());

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn installed_package_can_be_enabled_without_restart() {
    use harnix_protocol::{FEATURE_PLUGIN_CATALOG_V1, PluginApplyReq, PluginPackageIdentityProto};
    let mut h = PluginHarness::start("only", &[FEATURE_PLUGIN_CATALOG_V1.into()]).await;
    let (_watch, _) = PluginHarness::watch(&h.mux_a, &h.workspace_a, true).await;
    let root = h.root_a();
    let original = h.catalog().await;
    let (_watch_b, _) = PluginHarness::watch(&h.mux_b, &h.workspace_b, true).await;
    let second = P::PluginCatalogReq(harnix_protocol::PluginCatalogReq {
        workspace_root: h.workspace_b.display().to_string(),
        known_revision: None,
    });
    assert!(
        matches!(PluginHarness::rpc(&mut h.ctrl_b,1,second.clone()).await,P::PluginCatalogResp(c) if c.packages.is_empty())
    );
    let mut req = PluginPreviewReq {
        workspace_root: root.clone(),
        source_dir: Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/plugins/acme.review")
            .display()
            .to_string(),
        ..Default::default()
    };
    assert!(
        matches!(h.send(P::PluginPreviewReq(req.clone())).await,P::Error(e) if e.code=="LOCAL_PROOF_REQUIRED")
    );
    req.local_proof = std::fs::read_to_string(h.runtime_dir.join("plugin-import.token"))
        .unwrap()
        .trim()
        .to_string();
    let proof = req.local_proof.clone();
    let P::PluginPreviewResp(preview) = h.send(P::PluginPreviewReq(req)).await else {
        panic!("预览失败")
    };
    let install = PluginApplyReq {
        workspace_root: root.clone(),
        action: "install".into(),
        ticket: preview.ticket,
        expected_revision: Some(original.revision),
        request_id: "install-only".into(),
        local_proof: proof,
        ..Default::default()
    };
    assert!(
        matches!(h.send(P::PluginApplyReq(install)).await,P::PluginApplyResp(r) if r.installed&&!r.enabled)
    );
    let catalog = h.catalog().await;
    assert!(catalog.entries.is_empty());
    let item = catalog
        .packages
        .iter()
        .find(|p| p.plugin_id == "acme.review")
        .expect("安装后立即可见");
    let package = PluginPackageIdentityProto {
        plugin_id: item.plugin_id.clone(),
        version: item.version.clone(),
        content_sha256: item.content_sha256.clone(),
        source: item.source_label.clone(),
    };
    for (action, expected) in [("enable", true), ("disable", false)] {
        let revision = h.catalog().await.revision;
        let change = PluginApplyReq {
            workspace_root: root.clone(),
            action: action.into(),
            package: Some(package.clone()),
            expected_revision: Some(revision),
            request_id: action.into(),
            ..Default::default()
        };
        let result = h.send(P::PluginApplyReq(change)).await;
        assert!(
            matches!(result,P::PluginApplyResp(ref r) if r.enabled==expected),
            "{result:?}"
        );
        assert_eq!(h.catalog().await.entries.is_empty(), !expected);
        let seq = h.alloc_id();
        let b = PluginHarness::rpc(&mut h.ctrl_b, seq, second.clone()).await;
        assert!(
            matches!(b,P::PluginCatalogResp(c) if c.entries.is_empty() && c.packages.iter().any(|p|p.plugin_id=="acme.review" && !p.enabled))
        );
    }
    h.shutdown().await;
}
