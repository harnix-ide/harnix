#[path = "support/versioned.rs"]
mod fixture;
#[path = "support/plugins.rs"]
mod plugins;
use harnix_protocol::{
    ChangeOp, FEATURE_PLUGIN_CATALOG_V1 as C, FEATURE_PLUGIN_DISTRIBUTION_V1 as D, ManageOp,
    PluginManageReq as Req, PluginManageResp, control_envelope::Payload as P,
};
use harnixd::plugins::config::{ConfigInput, resolve_plugin_config};
use plugins::PluginHarness as H;
fn req(h: &H, op: ManageOp) -> Req {
    Req {
        workspace_root: h.root_a(),
        op: op as i32,
        ..Default::default()
    }
}
fn response(p: P) -> PluginManageResp {
    match p {
        P::PluginManageResp(r) => r,
        other => panic!("{other:?}"),
    }
}
#[tokio::test]
async fn legacy_projection() {
    for features in [
        Vec::<String>::new(),
        vec![C.into()],
        vec![D.into()],
        vec![C.into(), D.into()],
    ] {
        let mut h = H::start("distribution", &features).await;

        let supported = features.len() == 2;
        assert_eq!(h.hello_a.features.contains(&D.into()), supported);
        let (_watch, _) = H::watch(&h.mux_a, &h.workspace_a, features.contains(&C.into())).await;
        let p = h.send(P::PluginManageReq(req(&h, ManageOp::List))).await;
        assert_eq!(matches!(p, P::PluginManageResp(_)), supported, "{p:?}");
        h.shutdown().await
    }
}
#[tokio::test]
async fn observer_cannot_change() {
    let mut h = H::start("observer", &[C.into(), D.into()]).await;
    let (_a, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    let (_b, _) = H::watch(&h.mux_b, &h.workspace_a, true).await;
    let preview = Req {
        change: ChangeOp::DevOn as i32,
        expected_revision: Some(0),
        ..req(&h, ManageOp::Preview)
    };
    let result = H::rpc(&mut h.ctrl_b, 55, P::PluginManageReq(preview)).await;
    assert!(matches!(result, P::Error(_)));
    let list = response(h.send(P::PluginManageReq(req(&h, ManageOp::List))).await);
    assert!(list.items.is_empty());
    h.shutdown().await;
}
#[tokio::test]
async fn lost_reply_queries_only() {
    let mut h = H::start("status", &[C.into(), D.into()]).await;
    let (_a, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    let preview = Req {
        change: ChangeOp::DevOn as i32,
        expected_revision: Some(0),
        ..req(&h, ManageOp::Preview)
    };
    let p = response(h.send(P::PluginManageReq(preview)).await);
    let commit = Req {
        ticket: p.ticket,
        digest: p.digest,
        request_id: "lost".into(),
        ..req(&h, ManageOp::Confirm)
    };
    let _ = h.send(P::PluginManageReq(commit)).await;
    let q = Req {
        request_id: "lost".into(),
        ..req(&h, ManageOp::Status)
    };
    let result = response(h.send(P::PluginManageReq(q)).await);
    assert_eq!(result.revision, 1);
    assert_eq!(result.state, "completed");
    h.shutdown().await;
}
#[test]
fn schema_rejects_project_policy() {
    use serde_json::json;
    let schema = json!({"type":"object","properties":{"depth":{"type":"integer"}}});
    let input = |config| ConfigInput {
        level: "project".into(),
        path: "root/config.json".into(),
        config,
    };
    for config in [
        json!({"depth":true}),
        json!({"dev":true}),
        json!({"nested":{"token":"abc"}}),
    ] {
        assert!(resolve_plugin_config(&schema, &[input(config)]).is_err())
    }
    assert_eq!(
        resolve_plugin_config(&schema, &[input(json!({"depth":3}))]).unwrap()["depth"],
        3
    );
    assert!(resolve_plugin_config(&json!({"$ref":"file:///tmp/foo"}), &[]).is_err());
}
#[tokio::test]
async fn ambiguous_fields_cannot_commit() {
    let mut h = H::start("mixed", &[C.into(), D.into()]).await;
    let (_watch, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    for r in [
        Req {
            op: 100,
            ..req(&h, ManageOp::List)
        },
        Req {
            change: ChangeOp::Install as i32,
            ..req(&h, ManageOp::List)
        },
        Req {
            ticket: "x".into(),
            source: "/tmp".into(),
            ..req(&h, ManageOp::Confirm)
        },
    ] {
        assert!(matches!(h.send(P::PluginManageReq(r)).await, P::Error(_)))
    }
    assert_eq!(h.catalog().await.revision, 0);
    h.shutdown().await
}
#[test]
fn cannot_remove_after_ledger_changes() {
    use harnixd::plugins::{PluginHost, switch::SwitchPlan};
    let t = tempfile::tempdir().unwrap();
    let h = PluginHost::open(t.path()).unwrap();
    let ctx = fixture::ctx(&t.path().join("a"));
    let one = fixture::register(&h, &ctx, "1.0.0");
    let mut plan = SwitchPlan::current(&h, &ctx).unwrap();
    plan.remove = Some(one.clone());
    let preview = h.prepare_change(&ctx, plan).unwrap();
    fixture::register(&h, &ctx, "2.0.0");
    assert!(
        h.confirm_change(&ctx, &preview.ticket, "remove-old")
            .is_err()
    );
    assert!(h.store().read_ledger().unwrap().records.contains_key(&one));
}
