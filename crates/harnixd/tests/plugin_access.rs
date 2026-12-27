//! P0-05 集成验收（C06）：验证正式服务端默认不宣告插件能力、未协商请求被拒绝且普通命令正常。

#[path = "support/plugins.rs"]
mod plugin_support;

use harnix_protocol::{
    FEATURE_PLUGIN_CATALOG_V1, PingReq, PluginCatalogReq, PluginPreviewReq,
    control_envelope::Payload as P,
};
use plugin_support::PluginHarness;

#[tokio::test]
async fn unnegotiated_plugin_requests_fail_while_normal_commands_work() {
    let mut h = PluginHarness::start("p0-access", &[FEATURE_PLUGIN_CATALOG_V1.to_string()]).await;

    // P0 阶段正式服务端不宣告 plugin_catalog_v1
    assert!(h.hello_a.accepted);
    assert!(h.hello_a.features.is_empty());
    assert!(h.hello_b.accepted);
    assert!(h.hello_b.features.is_empty());

    // 未协商时发送插件目录或预览请求必须直接返回 PLUGIN_NOT_NEGOTIATED
    let id1 = h.alloc_id();
    let cat_reply = PluginHarness::rpc(
        &mut h.ctrl_a,
        id1,
        P::PluginCatalogReq(PluginCatalogReq {
            workspace_root: h.workspace_a.display().to_string(),
            known_revision: None,
        }),
    )
    .await;
    match cat_reply {
        P::Error(err) => assert_eq!(err.code, "PLUGIN_NOT_NEGOTIATED"),
        other => panic!("expected PLUGIN_NOT_NEGOTIATED, got {other:?}"),
    }

    let id2 = h.alloc_id();
    let preview_reply = PluginHarness::rpc(
        &mut h.ctrl_b,
        id2,
        P::PluginPreviewReq(PluginPreviewReq {
            workspace_root: h.workspace_a.display().to_string(),
            source_dir: h.workspace_b.display().to_string(),
            local_proof: String::new(),
        }),
    )
    .await;
    match preview_reply {
        P::Error(err) => assert_eq!(err.code, "PLUGIN_NOT_NEGOTIATED"),
        other => panic!("expected PLUGIN_NOT_NEGOTIATED, got {other:?}"),
    }

    // 普通命令（Ping）依然正常响应
    let id3 = h.alloc_id();
    let pong = PluginHarness::rpc(
        &mut h.ctrl_a,
        id3,
        P::Ping(PingReq {
            seq: 7,
            client_time_ms: 123,
        }),
    )
    .await;
    match pong {
        P::Pong(p) => assert_eq!(p.seq, 7),
        other => panic!("expected Pong, got {other:?}"),
    }

    h.shutdown().await;
}
