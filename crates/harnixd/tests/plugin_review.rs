//! P1a-04 / P1a-08 / P1a-09 插件评审助手端到端集成测试。

#[path = "support/plugins.rs"]
mod plugin_support;

use harnix_protocol::{
    FEATURE_PLUGIN_CATALOG_V1, PluginInvokeReq, PluginTarget, control_envelope::Payload as P,
};
use plugin_support::PluginHarness;

#[tokio::test]
async fn unnegotiated_invoke_is_rejected() {
    let mut h = PluginHarness::start("p1a-review-unneg", &[]).await;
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

#[path = "support/plugin_llm.rs"]
mod plugin_llm;
fn invoke(root: String, c: &harnix_protocol::PluginCatalogResp) -> PluginInvokeReq {
    let target = |kind: &str| {
        let e = c.entries.iter().find(|e| e.kind == kind).unwrap();
        PluginTarget {
            full_name: e.full_name.clone(),
            instance: e.instance.clone(),
        }
    };
    PluginInvokeReq {
        workspace_root: root.clone(),
        command: Some(target("command")),
        role: Some(target("role")),
        args: "src/lib.rs".into(),
        request_id: "check-1".into(),
        turn: Some(Box::new(harnix_protocol::AgentSessionTurnReq {
            workspace_root: root,
            mode: "advisor".into(),
            provider_override: "ollama".into(),
            model_override: "mock-1".into(),
            egress_mode_override: "local_only".into(),
            ..Default::default()
        })),
    }
}
#[tokio::test]
async fn review_from_two_windows() {
    use plugin_llm::*;
    let mut h = PluginHarness::start("review", &[FEATURE_PLUGIN_CATALOG_V1.into()]).await;
    assert_eq!(h.hello_a.features, [FEATURE_PLUGIN_CATALOG_V1]);
    let (_wa, _) = PluginHarness::watch(&h.mux_a, &h.workspace_a, true).await;
    let (mut wb, _) = PluginHarness::watch(&h.mux_b, &h.workspace_a, true).await;
    let root = h.root_a();
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/acme.review");
    h.install(&fixture, "install-review").await;
    let catalog = h.catalog().await;
    assert_eq!(catalog.entries.len(), 3);
    let changed = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        harnix_protocol::read_frame::<_, harnix_protocol::WorkspaceAccess>(
            &mut wb,
            &mut Vec::new(),
        ),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(
        changed.plugin_catalog_changed.unwrap().revision,
        catalog.revision
    );
    let req = invoke(root.clone(), &catalog);
    let blocked = PluginHarness::rpc(&mut h.ctrl_b, 9, P::PluginInvokeReq(req.clone())).await;
    assert!(
        matches!(blocked,P::Error(ref e) if e.code=="WORKSPACE_READ_ONLY"),
        "{blocked:?}"
    );
    let (url, captured, hits) = spawn_local_mock_llm(vec![
        sse_tool_call_skill_read("acme.review:impact"),
        sse_text_reply("已完成"),
        sse_text_reply("重复调用"),
    ])
    .await;
    let cfg = h
        .send(P::AgentProviderConfigReq(
            harnix_protocol::AgentProviderConfigReq {
                workspace_root: root,
                base_url: url,
                egress_mode: "local_only".into(),
                connection_save: true,
                connection_id: "ollama".into(),
                connection_kind: "ollama".into(),
                connection_display_name: "Mock".into(),
                ..Default::default()
            },
        ))
        .await;
    assert!(
        matches!(cfg,P::AgentProviderConfigResp(ref c) if c.ok),
        "{cfg:?}"
    );
    let first = h.send(P::PluginInvokeReq(req.clone())).await;
    assert!(
        matches!(first,P::PluginInvokeResp(ref r) if r.turn.as_ref().is_some_and(|t|t.ok)),
        "{first:?}"
    );
    assert_eq!(h.send(P::PluginInvokeReq(req)).await, first);
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        while captured.lock().await.len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let bodies = captured.lock().await;
    assert!(bodies[0].contains("按评审清单检查 src/lib.rs"));
    assert!(bodies[0].contains("按风险排序"));
    assert!(!bodies[0].contains("REVIEW_IMPACT_BODY"));
    assert!(bodies[1].contains("REVIEW_IMPACT_BODY"));
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    drop(bodies);
    h.shutdown().await;
}
