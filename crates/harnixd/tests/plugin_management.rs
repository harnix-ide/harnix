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

#[tokio::test]
async fn rollback_target_via_management_rpc() {
    let mut h = H::start("rb-target", &[C.into(), D.into()]).await;
    let (_a, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    let proof = std::fs::read_to_string(h.runtime_dir.join("plugin-import.token")).unwrap();
    let proof = proof.trim().to_string();
    async fn install(h: &mut H, dir: &std::path::Path, proof: &str, rid: &str) {
        let rev = h.catalog().await.revision;
        let p = response(
            h.send(P::PluginManageReq(Req {
                op: ManageOp::Preview as i32,
                change: ChangeOp::Install as i32,
                source: dir.display().to_string(),
                local_proof: proof.to_string(),
                expected_revision: Some(rev),
                ..req(h, ManageOp::Preview)
            }))
            .await,
        );
        let r = response(
            h.send(P::PluginManageReq(Req {
                op: ManageOp::Confirm as i32,
                ticket: p.ticket,
                digest: p.digest,
                request_id: rid.into(),
                ..req(h, ManageOp::Confirm)
            }))
            .await,
        );
        assert_eq!(r.state, "completed");
    }
    let rev_dir = h.root.join("review");
    fixture::package(&rev_dir, "1.0.0");
    install(&mut h, &rev_dir, &proof, "i1").await;
    fixture::package(&rev_dir, "1.1.0");
    install(&mut h, &rev_dir, &proof, "i2").await;
    let app_dir = h.root.join("appearance");
    fixture::package(&app_dir, "1.0.0");
    let mpath = app_dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&std::fs::read(&mpath).unwrap()).unwrap();
    m["id"] = "acme.appearance".into();
    std::fs::write(&mpath, m.to_string()).unwrap();
    install(&mut h, &app_dir, &proof, "i3").await;

    let rev = h.catalog().await.revision;
    let miss = h
        .send(P::PluginManageReq(Req {
            change: ChangeOp::Rollback as i32,
            target: "foo.missing".into(),
            expected_revision: Some(rev),
            ..req(&h, ManageOp::Preview)
        }))
        .await;
    match miss {
        P::Error(e) => assert_eq!(e.code, "NO_ROLLBACK"),
        other => panic!("expected NO_ROLLBACK, got {other:?}"),
    }
    let p = response(
        h.send(P::PluginManageReq(Req {
            change: ChangeOp::Rollback as i32,
            target: "acme.review".into(),
            expected_revision: Some(rev),
            ..req(&h, ManageOp::Preview)
        }))
        .await,
    );
    let r = response(
        h.send(P::PluginManageReq(Req {
            ticket: p.ticket,
            digest: p.digest,
            request_id: "rb-rev".into(),
            ..req(&h, ManageOp::Confirm)
        }))
        .await,
    );
    assert_eq!(r.state, "completed");
    let cat = h.catalog().await;
    assert_eq!(
        cat.packages
            .iter()
            .find(|p| p.plugin_id == "acme.review" && p.enabled)
            .unwrap()
            .version,
        "1.0.0"
    );
    assert_eq!(
        cat.packages
            .iter()
            .find(|p| p.plugin_id == "acme.appearance" && p.enabled)
            .unwrap()
            .version,
        "1.0.0"
    );
    h.shutdown().await;
}

#[tokio::test]
async fn observer_can_query_status_after_handoff() {
    use harnix_protocol::{StreamKind, WorkspaceAccess, WorkspaceRequest, read_frame, write_frame};
    let mut h = H::start("obs-status", &[C.into(), D.into()]).await;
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
        request_id: "handoff-rid".into(),
        ..req(&h, ManageOp::Confirm)
    };
    let _ = response(h.send(P::PluginManageReq(commit)).await);

    // 连接 A 主动释放控制权，再由连接 B 接管控制权，使 A 变为只读旁观者
    let mut rel_s = h.mux_a.open_stream(StreamKind::Workspace, 0).await.unwrap();
    write_frame(
        &mut rel_s,
        &WorkspaceRequest {
            workspace_root: h.root_a(),
            action: "release".into(),
            ..Default::default()
        },
        &mut Vec::new(),
    )
    .await
    .unwrap();
    let _ = read_frame::<_, WorkspaceAccess>(&mut rel_s, &mut Vec::new())
        .await
        .unwrap();
    let (_b, _) = H::watch(&h.mux_b, &h.workspace_a, true).await;
    let mut take_s = h.mux_b.open_stream(StreamKind::Workspace, 0).await.unwrap();
    write_frame(
        &mut take_s,
        &WorkspaceRequest {
            workspace_root: h.root_a(),
            action: "request".into(),
            ..Default::default()
        },
        &mut Vec::new(),
    )
    .await
    .unwrap();
    let b_acc = read_frame::<_, WorkspaceAccess>(&mut take_s, &mut Vec::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b_acc.writer_id, b_acc.client_id);

    // A 现在是只读旁观者：Op::Status 可查自己发起的请求，Op::Preview 仍被拒
    let st = response(
        h.send(P::PluginManageReq(Req {
            request_id: "handoff-rid".into(),
            ..req(&h, ManageOp::Status)
        }))
        .await,
    );
    assert_eq!(st.state, "completed");
    let denied = h
        .send(P::PluginManageReq(Req {
            change: ChangeOp::DevOff as i32,
            expected_revision: Some(1),
            ..req(&h, ManageOp::Preview)
        }))
        .await;
    match denied {
        P::Error(e) => assert_eq!(e.code, "WORKSPACE_READ_ONLY"),
        other => panic!("expected WORKSPACE_READ_ONLY, got {other:?}"),
    }
    h.shutdown().await;
}

#[tokio::test]
async fn grant_and_revoke_support_narrowed_scope_and_reject_widening() {
    let mut h = H::start("grant-scope", &[C.into(), D.into()]).await;
    let (_a, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    let proof = std::fs::read_to_string(h.runtime_dir.join("plugin-import.token"))
        .unwrap()
        .trim()
        .to_string();
    let dir = h.root.join("cap-pkg");
    fixture::package(&dir, "1.0.0");
    let mpath = dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&std::fs::read(&mpath).unwrap()).unwrap();
    m["capabilities"] = serde_json::json!([
        {"resource": "fs", "action": "read", "scope": ["workspace/**"]}
    ]);
    std::fs::write(&mpath, m.to_string()).unwrap();

    let rev = h.catalog().await.revision;
    let p = response(
        h.send(P::PluginManageReq(Req {
            change: ChangeOp::Install as i32,
            source: dir.display().to_string(),
            local_proof: proof,
            expected_revision: Some(rev),
            ..req(&h, ManageOp::Preview)
        }))
        .await,
    );
    let r = response(
        h.send(P::PluginManageReq(Req {
            ticket: p.ticket,
            digest: p.digest,
            request_id: "inst-cap".into(),
            ..req(&h, ManageOp::Confirm)
        }))
        .await,
    );
    assert_eq!(r.state, "completed");

    let rev = h.catalog().await.revision;
    for bad_scope in [
        "fs.read@*",
        "fs.read@../secret",
        "fs.read@workspace/",
        "fs.read@workspace///",
    ] {
        let res = h
            .send(P::PluginManageReq(Req {
                change: ChangeOp::Grant as i32,
                target: "acme.review".into(),
                argument: bad_scope.into(),
                expected_revision: Some(rev),
                ..req(&h, ManageOp::Preview)
            }))
            .await;
        match res {
            P::Error(e) => assert_eq!(e.code, "INVALID_REQUEST", "{bad_scope}"),
            other => panic!("expected INVALID_REQUEST for {bad_scope}, got {other:?}"),
        }
    }

    let gp = response(
        h.send(P::PluginManageReq(Req {
            change: ChangeOp::Grant as i32,
            target: "acme.review".into(),
            argument: "fs.read@workspace/src/**".into(),
            expected_revision: Some(rev),
            ..req(&h, ManageOp::Preview)
        }))
        .await,
    );
    let gr = response(
        h.send(P::PluginManageReq(Req {
            ticket: gp.ticket,
            digest: gp.digest,
            request_id: "grant-narrow".into(),
            ..req(&h, ManageOp::Confirm)
        }))
        .await,
    );
    assert_eq!(gr.state, "completed");

    let info = response(
        h.send(P::PluginManageReq(Req {
            target: "acme.review".into(),
            ..req(&h, ManageOp::Inspect)
        }))
        .await,
    );
    let detail: serde_json::Value = serde_json::from_str(&info.items[0]).unwrap();
    assert_eq!(
        detail["grants"][0]["scope"],
        serde_json::json!(["workspace/src/**"])
    );

    let rev = h.catalog().await.revision;
    let rp = response(
        h.send(P::PluginManageReq(Req {
            change: ChangeOp::Revoke as i32,
            target: "acme.review".into(),
            argument: "fs.read@workspace/src/**".into(),
            expected_revision: Some(rev),
            ..req(&h, ManageOp::Preview)
        }))
        .await,
    );
    let rr = response(
        h.send(P::PluginManageReq(Req {
            ticket: rp.ticket,
            digest: rp.digest,
            request_id: "revoke-narrow".into(),
            ..req(&h, ManageOp::Confirm)
        }))
        .await,
    );
    assert_eq!(rr.state, "completed");

    let info = response(
        h.send(P::PluginManageReq(Req {
            target: "acme.review".into(),
            ..req(&h, ManageOp::Inspect)
        }))
        .await,
    );
    let detail: serde_json::Value = serde_json::from_str(&info.items[0]).unwrap();
    assert!(
        detail["grants"].is_null() || detail["grants"].as_array().is_some_and(|a| a.is_empty()),
        "{detail}"
    );
    h.shutdown().await;
}

#[tokio::test]
async fn config_action_merges_user_project_workspace_and_rejects_project_policy() {
    let mut h = H::start("cfg-layers", &[C.into(), D.into()]).await;
    let (_a, _) = H::watch(&h.mux_a, &h.workspace_a, true).await;
    let proof = std::fs::read_to_string(h.runtime_dir.join("plugin-import.token"))
        .unwrap()
        .trim()
        .to_string();
    let dir = h.root.join("cfg-pkg");
    fixture::package(&dir, "1.0.0");
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "depth": {"type": "integer"},
            "mode": {"type": "string"},
            "tag": {"type": "string"}
        }
    });
    std::fs::write(dir.join("config.schema.json"), schema.to_string()).unwrap();
    let mpath = dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&std::fs::read(&mpath).unwrap()).unwrap();
    m["contributions"]["config_schema"] = "config.schema.json".into();
    std::fs::write(&mpath, m.to_string()).unwrap();

    let rev = h.catalog().await.revision;
    let p = response(
        h.send(P::PluginManageReq(Req {
            change: ChangeOp::Install as i32,
            source: dir.display().to_string(),
            local_proof: proof,
            expected_revision: Some(rev),
            ..req(&h, ManageOp::Preview)
        }))
        .await,
    );
    let r = response(
        h.send(P::PluginManageReq(Req {
            ticket: p.ticket,
            digest: p.digest,
            request_id: "inst-cfg".into(),
            ..req(&h, ManageOp::Confirm)
        }))
        .await,
    );
    assert_eq!(r.state, "completed");

    let user_cfg = h.runtime_dir.join("plugin-home/plugins/config.json");
    std::fs::create_dir_all(user_cfg.parent().unwrap()).unwrap();
    std::fs::write(
        &user_cfg,
        serde_json::json!({"acme.review": {"depth": 2, "mode": "fast"}}).to_string(),
    )
    .unwrap();
    let proj_cfg = h.workspace_a.join(".harnix/plugins.json");
    std::fs::create_dir_all(proj_cfg.parent().unwrap()).unwrap();
    std::fs::write(
        &proj_cfg,
        serde_json::json!({"config": {"acme.review": {"depth": 4}}}).to_string(),
    )
    .unwrap();

    let rev = h.catalog().await.revision;
    let cp = response(
        h.send(P::PluginManageReq(Req {
            change: ChangeOp::Config as i32,
            target: "acme.review".into(),
            argument: r#"{"tag":"ci"}"#.into(),
            expected_revision: Some(rev),
            ..req(&h, ManageOp::Preview)
        }))
        .await,
    );
    let cr = response(
        h.send(P::PluginManageReq(Req {
            ticket: cp.ticket,
            digest: cp.digest,
            request_id: "cfg-merge".into(),
            ..req(&h, ManageOp::Confirm)
        }))
        .await,
    );
    assert_eq!(cr.state, "completed");
    let info = response(
        h.send(P::PluginManageReq(Req {
            target: "acme.review".into(),
            ..req(&h, ManageOp::Inspect)
        }))
        .await,
    );
    let detail: serde_json::Value = serde_json::from_str(&info.items[0]).unwrap();
    assert_eq!(
        detail["config"],
        serde_json::json!({"depth": 4, "mode": "fast", "tag": "ci"})
    );

    // 项目层尝试塞入策略字段时必须被拒绝
    std::fs::write(
        &proj_cfg,
        serde_json::json!({"config": {"acme.review": {"dev": true}}}).to_string(),
    )
    .unwrap();
    let rev = h.catalog().await.revision;
    let bad = h
        .send(P::PluginManageReq(Req {
            change: ChangeOp::Config as i32,
            target: "acme.review".into(),
            argument: r#"{"tag":"x"}"#.into(),
            expected_revision: Some(rev),
            ..req(&h, ManageOp::Preview)
        }))
        .await;
    match bad {
        P::Error(e) => assert_eq!(e.code, "INVALID_CONFIG"),
        other => panic!("expected INVALID_CONFIG, got {other:?}"),
    }
    h.shutdown().await;
}

#[test]
fn revoke_subdirectory_excludes_it_from_a_wider_grant() {
    use harnix_plugin::{Action, CallContext, Decision, decide};
    use harnixd::plugins::{PluginHost, switch::SwitchPlan};
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginHost::open(tmp.path()).unwrap();
    let mut ctx = fixture::ctx(&tmp.path().join("ws"));
    let src = tmp.path().join("source");
    fixture::package(&src, "1.0.0");
    let manifest = src.join("harnix-plugin.json");
    let mut m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    m["capabilities"] =
        serde_json::json!([{"resource":"fs","action":"read","scope":["workspace/**"]}]);
    std::fs::write(manifest, m.to_string()).unwrap();
    let importer = harnixd::plugins::import::Importer::new(host.store().staging_dir());
    let preview = importer.preview(&ctx, &src).unwrap();
    let pkg = importer.confirm(&ctx, &preview.ticket).unwrap();
    let rec = pkg.install_record().unwrap();
    let key = host.store().register(pkg, rec, 0).unwrap();
    ctx.catalog_revision = host
        .switch_batch(&ctx, SwitchPlan::select(&host, &ctx, &key).unwrap())
        .unwrap();
    for (op, arg) in [
        (ChangeOp::Grant, "fs.read"),
        (ChangeOp::Revoke, "fs.read@workspace/private/**"),
    ] {
        let req = Req {
            op: ManageOp::Preview as i32,
            change: op as i32,
            argument: arg.into(),
            target: "acme.review".into(),
            expected_revision: Some(ctx.catalog_revision),
            ..Default::default()
        };
        let pv = host.manage(&ctx, &req).unwrap();
        ctx.catalog_revision = host.confirm_change(&ctx, &pv.ticket, arg).unwrap();
    }
    let snap = host.snapshot(&ctx.workspace_root);
    let instance = &snap.instances["acme.review"];
    let batch = host.store().batch(&ctx.workspace_root).unwrap();
    let call = CallContext {
        user_id: ctx.user_id,
        workspace: batch.canonical_root,
        package: instance.package.clone(),
        target_instance: instance.reference.clone(),
        active_instance: Some(instance.reference.clone()),
        has_workspace_access: true,
        has_write_control: true,
        manifest_capabilities: snap.resources["acme.review"]
            .package
            .manifest
            .capabilities
            .clone(),
        grants: batch.grants.grants["acme.review"].clone(),
        host_policy_denies: vec![],
        caller_allows: true,
        agent_limits: Default::default(),
        interactive: false,
    };
    let read = |target: &str| {
        decide(
            &call,
            &Action {
                resource: "fs".into(),
                action: "read".into(),
                target: target.into(),
                requires_write_control: false,
                is_text_declaration_only: false,
            },
        )
    };
    assert_eq!(read("public/a"), Decision::Allow);
    assert_eq!(read("private/a"), Decision::Deny);
}
