//! P1a-04 / P1a-08 / P1a-09 插件评审助手端到端集成测试。

#[path = "support/plugins.rs"]
mod plugin_support;

use harnix_protocol::{
    FEATURE_PLUGIN_CATALOG_V1, PluginInvokeReq, PluginTarget, control_envelope::Payload as P,
};
use plugin_support::PluginHarness;

#[tokio::test]
async fn unnegotiated_invoke_is_rejected_before_negotiation_enabled() {
    let mut h =
        PluginHarness::start("p1a-review-unneg", &[FEATURE_PLUGIN_CATALOG_V1.to_string()]).await;
    // P1a-04 阶段尚未正式开启协商，待 P1a-08 开放入口后再验证真实握手端到端
    assert!(h.hello_a.features.is_empty());

    let id = h.alloc_id();
    let reply = PluginHarness::rpc(
        &mut h.ctrl_a,
        id,
        P::PluginInvokeReq(PluginInvokeReq {
            workspace_root: h.workspace_a.display().to_string(),
            command: Some(PluginTarget {
                full_name: "acme.review:check".into(),
                instance: None,
            }),
            args: "src/lib.rs".into(),
            role: None,
            request_id: "req-unneg-1".into(),
            turn: None,
        }),
    )
    .await;
    match reply {
        P::Error(err) => assert_eq!(err.code, "PLUGIN_NOT_NEGOTIATED"),
        other => panic!("expected PLUGIN_NOT_NEGOTIATED, got {other:?}"),
    }
    h.shutdown().await;
}
