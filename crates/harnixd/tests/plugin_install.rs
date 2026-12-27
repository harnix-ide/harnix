//! P1a-01 / P1a-02 插件导入与持久化集成测试。

#[path = "support/plugins.rs"]
mod plugin_support;

use std::path::Path;

use harnix_plugin::parse_manifest;
use harnix_protocol::{
    FEATURE_PLUGIN_CATALOG_V1, PluginPreviewReq, control_envelope::Payload as P,
};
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
    let mut h = PluginHarness::start(
        "p1a-install-unneg",
        &[FEATURE_PLUGIN_CATALOG_V1.to_string()],
    )
    .await;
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
