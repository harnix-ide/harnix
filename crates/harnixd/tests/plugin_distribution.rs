#[path = "support/versioned.rs"]
mod fixture;
#[path = "support/plugins.rs"]
mod plugins;
use harnix_protocol::{
    ChangeOp as Change, FEATURE_PLUGIN_CATALOG_V1 as C, FEATURE_PLUGIN_DISTRIBUTION_V1 as D,
    ManageOp as Op, MuxStream, PluginCatalogReq, PluginCatalogResp, PluginManageReq as Req,
    PluginManageResp as Resp, WorkspaceAccess, control_envelope::Payload as P, read_frame,
};
use plugins::PluginHarness as H;
use std::{fs, path::Path};
fn features() -> Vec<String> {
    vec![C.into(), D.into()]
}
async fn manage(ctrl: &mut MuxStream, r: Req) -> Resp {
    match H::rpc(ctrl, 107, P::PluginManageReq(r)).await {
        P::PluginManageResp(resp) => resp,
        other => panic!("{other:?}"),
    }
}
async fn catalog(ctrl: &mut MuxStream, root: &str) -> PluginCatalogResp {
    match H::rpc(
        ctrl,
        108,
        P::PluginCatalogReq(PluginCatalogReq {
            workspace_root: root.into(),
            known_revision: None,
        }),
    )
    .await
    {
        P::PluginCatalogResp(resp) => resp,
        other => panic!("{other:?}"),
    }
}
fn version(c: &PluginCatalogResp) -> &str {
    &c.packages
        .iter()
        .find(|p| p.plugin_id == "acme.review" && p.enabled)
        .unwrap()
        .version
}
async fn select(ctrl: &mut MuxStream, root: &str, path: &Path, proof: &str, id: &str) {
    let revision = catalog(ctrl, root).await.revision;
    let preview = manage(
        ctrl,
        Req {
            workspace_root: root.into(),
            op: Op::Preview as i32,
            change: Change::Install as i32,
            source: path.display().to_string(),
            local_proof: proof.into(),
            expected_revision: Some(revision),
            ..Default::default()
        },
    )
    .await;
    let confirmed = manage(
        ctrl,
        Req {
            workspace_root: root.into(),
            op: Op::Confirm as i32,
            request_id: id.into(),
            ticket: preview.ticket,
            digest: preview.digest,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(confirmed.state, "completed")
}
async fn setup(label: &str) -> (H, MuxStream, MuxStream, String, String) {
    let mut h = H::start(label, &features()).await;
    let (wa, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    let (wb, _) = H::watch(&h.mux_b, &h.workspace_b, true).await;
    let a = h.root_a();
    let b = h.workspace_b.canonicalize().unwrap().display().to_string();
    let proof = fs::read_to_string(h.runtime_dir.join("plugin-import.token")).unwrap();
    let dir = h.root.join("source");
    fixture::package(&dir, "1.0.0");
    select(&mut h.ctrl_a, &a, &dir, proof.trim(), "initial-a").await;
    select(&mut h.ctrl_b, &b, &dir, proof.trim(), "initial-b").await;
    (h, wa, wb, a, b)
}
async fn upgrade(h: &mut H, a: &str) {
    let proof = fs::read_to_string(h.runtime_dir.join("plugin-import.token")).unwrap();
    let dir = h.root.join("source");
    fixture::package(&dir, "1.1.0");
    select(&mut h.ctrl_a, a, &dir, proof.trim(), "upgrade").await;
}
async fn preview_rollback(h: &mut H) -> P {
    let revision = h.catalog().await.revision;
    h.send(P::PluginManageReq(Req {
        workspace_root: h.root_a(),
        op: Op::Preview as i32,
        change: Change::Rollback as i32,
        expected_revision: Some(revision),
        ..Default::default()
    }))
    .await
}
#[tokio::test]
async fn distribution_restart_and_rollback() {
    let (mut h, _wa, _wb, a, b) = setup("dual").await;
    let (_observer, mut watch) = h.attach_observer(&h.workspace_a).await.unwrap();
    let before = h.catalog().await;
    let original = catalog(&mut h.ctrl_b, &b).await;
    assert_eq!(version(&original), "1.0.0");
    upgrade(&mut h, &a).await;
    let changed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let a = read_frame::<_, WorkspaceAccess>(&mut watch, &mut Vec::new())
                .await
                .unwrap()
                .unwrap();
            if let Some(event) = a.plugin_catalog_changed {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert!(changed.revision > before.revision);
    assert_eq!(catalog(&mut h.ctrl_b, &b).await, original);
    assert_model_version(&mut h, &before).await;
    let audit = h
        .runtime_dir
        .join("plugin-home/plugins/audit/plugin-audit.jsonl");
    let prefix = fs::read(&audit).unwrap();
    h.restart_distribution().await.unwrap();
    let (_wa, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    let (_wb, _) = H::watch(&h.mux_b, &h.workspace_b, true).await;
    assert_eq!(version(&h.catalog().await), "1.1.0");
    assert_eq!(version(&catalog(&mut h.ctrl_b, &b).await), "1.0.0");
    let P::PluginManageResp(p) = preview_rollback(&mut h).await else {
        panic!("无法回退")
    };
    let req = Req {
        workspace_root: a.clone(),
        op: Op::Confirm as i32,
        request_id: "back".into(),
        ticket: p.ticket,
        digest: p.digest,
        ..Default::default()
    };
    let confirm = manage(&mut h.ctrl_a, req.clone()).await;
    assert_eq!(manage(&mut h.ctrl_a, req).await, confirm);
    let rolled = h.catalog().await;
    assert_eq!(version(&rolled), "1.0.0");
    assert_ne!(rolled.entries[0].instance, before.entries[0].instance);
    assert!(fs::read(&audit).unwrap().starts_with(&prefix));
    h.shutdown().await;
}
#[tokio::test]
async fn revoked_version_stays_blocked() {
    let (mut h, _wa, _wb, a, b) = setup("revoked").await;
    let digest = h.catalog().await.packages[0].content_sha256.clone();
    upgrade(&mut h, &a).await;
    fs::write(
        h.runtime_dir.join("plugin-home/plugins/trust.json"),
        serde_json::json!({"denied":[{"id":"acme.review","digest":digest}]}).to_string(),
    )
    .unwrap();
    h.restart_distribution().await.unwrap();
    let (_wa, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    let (_wb, _) = H::watch(&h.mux_b, &h.workspace_b, true).await;
    assert!(matches!(preview_rollback(&mut h).await, P::Error(_)));
    assert_eq!(version(&h.catalog().await), "1.1.0");
    let old = catalog(&mut h.ctrl_b, &b).await;
    assert!(old.entries.is_empty());
    assert_eq!(old.packages[0].state, "Suspended");
    h.shutdown().await;
}
#[tokio::test]
async fn disable_distribution_preserves_catalog() {
    let (mut h, _wa, _wb, a, _) = setup("compat").await;
    let lock = h.runtime_dir.join("plugin-home/plugins.lock.json");
    let bytes = fs::read(&lock).unwrap();
    assert!(harnix_plugin::decode_lock(&bytes).is_err());
    fs::write(
        h.runtime_dir
            .join("plugin-home/plugins/disable-distribution"),
        "",
    )
    .unwrap();
    h.restart_distribution().await.unwrap();
    assert_eq!(h.hello_a.features, vec![C.to_string()]);
    let (_watch, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    assert_eq!(version(&h.catalog().await), "1.0.0");
    assert!(matches!(
        h.send(P::PluginManageReq(Req {
            workspace_root: a,
            op: Op::List as i32,
            ..Default::default()
        }))
        .await,
        P::Error(_)
    ));
    assert_eq!(fs::read(&lock).unwrap(), bytes);
    h.restart().await.unwrap();
    assert!(h.hello_b.features.is_empty());
    let (_watch, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    assert_eq!(version(&h.catalog().await), "1.0.0");
    fs::remove_file(
        h.runtime_dir
            .join("plugin-home/plugins/disable-distribution"),
    )
    .unwrap();
    h.restart_distribution().await.unwrap();
    assert_eq!(h.hello_a.features, features());
    assert_eq!(fs::read(lock).unwrap(), bytes);
    h.shutdown().await;
}
#[allow(dead_code)]
#[path = "support/plugin_llm.rs"]
mod plugin_llm;
async fn assert_model_version(h: &mut H, old: &PluginCatalogResp) {
    use harnix_protocol::{
        AgentProviderConfigReq, AgentSessionTurnReq, PluginInvokeReq, PluginTarget,
    };
    let (url, captured, _hits) =
        plugin_llm::spawn_local_mock_llm(vec![plugin_llm::sse_text_reply("已完成")]).await;
    let a = h.root_a();
    let cfg = h
        .send(P::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: a.clone(),
            base_url: url,
            egress_mode: "local_only".into(),
            connection_save: true,
            connection_id: "ollama".into(),
            connection_kind: "ollama".into(),
            connection_display_name: "Mock".into(),
            ..Default::default()
        }))
        .await;
    assert!(
        matches!(cfg,P::AgentProviderConfigResp(ref c) if c.ok),
        "{cfg:?}"
    );
    let invoke = |catalog: &PluginCatalogResp, id: &str| {
        let e = catalog
            .entries
            .iter()
            .find(|e| e.kind == "command")
            .unwrap();
        P::PluginInvokeReq(PluginInvokeReq {
            workspace_root: a.clone(),
            command: Some(PluginTarget {
                full_name: e.full_name.clone(),
                instance: e.instance.clone(),
            }),
            role: None,
            args: "src/lib.rs".into(),
            request_id: id.into(),
            turn: Some(Box::new(AgentSessionTurnReq {
                workspace_root: a.clone(),
                mode: "advisor".into(),
                provider_override: "ollama".into(),
                model_override: "mock-1".into(),
                egress_mode_override: "local_only".into(),
                ..Default::default()
            })),
        })
    };
    let stale = h.send(invoke(old, "stale")).await;
    assert!(matches!(stale, P::Error(_)), "{stale:?}");
    let active = h.catalog().await;
    let fresh = h.send(invoke(&active, "current")).await;
    assert!(
        matches!(fresh,P::PluginInvokeResp(ref r) if r.turn.as_ref().is_some_and(|t|t.ok)),
        "{fresh:?}"
    );
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        while captured.lock().await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let bodies = captured.lock().await;
    assert!(bodies[0].contains("review 1.1.0 src/lib.rs"));
    assert!(!bodies[0].contains("review 1.0.0"));
}
#[tokio::test]
async fn reconnect_queries_dropped_confirmation() {
    use harnix_protocol::{ControlEnvelope, write_frame};
    let (mut h, mut watch, _wb, a, _) = setup("lost").await;
    let before = h.catalog().await.revision;
    let p = manage(
        &mut h.ctrl_a,
        Req {
            workspace_root: a.clone(),
            op: Op::Preview as i32,
            change: Change::DevOn as i32,
            expected_revision: Some(before),
            ..Default::default()
        },
    )
    .await;
    let req = Req {
        workspace_root: a.clone(),
        op: Op::Confirm as i32,
        request_id: "unread".into(),
        ticket: p.ticket,
        digest: p.digest,
        ..Default::default()
    };
    write_frame(
        &mut h.ctrl_a,
        &ControlEnvelope {
            id: 451,
            payload: Some(P::PluginManageReq(req)),
        },
        &mut Vec::new(),
    )
    .await
    .unwrap();
    // 只等目录变化。扔掉控制流，不读确认回包。
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let state = read_frame::<_, WorkspaceAccess>(&mut watch, &mut Vec::new())
                .await
                .unwrap()
                .unwrap();
            if state
                .plugin_catalog_changed
                .is_some_and(|e| e.revision > before)
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    drop(watch);
    let _new_watch = h.reconnect_a(&features()).await;
    let status = Req {
        workspace_root: a.clone(),
        op: Op::Status as i32,
        request_id: "unread".into(),
        ..Default::default()
    };
    let result = manage(&mut h.ctrl_a, status.clone()).await;
    assert_eq!(result.state, "completed");
    assert_eq!(result.revision, before + 1);
    assert_eq!(h.catalog().await.revision, result.revision);
    h.restart_distribution().await.unwrap();
    let (_watch, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    assert_eq!(manage(&mut h.ctrl_a, status).await.state, "unknown");
    h.shutdown().await;
}
