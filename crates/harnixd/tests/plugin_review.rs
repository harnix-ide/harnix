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

#[tokio::test]
async fn review_restart_and_rollback() {
    use std::fs;
    let mut h = PluginHarness::start("restore", &[FEATURE_PLUGIN_CATALOG_V1.into()]).await;
    let root = h.root_a();
    let (watch, _) = PluginHarness::watch(&h.mux_a, &h.workspace_a, true).await;
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins");
    let source = h.root.join("review");
    for rel in [
        "roles.json",
        "harnix-plugin.json",
        "commands/check.md",
        "skills/impact/SKILL.md",
    ] {
        let dest = source.join(rel);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(fixtures.join("acme.review").join(rel), dest).unwrap();
    }
    h.install(&source, "review-first").await;
    h.install(&fixtures.join("acme.appearance"), "appearance-second")
        .await;
    let before = h.catalog().await;
    let audit = h
        .runtime_dir
        .join("plugin-home/plugins/audit/plugin-audit.jsonl");
    let prior_audit = fs::read(&audit).unwrap();
    assert!(!prior_audit.is_empty());
    let review = before
        .packages
        .iter()
        .find(|p| p.plugin_id == "acme.review")
        .unwrap();
    let mut old = invoke(root.clone(), &before);
    old.command = Some(PluginTarget {
        full_name: "acme.review:check".into(),
        instance: review.instance.clone(),
    });
    fs::write(source.join("commands/check.md"), "SOURCE_CHANGED").unwrap();
    drop(watch);
    h.restart().await.unwrap();
    let (watch, _) = PluginHarness::watch(&h.mux_a, &h.workspace_a, true).await;
    let after = h.catalog().await;
    let reloaded = after
        .packages
        .iter()
        .find(|p| p.plugin_id == "acme.review")
        .unwrap();
    assert!(reloaded.enabled);
    assert_eq!(reloaded.content_sha256, review.content_sha256);
    assert_ne!(reloaded.instance, review.instance);
    let refused = h.send(P::PluginInvokeReq(old)).await;
    assert!(
        matches!(refused,P::Error(ref e) if e.code=="PLUGIN_STALE"),
        "{refused:?}"
    );
    let stored = h
        .runtime_dir
        .join("plugin-home/plugins/objects")
        .join(&review.content_sha256)
        .join("commands/check.md");
    assert_ne!(fs::read_to_string(&stored).unwrap(), "SOURCE_CHANGED");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&stored, fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(windows)]
    {
        let mut p = fs::metadata(&stored).unwrap().permissions();
        p.set_readonly(false);
        fs::set_permissions(&stored, p).unwrap();
    }
    fs::write(stored, "TAMPERED").unwrap();
    drop(watch);
    h.restart().await.unwrap();
    let (_watch, _) = PluginHarness::watch(&h.mux_a, &h.workspace_a, true).await;
    let recovered = h.catalog().await;
    assert!(
        recovered
            .packages
            .iter()
            .any(|p| p.plugin_id == "acme.review" && !p.enabled && p.state == "Suspended")
    );
    assert!(
        recovered
            .packages
            .iter()
            .any(|p| p.plugin_id == "acme.appearance" && p.enabled)
    );
    assert!(h.hello_b.features.is_empty());
    assert!(fs::read(audit).unwrap().starts_with(&prior_audit));
    let commands = h.workspace_b.join(".harnix/commands");
    fs::create_dir_all(&commands).unwrap();
    fs::write(commands.join("local.md"), "本地命令 $ARGUMENTS").unwrap();
    let (_legacy, legacy) = PluginHarness::watch(&h.mux_b, &h.workspace_b, false).await;
    assert!(legacy.plugin_catalog_changed.is_none());
    let legacy_root = h.workspace_b.canonicalize().unwrap().display().to_string();
    let status = PluginHarness::rpc(
        &mut h.ctrl_b,
        11,
        P::AgentStatusReq(harnix_protocol::AgentStatusReq {
            workspace_root: legacy_root.clone(),
        }),
    )
    .await;
    let P::AgentStatusResp(status) = status else {
        panic!("无法读取旧客户端命令")
    };
    let user_cmd = status
        .custom_commands
        .iter()
        .find(|c| c.name == "local")
        .unwrap();
    assert!(
        !status
            .custom_commands
            .iter()
            .any(|c| c.template.contains("按评审清单"))
    );
    let (url, capture, _) =
        plugin_llm::spawn_local_mock_llm(vec![plugin_llm::sse_text_reply("完成")]).await;
    let cfg = harnix_protocol::AgentProviderConfigReq {
        workspace_root: legacy_root.clone(),
        base_url: url,
        egress_mode: "local_only".into(),
        connection_save: true,
        connection_id: "ollama".into(),
        connection_kind: "ollama".into(),
        connection_display_name: "Mock".into(),
        ..Default::default()
    };
    assert!(
        matches!(PluginHarness::rpc(&mut h.ctrl_b,12,P::AgentProviderConfigReq(cfg)).await,P::AgentProviderConfigResp(r) if r.ok)
    );
    let turn = harnix_protocol::AgentSessionTurnReq {
        workspace_root: legacy_root,
        prompt: user_cmd.template.replace("$ARGUMENTS", "legacy"),
        mode: "advisor".into(),
        provider_override: "ollama".into(),
        model_override: "mock-1".into(),
        egress_mode_override: "local_only".into(),
        ..Default::default()
    };
    let response = PluginHarness::rpc(&mut h.ctrl_b, 13, P::AgentSessionTurnReq(turn)).await;
    assert!(
        matches!(response,P::AgentSessionTurnResp(ref r) if r.ok),
        "{response:?}"
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while capture.lock().await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(capture.lock().await[0].contains("本地命令 legacy"));
    let ping = PluginHarness::rpc(
        &mut h.ctrl_b,
        1,
        P::Ping(harnix_protocol::PingReq {
            seq: 99,
            ..Default::default()
        }),
    )
    .await;
    assert!(matches!(ping,P::Pong(r) if r.seq==99));
    h.shutdown().await;
}
