use super::state;
use crate::ui::plugins::PluginUi;
use harnix_protocol::PluginCatalogResp;
fn catalog(revision: u64) -> PluginCatalogResp {
    PluginCatalogResp {
        revision,
        ..Default::default()
    }
}
#[test]
fn late_catalog() {
    let mut s = state();
    s.agent_prompt_input.text = "保留草稿".into();
    s.plugins.bind(2, "/b");
    assert!(s.plugins.accept_catalog(2, "/b", catalog(4)));
    assert!(!s.plugins.accept_catalog(1, "/a", catalog(99)));
    assert!(!s.plugins.accept_catalog(2, "/a", catalog(99)));
    assert!(!s.plugins.accept_catalog(2, "/b", catalog(3)));
    assert_eq!(s.plugins.catalog.revision, 4);
    assert_eq!(s.agent_prompt_input.text, "保留草稿");
}
#[test]
fn reconnect_resets_revision() {
    let mut ui = PluginUi::default();
    ui.bind(1, "/a");
    assert!(ui.accept_catalog(1, "/a", catalog(42)));
    ui.bind(2, "/a");
    assert!(ui.accept_catalog(2, "/a", catalog(1)));
    assert!(!ui.accept_catalog(1, "/a", catalog(43)));
    assert_eq!(ui.catalog.revision, 1);
}

use crate::client::{
    DaemonClientHandle,
    plugins::{PluginReply, PluginRequest},
};
use harnix_protocol::{
    ErrorResp, PluginCatalogEntryProto, PluginInstance, control_envelope::Payload as P,
};
fn review_catalog() -> PluginCatalogResp {
    let mut resp = catalog(2);
    for (name, kind) in [("check", "command"), ("risk-review", "role")] {
        resp.entries.push(PluginCatalogEntryProto {
            full_name: format!("acme.review:{name}"),
            local_name: name.into(),
            kind: kind.into(),
            execution_side: "server".into(),
            instance: Some(PluginInstance {
                workspace: "/b".into(),
                plugin_id: "acme.review".into(),
                instance_id: "abc".into(),
                generation: 1,
            }),
            ..Default::default()
        });
    }
    resp
}
#[test]
fn runtime_command_uses_catalog_target_and_keeps_agent_draft() {
    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.access.managed = false;
    s.plugins.bind(2, "/b");
    let mut cat = review_catalog();
    cat.entries[0].kind = "palette_command".into();
    cat.entries[0].title = "运行检查".into();
    assert!(s.plugins.accept_catalog(2, "/b", cat));
    assert!(s.plugins.commands.get("acme.review:check").is_some());
    s.agent_prompt_input.text = "保留草稿".into();
    s.fill_plugin_command("acme.review:check");
    let Some(PluginRequest::Invoke(req)) = commands.next_plugin() else {
        panic!("没有命令请求")
    };
    assert!(req.turn.is_none());
    assert_eq!(req.command.unwrap().instance.unwrap().generation, 1);
    assert_eq!(s.agent_prompt_input.text, "保留草稿");
    assert!(s.plugins.accept_catalog(2, "/b", catalog(3)));
    assert!(s.plugins.commands.get("acme.review:check").is_none());
}

#[test]
fn edit_decision_needs_a_preview_from_the_current_workspace() {
    use harnix_protocol::{ManageOp, PluginManageResp};
    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    let dir = tempfile::tempdir().unwrap();
    s.plugins.drafts_path = Some(dir.path().join("draft.json"));
    s.client = Some(client);
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.snapshot.distribution = true;
    s.mode = crate::ui::AppMode::FullWorkspace;
    s.access.managed = false;
    s.plugins.bind(1, "/a");
    let response = |id: String, detail: bool| {
        let mut row = serde_json::json!({"proposal_id":"p","plugin_id":"acme.review",
            "summary":"update","path":"a.rs","create":false});
        if detail {
            row["diff"] = "-old\n+new\n".into();
            row["digest"] = "abc".into();
        }
        PluginReply {
            epoch: 1,
            root: "/a".into(),
            id,
            result: Ok(P::PluginManageResp(PluginManageResp {
                op: ManageOp::ListEdits as i32,
                items: vec![row.to_string()],
                ..Default::default()
            })),
        }
    };
    s.refresh_plugin_edits();
    let Some(PluginRequest::Manage(req)) = commands.next_plugin() else {
        panic!("缺少提议列表请求")
    };
    assert_eq!(req.op(), ManageOp::ListEdits);
    assert!(req.target.is_empty());
    s.receive_plugin(response(req.request_id, false));
    s.decide_plugin_edit("p", true);
    assert!(commands.next_plugin().is_none());

    s.query_edit("p");
    let Some(PluginRequest::Manage(req)) = commands.next_plugin() else {
        panic!("缺少预览请求")
    };
    assert_eq!(req.target, "p");
    let preview = response(req.request_id, true);
    s.receive_plugin(PluginReply {
        epoch: 0,
        ..preview.clone()
    });
    s.decide_plugin_edit("p", true);
    assert!(commands.next_plugin().is_none());
    s.receive_plugin(preview);
    s.decide_plugin_edit("wrong", true);
    assert!(commands.next_plugin().is_none());
    s.decide_plugin_edit("p", true);
    let Some(PluginRequest::Manage(req)) = commands.next_plugin() else {
        panic!("缺少审批请求")
    };
    assert_eq!(req.op(), ManageOp::ApproveEdit);
    assert_eq!(req.target, "p");
    assert_eq!(req.digest, "abc");
    assert_eq!(req.workspace_root, "/a");
    s.decide_plugin_edit("p", false);
    assert!(commands.next_plugin().is_none());
}

#[test]
fn review_from_two_windows() {
    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.plugins.bind(2, "/b");
    assert!(s.plugins.accept_catalog(2, "/b", review_catalog()));
    s.select_agent_role("acme.review:risk-review".into());
    s.fill_plugin_command("acme.review:check");
    s.agent_prompt_input.text.push_str("src/lib.rs");
    s.access.managed = true;
    s.trigger_agent_run();
    assert!(commands.next_plugin().is_none());
    s.access.managed = false;
    s.trigger_agent_run();
    let Some(PluginRequest::Invoke(req)) = commands.next_plugin() else {
        panic!("没有插件请求")
    };
    assert_eq!(req.args, "src/lib.rs");
    assert_eq!(req.command.unwrap().full_name, "acme.review:check");
    assert_eq!(req.role.unwrap().full_name, "acme.review:risk-review");
    assert!(req.turn.unwrap().prompt.is_empty());
}
#[test]
fn stale_keeps_draft() {
    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.plugins.bind(2, "/b");
    assert!(s.plugins.accept_catalog(2, "/b", review_catalog()));
    s.agent_prompt_input.text = "/acme.review:check src/lib.rs".into();
    s.agent_attached_images.push(crate::ui::AttachedImage {
        display_name: "test.png".into(),
        workspace_rel_path: None,
        inline_mime: Some("image/png".into()),
        inline_bytes: Some(vec![1, 2, 3]),
    });
    let original = s.agent_attached_images.clone();
    s.trigger_agent_run();
    let Some(PluginRequest::Invoke(req)) = commands.next_plugin() else {
        panic!("没有插件请求")
    };
    s.receive_plugin(PluginReply {
        epoch: 2,
        root: "/b".into(),
        id: req.request_id,
        result: Err(ErrorResp {
            code: "PLUGIN_STALE".into(),
            message: "插件已停用".into(),
        }),
    });
    assert!(!s.agent_running);
    assert_eq!(s.agent_prompt_input.text, "/acme.review:check src/lib.rs");
    assert_eq!(s.agent_attached_images, original);
    assert!(matches!(
        commands.next_plugin(),
        Some(PluginRequest::Catalog(_))
    ));
    assert!(commands.next_plugin().is_none());
}
#[test]
fn appearance_and_light_mode() {
    let mut s = state();
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.plugins.bind(2, "/b");
    let mut c = review_catalog();
    c.entries[0].theme_overlay = Some(harnix_protocol::PluginThemeOverlayProto {
        has_accent: true,
        accent_g: 255,
        accent_a: 255,
        ..Default::default()
    });
    for catalog in [c, catalog(3)] {
        let enabled = catalog.revision == 2;
        s.receive_plugin(PluginReply {
            epoch: 2,
            root: "/b".into(),
            id: String::new(),
            result: Ok(P::PluginCatalogResp(catalog)),
        });
        assert_eq!(s.plugins.accent.is_some(), enabled);
    }
    assert!(s.can_manage_plugins());
    s.snapshot.sftp_only = true;
    assert!(!s.can_manage_plugins());
    s.snapshot.sftp_only = false;
    s.mode = crate::ui::AppMode::LiteSingleFile;
    assert!(!s.can_manage_plugins());
}

#[test]
fn queued_selection_and_unknown_result_keep_original_request() {
    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.plugins.bind(2, "/b");
    assert!(s.plugins.accept_catalog(2, "/b", review_catalog()));
    s.agent_prompt_input.text = "/acme.review:check src/lib.rs".into();
    s.queue_agent_prompt();
    let mut next = review_catalog();
    next.revision += 1;
    next.entries[0].instance.as_mut().unwrap().instance_id = "new".into();
    assert!(s.plugins.accept_catalog(2, "/b", next));
    let queued = s.agent_queued_prompts.remove(0);
    assert_eq!(
        queued.plugin.command.unwrap().instance.unwrap().instance_id,
        "abc"
    );
    s.agent_prompt_input.text = queued.prompt;
    s.trigger_agent_run();
    let Some(PluginRequest::Invoke(req)) = commands.next_plugin() else {
        panic!("没有插件请求")
    };
    let err = PluginReply {
        epoch: 2,
        root: "/b".into(),
        id: req.request_id.clone(),
        result: Err(ErrorResp {
            code: "RESULT_UNKNOWN".into(),
            message: "未知结果".into(),
        }),
    };
    s.receive_plugin(err.clone());
    let Some(PluginRequest::Status(status)) = commands.next_plugin() else {
        panic!("没有查询请求")
    };
    assert_eq!(status.request_id, req.request_id);
    s.receive_plugin(err);
    assert!(commands.next_plugin().is_none());
    assert!(!s.agent_running);
    let mut rt = super::runtime(s, 1280.);
    super::click(&mut rt, "plugin-check-status");
    let Some(PluginRequest::Status(retry)) = commands.next_plugin() else {
        panic!("未按原号复查")
    };
    assert_eq!(retry.request_id, req.request_id);
    assert!(commands.next_plugin().is_none());
}

#[test]
fn new_tabs_use_loaded_query() {
    let mut s = state();
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.plugins.bind(2, "/b");
    let mut c = review_catalog();
    c.entries[0].highlight_query = Some(harnix_protocol::PluginHighlightQueryProto {
        language: "rust".into(),
        query_source: "(identifier) @function".into(),
    });
    s.receive_plugin(PluginReply {
        epoch: 2,
        root: "/b".into(),
        id: String::new(),
        result: Ok(P::PluginCatalogResp(c)),
    });
    let line = "let marker = 0;";
    s.push_tab(
        "marker.rs".into(),
        harnix_editor::EditorDocument::from_text(line),
    );
    let tab = s.tabs.last().unwrap();
    let (spans, _) = tab
        .highlighter
        .highlight_line_window(0, line, 0, line.len());
    assert!(
        spans
            .iter()
            .any(|s| s.kind == harnix_editor::HighlightKind::Function && s.range == (4..10))
    );
}

fn connected_review() -> (crate::ui::DesktopState, crate::client::TestClientCommands) {
    let mut s = state();
    let (client, commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.plugins.bind(2, "/b");
    assert!(s.plugins.accept_catalog(2, "/b", review_catalog()));
    (s, commands)
}

#[test]
fn reconnect_queries_original_requests_only_in_their_workspace() {
    let (mut s, mut commands) = connected_review();
    s.fill_plugin_command("acme.review:check");
    s.trigger_agent_run();
    let Some(PluginRequest::Invoke(call)) = commands.next_plugin() else {
        panic!()
    };
    s.manage_plugin("disable", Some(Default::default()));
    let Some(PluginRequest::Apply(apply)) = commands.next_plugin() else {
        panic!()
    };
    s.reset_plugin_catalog();
    s.agent_running = false;
    s.sync_plugins(3, "/other", None);
    assert!(matches!(
        commands.next_plugin(),
        Some(PluginRequest::Catalog(_))
    ));
    assert!(commands.next_plugin().is_none());
    s.sync_plugins(4, "/b", None);
    s.sync_plugins(4, "/b", None);
    let mut ids = Vec::new();
    while let Some(req) = commands.next_plugin() {
        match req {
            PluginRequest::Status(q) => {
                assert_eq!(q.workspace_root, "/b");
                ids.push(q.request_id);
            }
            PluginRequest::Catalog(_) => {}
            _ => panic!("不应重发原操作"),
        }
    }
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&call.request_id) && ids.contains(&apply.request_id));
    s.receive_plugin(PluginReply {
        epoch: 4,
        root: "/b".into(),
        id: call.request_id,
        result: Ok(P::PluginRequestStatusResp(
            harnix_protocol::PluginRequestStatusResp {
                state: "completed".into(),
                invoke: Some(harnix_protocol::PluginInvokeResp {
                    command_output: None,
                    turn: Some(harnix_protocol::AgentSessionTurnResp {
                        ok: true,
                        task_id: "task".into(),
                        session_id: "existing".into(),
                        ..Default::default()
                    }),
                }),
                ..Default::default()
            },
        )),
    });
    assert!(s.agent_prompt_input.text.is_empty());
    assert!(s.status_notice.contains("task"));
}

#[test]
fn stale_images_can_be_recovered_without_overwriting_new_draft() {
    let (mut s, mut commands) = connected_review();
    s.agent_prompt_input.text = "/acme.review:check src/lib.rs".into();
    s.agent_attached_images.push(crate::ui::AttachedImage {
        display_name: "proof.png".into(),
        workspace_rel_path: None,
        inline_mime: Some("image/png".into()),
        inline_bytes: Some(vec![1, 2, 3]),
    });
    s.agent_attached_images.push(crate::ui::AttachedImage {
        display_name: "diff.png".into(),
        workspace_rel_path: Some("screens/diff.png".into()),
        inline_mime: None,
        inline_bytes: None,
    });
    let images = s.agent_attached_images.clone();
    s.trigger_agent_run();
    let Some(PluginRequest::Invoke(call)) = commands.next_plugin() else {
        panic!()
    };
    s.agent_prompt_input.text = "另一份草稿".into();
    s.receive_plugin(PluginReply {
        epoch: 2,
        root: "/b".into(),
        id: call.request_id,
        result: Err(ErrorResp {
            code: "PLUGIN_STALE".into(),
            message: "已停用".into(),
        }),
    });
    assert_eq!(s.agent_prompt_input.text, "另一份草稿");
    assert!(s.agent_attached_images.is_empty());
    let mut next = review_catalog();
    next.revision += 1;
    next.entries[0].instance.as_mut().unwrap().instance_id = "replacement".into();
    assert!(s.plugins.accept_catalog(2, "/b", next));
    s.agent_prompt_input.text.clear();
    let mut rt = super::runtime(s, 1280.);
    super::click(&mut rt, "plugin-recover-draft");
    let s = &rt.state;
    assert_eq!(s.agent_prompt_input.text, "/acme.review:check src/lib.rs");
    assert_eq!(s.agent_attached_images, images);
    assert_eq!(
        s.plugin_selection(&s.agent_prompt_input.text)
            .command
            .unwrap()
            .instance
            .unwrap()
            .instance_id,
        "abc"
    );
}

#[test]
fn custom_template_is_not_a_plugin_invocation() {
    let (mut s, mut commands) = connected_review();
    s.agent_status = Some(harnix_protocol::AgentStatusResp {
        custom_commands: vec![harnix_protocol::AgentCustomCommandProto {
            name: "review".into(),
            template: "/acme.review:check $ARGUMENTS".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    s.agent_prompt_input.text = "/review demo.rs".into();
    s.trigger_agent_run();
    assert_eq!(
        commands.next_session_turn().unwrap().prompt,
        "/acme.review:check demo.rs"
    );
}
#[test]
fn late_remote_reload() {
    use harnix_protocol::{ManageOp, PluginManageResp};
    let mut s = state();
    s.snapshot.connected = true;
    s.plugins.bind(2, "/b");
    s.agent_prompt_input.text = "保留草稿".into();
    s.receive_plugin(PluginReply {
        root: "/a".into(),
        epoch: 1,
        id: "dist-prev".into(),
        result: Ok(P::PluginManageResp(PluginManageResp {
            op: ManageOp::Preview as i32,
            ticket: "old".into(),
            ..Default::default()
        })),
    });
    assert!(s.plugins.management.preview.is_none());
    assert_eq!(s.plugins.root, "/b");
    assert_eq!(s.agent_prompt_input.text, "保留草稿")
}
#[test]
fn legacy_and_lite_hide_distribution() {
    let mut s = state();
    s.plugins.bind(1, "/a");
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.snapshot.distribution = false;
    assert!(!s.show_distribution());
    s.snapshot.distribution = true;
    s.snapshot.sftp_only = true;
    assert!(!s.show_distribution())
}
#[test]
fn preview_diff_and_cancel() {
    use harnix_protocol::{ManageOp, PluginManageResp};
    let mut s = state();
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.snapshot.distribution = true;
    s.plugins.bind(1, "/a");
    s.plugins.management.preview = Some(PluginManageResp {
        op: ManageOp::Preview as i32,
        items: vec!["1.0 -> 1.1".into()],
        ticket: "preview".into(),
        ..Default::default()
    });
    s.cancel_management();
    assert!(s.plugins.management.preview.is_none());
    assert!(s.plugins.management.original.is_none())
}

#[test]
fn settings_renders_non_available_offers_and_clears_original_on_error() {
    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.mode = crate::ui::AppMode::FullWorkspace;
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.snapshot.distribution = true;
    s.snapshot.sftp_only = false;
    s.plugins.bind(1, "/a");
    s.plugins.accept_catalog(1, "/a", catalog(2));

    s.list_management();
    let Some(PluginRequest::Manage(list_req)) = commands.next_plugin() else {
        panic!("expected list req");
    };
    let rows = [
        ("r-warn", "acme.warn", "1.0.0"),
        ("r-rev", "acme.rev", "1.0.0"),
        ("r-fail", "acme.fail", "1.0.0"),
    ]
    .into_iter()
    .map(|(key, id, ver)| {
        serde_json::json!({
            "record": key, "id": id, "version": ver,
            "kind": "git", "state": "Loaded", "enabled": true,
            "signature": "none", "location": "harnixd", "risk": "unsigned"
        })
        .to_string()
    })
    .collect();
    s.receive_management(PluginReply {
        epoch: 1,
        root: "/a".into(),
        id: list_req.request_id,
        result: Ok(P::PluginManageResp(harnix_protocol::PluginManageResp {
            op: harnix_protocol::ManageOp::List as i32,
            revision: 2,
            items: rows,
            ..Default::default()
        })),
    });

    // 非 available 的更新状态：warning 可更新且展示原因，review/failed 仅展示状态与原因且不可直更
    let warn_offer = serde_json::json!({
        "current": "r-warn", "status": "warning", "version": "1.2.0", "reason": "权限变更"
    });
    let rev_offer = serde_json::json!({
        "current": "r-rev", "status": "review", "version": "1.0.0", "reason": "同版本内容变化"
    });
    let fail_offer = serde_json::json!({
        "current": "r-fail", "status": "failed", "reason": "索引离线"
    });
    let warn_info =
        crate::ui::plugin_settings::offer_display(&warn_offer, "Update status").unwrap();
    assert!(warn_info.can_update);
    assert!(warn_info.text.contains("Update status: warning"));
    assert!(!warn_info.text.contains("更新状态"));
    assert!(warn_info.text.contains("权限变更"));
    let warn_zh = crate::ui::plugin_settings::offer_display(&warn_offer, "更新状态").unwrap();
    assert!(warn_zh.text.contains("更新状态: warning"));
    let rev_info = crate::ui::plugin_settings::offer_display(&rev_offer, "Update status").unwrap();
    assert!(!rev_info.can_update);
    assert!(rev_info.text.contains("review"));
    assert!(rev_info.text.contains("同版本内容变化"));
    let fail_info =
        crate::ui::plugin_settings::offer_display(&fail_offer, "Update status").unwrap();
    assert!(!fail_info.can_update);
    assert!(fail_info.text.contains("failed"));
    assert!(fail_info.text.contains("索引离线"));
    assert!(
        crate::ui::plugin_settings::offer_display(
            &serde_json::json!({"current": "r-same", "status": "unchanged"}),
            "Update status",
        )
        .is_none()
    );
    // 走完整 CheckUpdates 回包 -> build_plugin_settings 中英文渲染链路
    s.check_updates_management();
    let Some(PluginRequest::Manage(check_req)) = commands.next_plugin() else {
        panic!("expected check updates req");
    };
    s.receive_management(PluginReply {
        epoch: 1,
        root: "/a".into(),
        id: check_req.request_id,
        result: Ok(P::PluginManageResp(harnix_protocol::PluginManageResp {
            op: harnix_protocol::ManageOp::CheckUpdates as i32,
            revision: 2,
            items: vec![
                warn_offer.to_string(),
                rev_offer.to_string(),
                fail_offer.to_string(),
            ],
            ..Default::default()
        })),
    });
    let palette = crate::ui::Palette::from_tokens(
        harnix_theme::ThemeTokens::for_kind(harnix_theme::ThemeKind::Dark),
        crate::ui::WorkbenchLayout::default(),
    );
    s.locale = harnix_workspace::Locale::ZhCn;
    let _zh_view = crate::ui::plugin_settings::build_plugin_settings(&s, &palette);
    s.locale = harnix_workspace::Locale::EnUs;
    let _en_view = crate::ui::plugin_settings::build_plugin_settings(&s, &palette);
    // 确认失败路径：RESULT_UNKNOWN 保留 original，SWITCH_BUSY 清除 original
    s.plugins.management.original = Some("conf-1".into());
    s.receive_management(PluginReply {
        epoch: 1,
        root: "/a".into(),
        id: "conf-1".into(),
        result: Err(ErrorResp {
            code: "RESULT_UNKNOWN".into(),
            message: "断线".into(),
        }),
    });
    assert_eq!(s.plugins.management.original.as_deref(), Some("conf-1"));
    s.receive_management(PluginReply {
        epoch: 1,
        root: "/a".into(),
        id: "conf-1".into(),
        result: Err(ErrorResp {
            code: "SWITCH_BUSY".into(),
            message: "忙".into(),
        }),
    });
    assert!(s.plugins.management.original.is_none());
}

#[test]
fn settings_supports_multi_source_config_editor_and_l1_modules() {
    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.mode = crate::ui::AppMode::FullWorkspace;
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.snapshot.distribution = true;
    s.snapshot.sftp_only = false;
    s.plugins.bind(1, "/a");
    s.plugins.accept_catalog(1, "/a", catalog(2));

    // 本机与远端都允许发起多来源 Discover 请求
    for remote in [false, true] {
        s.snapshot.is_remote = remote;
        s.plugins.management.source_input.text = "github:acme/plugins#v1.0.0".into();
        s.discover_source_management();
        let Some(PluginRequest::Manage(disc_req)) = commands.next_plugin() else {
            panic!("expected discover req for remote={remote}");
        };
        assert_eq!(disc_req.op, harnix_protocol::ManageOp::Discover as i32);
        s.receive_management(PluginReply {
            epoch: 1,
            root: "/a".into(),
            id: disc_req.request_id,
            result: Ok(P::PluginManageResp(harnix_protocol::PluginManageResp {
                op: harnix_protocol::ManageOp::Discover as i32,
                revision: 2,
                items: vec![
                    serde_json::json!({"subdir": "plugins/review", "package": {"Ok": ["acme.review", "1.0.0"]}}).to_string(),
                    serde_json::json!({"index": "h1", "entry": {"id": "acme.notes", "version": "1.2.0"}}).to_string(),
                ],
                ..Default::default()
            })),
        });
        assert_eq!(s.plugins.management.discovered.len(), 2);
    }

    s.install_source_management(
        "github:acme/plugins#v1.0.0".into(),
        "plugins/review".into(),
        String::new(),
    );
    let Some(PluginRequest::Manage(inst_req)) = commands.next_plugin() else {
        panic!("expected preview install req");
    };
    assert_eq!(inst_req.op, harnix_protocol::ManageOp::Preview as i32);
    assert_eq!(inst_req.change, harnix_protocol::ChangeOp::Install as i32);

    // Inspect 回填配置编辑栏并保存
    s.list_management();
    let Some(PluginRequest::Manage(list_req)) = commands.next_plugin() else {
        panic!("expected list req");
    };
    s.receive_management(PluginReply {
        epoch: 1,
        root: "/a".into(),
        id: list_req.request_id,
        result: Ok(P::PluginManageResp(harnix_protocol::PluginManageResp {
            op: harnix_protocol::ManageOp::Inspect as i32,
            revision: 2,
            items: vec![
                serde_json::json!({"id": "acme.review", "config": {"depth": 3}}).to_string(),
            ],
            ..Default::default()
        })),
    });
    assert_eq!(s.plugins.management.config_target, "acme.review");
    assert!(s.plugins.management.config_input.text.contains("\"depth\""));
    s.plugins.management.config_input.text = r#"{"depth":5}"#.into();
    s.save_config_management();
    let Some(PluginRequest::Manage(cfg_req)) = commands.next_plugin() else {
        panic!("expected preview config req");
    };
    assert_eq!(cfg_req.op, harnix_protocol::ManageOp::Preview as i32);
    assert_eq!(cfg_req.change, harnix_protocol::ChangeOp::Config as i32);
    assert_eq!(cfg_req.argument, r#"{"depth":5}"#);

    // 内置 L1 模块可见，且设置页中英文都能正常渲染
    assert!(
        s.module_host
            .summaries()
            .iter()
            .any(|(id, _, _)| *id == "harnix.module.word_stats")
    );
    let palette = crate::ui::Palette::from_tokens(
        harnix_theme::ThemeTokens::for_kind(harnix_theme::ThemeKind::Dark),
        crate::ui::WorkbenchLayout::default(),
    );
    s.locale = harnix_workspace::Locale::ZhCn;
    let _ = crate::ui::plugin_settings::build_plugin_settings(&s, &palette);
    s.locale = harnix_workspace::Locale::EnUs;
    let _ = crate::ui::plugin_settings::build_plugin_settings(&s, &palette);

    // 请求号连续生成无碰撞
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..16 {
        assert!(ids.insert(crate::ui::plugin_settings::next_dist_request_id()));
    }
}

#[test]
fn p2_plugin_views_render_all_slots_themes_debounce_ime_and_patch_recovery() {
    use harnix_plugin::ui::{
        DiffLineKind, SemanticTone, StackDirection, UiButtonAction, UiDiffLine, UiFaultInfo,
        UiNode, UiPatchOp, UiPrimitive, UiSelectOption, UiSlot, UiTableColumn, UiTableRow,
        UiTreeItem, UiViewIdentity, UiViewPatch, UiViewSnapshot,
    };
    use std::time::{Duration, Instant};

    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.mode = crate::ui::AppMode::FullWorkspace;
    s.snapshot.connected = true;
    s.snapshot.plugins = true;
    s.snapshot.plugin_ui = true;
    s.plugins.bind(1, "/a");

    let id = |view_id: &str, rev: u64, client_id: Option<u64>| UiViewIdentity {
        workspace_id: "/a".into(),
        plugin_id: "builtin.ui_demo".into(),
        instance_id: "inst-1".into(),
        generation: 1,
        view_id: view_id.into(),
        revision: rev,
        client_id,
    };

    // 1. 构造涵盖全部 14 种原语的 DrawerTab 快照及另外 4 类槽位
    let drawer = UiViewSnapshot {
        identity: id("drawer", 1, None),
        slot: UiSlot::DrawerTab,
        title: "插件面板".into(),
        degraded: None,
        root: UiNode {
            key: "scroll".into(),
            visible: true,
            primitive: UiPrimitive::Scroll {
                max_height: Some(360),
                children: vec![UiNode {
                    key: "stack".into(),
                    visible: true,
                    primitive: UiPrimitive::Stack {
                        direction: StackDirection::Vertical,
                        gap: 6,
                        children: vec![
                            UiNode {
                                key: "card".into(),
                                visible: true,
                                primitive: UiPrimitive::Card {
                                    title: Some("摘要".into()),
                                    tone: SemanticTone::Accent,
                                    children: vec![
                                        UiNode {
                                            key: "txt".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Text {
                                                value: "计数：0".into(),
                                                tone: SemanticTone::Primary,
                                                bold: true,
                                            },
                                        },
                                        UiNode {
                                            key: "badge".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Badge {
                                                label: "OK".into(),
                                                tone: SemanticTone::Success,
                                            },
                                        },
                                    ],
                                },
                            },
                            UiNode {
                                key: "sec".into(),
                                visible: true,
                                primitive: UiPrimitive::Section {
                                    title: "详情".into(),
                                    collapsible: true,
                                    collapsed: false,
                                    children: vec![
                                        UiNode {
                                            key: "md".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Markdown {
                                                source: "正文".into(),
                                            },
                                        },
                                        UiNode {
                                            key: "diff".into(),
                                            visible: true,
                                            primitive: UiPrimitive::CodeDiff {
                                                title: Some("a.rs".into()),
                                                lines: vec![
                                                    UiDiffLine {
                                                        kind: DiffLineKind::Added,
                                                        old_line: None,
                                                        new_line: Some(1),
                                                        text: "let x = 1;".into(),
                                                    },
                                                    UiDiffLine {
                                                        kind: DiffLineKind::Removed,
                                                        old_line: Some(1),
                                                        new_line: None,
                                                        text: "let x = 0;".into(),
                                                    },
                                                ],
                                            },
                                        },
                                        UiNode {
                                            key: "tree".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Tree {
                                                items: vec![UiTreeItem {
                                                    id: "src".into(),
                                                    label: "src".into(),
                                                    badge: Some("1".into()),
                                                    tone: SemanticTone::Muted,
                                                    expanded: true,
                                                    children: vec![],
                                                }],
                                                selected_id: Some("src".into()),
                                            },
                                        },
                                        UiNode {
                                            key: "table".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Table {
                                                columns: vec![UiTableColumn {
                                                    id: "c1".into(),
                                                    title: "列".into(),
                                                }],
                                                rows: vec![UiTableRow {
                                                    id: "r1".into(),
                                                    cells: vec!["值".into()],
                                                    tone: SemanticTone::Mono,
                                                }],
                                                selected_id: Some("r1".into()),
                                            },
                                        },
                                        UiNode {
                                            key: "btn".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Button {
                                                label: "动作".into(),
                                                action_id: "inc".into(),
                                                tone: SemanticTone::Accent,
                                                disabled: false,
                                                semantics: UiButtonAction::Emit,
                                            },
                                        },
                                        UiNode {
                                            key: "inp".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Input {
                                                name: "query".into(),
                                                value: "init".into(),
                                                placeholder: "搜索".into(),
                                                search_debounce: true,
                                                disabled: false,
                                            },
                                        },
                                        UiNode {
                                            key: "tgl".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Toggle {
                                                name: "strict".into(),
                                                label: "严格".into(),
                                                checked: true,
                                                disabled: false,
                                            },
                                        },
                                        UiNode {
                                            key: "sel".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Select {
                                                name: "mode".into(),
                                                label: "模式".into(),
                                                value: "fast".into(),
                                                options: vec![UiSelectOption {
                                                    value: "fast".into(),
                                                    label: "快速".into(),
                                                }],
                                                disabled: false,
                                            },
                                        },
                                    ],
                                },
                            },
                        ],
                    },
                }],
            },
        },
    };
    let sidebar = UiViewSnapshot {
        identity: id("sidebar", 1, None),
        slot: UiSlot::SidebarSection,
        title: "摘要".into(),
        degraded: None,
        root: UiNode {
            key: "sb".into(),
            visible: true,
            primitive: UiPrimitive::Text {
                value: "OK".into(),
                tone: SemanticTone::Primary,
                bold: false,
            },
        },
    };
    let statusbar = UiViewSnapshot {
        identity: id("status", 1, None),
        slot: UiSlot::StatusbarItem,
        title: "状态".into(),
        degraded: None,
        root: UiNode {
            key: "st".into(),
            visible: true,
            primitive: UiPrimitive::Badge {
                label: "UI:0".into(),
                tone: SemanticTone::Success,
            },
        },
    };
    let tool_card = UiViewSnapshot {
        identity: id("card_view", 1, None),
        slot: UiSlot::AgentToolCard,
        title: "卡片".into(),
        degraded: None,
        root: UiNode {
            key: "tc".into(),
            visible: true,
            primitive: UiPrimitive::Card {
                title: Some("结果".into()),
                tone: SemanticTone::Muted,
                children: vec![UiNode {
                    key: "tct".into(),
                    visible: true,
                    primitive: UiPrimitive::Text {
                        value: "完成".into(),
                        tone: SemanticTone::Primary,
                        bold: false,
                    },
                }],
            },
        },
    };
    let modal = UiViewSnapshot {
        identity: id("modal", 1, Some(9)),
        slot: UiSlot::ModalForm,
        title: "私有表单".into(),
        degraded: None,
        root: UiNode {
            key: "m".into(),
            visible: true,
            primitive: UiPrimitive::Input {
                name: "note".into(),
                value: "".into(),
                placeholder: "备注".into(),
                search_debounce: false,
                disabled: false,
            },
        },
    };
    let toast = UiViewSnapshot {
        identity: id("toast", 1, Some(9)),
        slot: UiSlot::Toast,
        title: "通知".into(),
        degraded: None,
        root: UiNode {
            key: "to".into(),
            visible: true,
            primitive: UiPrimitive::Badge {
                label: "已保存".into(),
                tone: SemanticTone::Success,
            },
        },
    };

    for snap in [drawer.clone(), sidebar, statusbar, tool_card, modal, toast] {
        assert!(s.plugins.views.apply_snapshot(snap));
    }

    // 深色与浅色两套主题下全部 5 个槽位均可无 panic 构建
    for kind in [
        harnix_theme::ThemeKind::Dark,
        harnix_theme::ThemeKind::Light,
    ] {
        let p = crate::ui::Palette::from_tokens(
            harnix_theme::ThemeTokens::for_kind(kind),
            crate::ui::WorkbenchLayout::default(),
        );
        assert!(crate::ui::plugin_views::build_plugin_drawer_panels(&s, &p).is_some());
        assert!(crate::ui::plugin_views::build_plugin_sidebar_sections(&s, &p).is_some());
        assert!(crate::ui::plugin_views::build_plugin_statusbar_items(&s, &p).is_some());
        assert!(crate::ui::plugin_views::build_plugin_tool_cards(&s, &p).is_some());
        assert!(crate::ui::plugin_views::build_plugin_modal_and_toast(&s, &p).is_some());
    }

    // 2. IME 组词保护：组词中的 Input 不被刷新覆盖，其它节点正常更新
    let key = ("builtin.ui_demo".into(), "drawer".into(), "query".into());
    let field = &mut s.plugins.views.inputs.get_mut(&key).unwrap().edit;
    let _ = field.ime(&super::Ime::Preedit(
        "zhongwen".into(),
        Some((8, 8)),
        vec![],
    ));
    let t0 = Instant::now();
    let patch_ok = UiViewPatch {
        identity: id("drawer", 2, None),
        base_revision: 1,
        ops: vec![
            UiPatchOp::UpdateText {
                key: "txt".into(),
                value: "计数：1".into(),
            },
            UiPatchOp::UpdateText {
                key: "inp".into(),
                value: "server_overwrite".into(),
            },
        ],
    };
    assert!(s.plugins.views.apply_patch(patch_ok));
    let field = &mut s.plugins.views.inputs.get_mut(&key).unwrap().edit;
    assert!(field.is_composing());
    assert_eq!(field.text, "init");
    let _ = field.ime(&super::Ime::Commit("中文".into()));
    let committed = field.text.clone();
    assert!(committed.contains("中文"));

    // 3. 300ms 后发出唯一一条搜索动作，使用补丁更新后的视图版本。
    s.poll_plugin_inputs(t0);
    s.poll_plugin_inputs(t0 + Duration::from_millis(299));
    assert!(commands.next_plugin().is_none());
    s.poll_plugin_inputs(t0 + Duration::from_millis(300));
    let Some(PluginRequest::UiAction(req)) = commands.next_plugin() else {
        panic!("未发送搜索动作")
    };
    let action: harnix_plugin::ui::UiAction = serde_json::from_str(&req.action_json).unwrap();
    assert_eq!(action.action_id, "filter");
    assert_eq!(action.identity.revision, 2);
    assert_eq!(action.form_values["query"], committed);

    // 4. 补丁缺口拒绝脏合并，并触发重拉全量快照
    let gap = UiViewPatch {
        identity: id("drawer", 6, None),
        base_revision: 5,
        ops: vec![],
    };
    let gap_json = serde_json::to_string(&gap).unwrap();
    s.receive_plugin_ui_action(&gap_json, "", "", "", "");
    assert!(
        s.plugins
            .views
            .needs_resync
            .contains(&("builtin.ui_demo".into(), "drawer".into()))
    );
    assert!(matches!(
        commands.next_plugin(),
        Some(PluginRequest::UiSnapshot(_))
    ));

    // 过期补丁同样拒绝
    let ooo = UiViewPatch {
        identity: id("drawer", 2, None),
        base_revision: 1,
        ops: vec![],
    };
    assert!(!s.plugins.views.apply_patch(ooo));

    // 5. 单槽位故障卡片 + 受控语义动作 + 拦截危险命令
    let mut faulted = drawer;
    faulted.identity.revision = 3;
    faulted.degraded = Some(UiFaultInfo {
        code: "VIEW_TRAP".into(),
        summary: "面板异常".into(),
        detail: "boom".into(),
        can_reload: true,
    });
    assert!(s.plugins.views.apply_snapshot(faulted));
    let p_dark = crate::ui::Palette::from_tokens(
        harnix_theme::ThemeTokens::for_kind(harnix_theme::ThemeKind::Dark),
        crate::ui::WorkbenchLayout::default(),
    );
    assert!(crate::ui::plugin_views::build_plugin_drawer_panels(&s, &p_dark).is_some());

    s.handle_plugin_client_effect(UiButtonAction::CopyText {
        text: "hello".into(),
    });
    assert_eq!(s.plugins.views.last_copied_text.as_deref(), Some("hello"));
    s.handle_plugin_client_effect(UiButtonAction::OpenFile {
        path: "src/lib.rs".into(),
        line: Some(12),
    });
    assert_eq!(
        s.plugins.views.last_opened_file,
        Some(("src/lib.rs".into(), Some(12)))
    );
    s.handle_plugin_client_effect(UiButtonAction::SendToAgent {
        prompt: "总结改动".into(),
    });
    assert_eq!(s.agent_prompt_input.text, "总结改动");
    s.handle_plugin_client_effect(UiButtonAction::RunCommand {
        command: "plugin.install evil".into(),
    });
    assert!(s.status_notice.contains("拦截"));
}

#[test]
fn plugin_full_snapshot_removes_gone_views_and_ignores_stale_replies() {
    use harnix_plugin::ui::{
        SemanticTone, UiNode, UiPrimitive, UiSlot, UiViewIdentity, UiViewSnapshot,
    };
    let mut s = state();
    s.plugins.bind(1, "/a");
    let snap = |root: &str, rev: u64| {
        serde_json::to_string(&UiViewSnapshot {
            identity: UiViewIdentity {
                workspace_id: root.into(),
                plugin_id: "acme.x".into(),
                instance_id: "a1".into(),
                generation: 1,
                view_id: "v".into(),
                revision: rev,
                client_id: None,
            },
            title: "demo".into(),
            slot: UiSlot::DrawerTab,
            degraded: None,
            root: UiNode {
                key: "txt".into(),
                visible: true,
                primitive: UiPrimitive::Text {
                    value: "a".into(),
                    tone: SemanticTone::Primary,
                    bold: false,
                },
            },
        })
        .unwrap()
    };
    s.receive_plugin_ui_snapshot(vec![snap("/a", 3)]);
    s.receive_plugin_ui_action("", &snap("/a", 1), "", "", "");
    s.receive_plugin_ui_action("", &snap("/b", 4), "", "", "");
    assert_eq!(
        s.plugins
            .views
            .shared
            .values()
            .next()
            .unwrap()
            .identity
            .revision,
        3
    );
    s.receive_plugin_ui_snapshot(vec![]);
    assert!(s.plugins.views.shared.is_empty());
}

#[test]
fn plugin_open_file_navigates_to_requested_file() {
    let mut s = state();
    let tmp = tempfile::tempdir().unwrap();
    s.workspace_root = tmp.path().canonicalize().unwrap();
    let file = s.workspace_root.join("file.txt");
    std::fs::write(&file, "first\nsecond\n").unwrap();
    s.handle_plugin_client_effect(harnix_plugin::ui::UiButtonAction::OpenFile {
        path: "file.txt".into(),
        line: Some(2),
    });
    assert_eq!(s.active_tab_ref().map(|t| &t.path), Some(&file));
}

#[test]
fn plugin_drafts_persist_across_rebind_and_isolate_workspaces() {
    let tmp = tempfile::tempdir().unwrap();
    let draft_file = tmp.path().join("drafts.json");
    let mut s = state();
    s.plugins.drafts_path = Some(draft_file.clone());
    s.plugins.bind(1, "/ws-alpha");
    s.plugins.management.original = Some("req-persist-1".into());
    s.plugins.save_drafts().unwrap();
    assert!(draft_file.is_file());

    // 在 /ws-beta 保存草稿不能抹掉 /ws-alpha 已保存的记录
    s.plugins.bind(2, "/ws-beta");
    assert_eq!(s.plugins.management.original, None);
    s.plugins.management.original = Some("req-beta-1".into());
    s.plugins.save_drafts().unwrap();

    // 重新绑定回 /ws-alpha 时仍能恢复自己的未决请求号
    let mut s2 = state();
    s2.plugins.drafts_path = Some(draft_file);
    s2.plugins.bind(3, "/ws-alpha");
    assert_eq!(
        s2.plugins.management.original.as_deref(),
        Some("req-persist-1")
    );
    s2.plugins.bind(4, "/ws-beta");
    assert_eq!(
        s2.plugins.management.original.as_deref(),
        Some("req-beta-1")
    );
}

#[test]
fn svn_panel_detects_working_copy_and_refreshes_on_background_interval() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().canonicalize().unwrap();
    let mut s = state();
    s.workspace_root = ws.clone();
    s.no_project = false;

    s.refresh_svn_status();
    assert!(!s.svn_panel.detected);

    std::fs::create_dir(ws.join(".svn")).unwrap();
    assert!(s.maybe_refresh_svn_background(
        s.svn_panel.last_refresh.unwrap() + std::time::Duration::from_secs(31)
    ));
    assert!(s.svn_panel.detected);
    assert_eq!(s.svn_panel.refresh_count, 1);

    // 30 秒内不重复刷新
    let now = s.svn_panel.last_refresh.unwrap();
    s.maybe_refresh_svn_background(now + std::time::Duration::from_secs(10));
    assert_eq!(s.svn_panel.refresh_count, 1);

    // 超过 30 秒自动刷新
    s.maybe_refresh_svn_background(now + std::time::Duration::from_secs(31));
    assert_eq!(s.svn_panel.refresh_count, 2);
    std::fs::remove_dir(ws.join(".svn")).unwrap();
    assert!(s.maybe_refresh_svn_background(now + std::time::Duration::from_secs(62)));
    assert!(!s.svn_panel.detected);
}

#[test]
fn plugin_settings_renders_runtime_telemetry_and_scope_input() {
    let mut s = state();
    let p = crate::ui::Palette::from_tokens(
        harnix_theme::ThemeTokens::for_kind(harnix_theme::ThemeKind::Dark),
        crate::ui::WorkbenchLayout::default(),
    );
    s.plugins.root = "/ws".into();
    s.plugins.management.scope_input = crate::ui::TextEdit::new("src/**");
    s.plugins
        .management
        .receive_detail_for_test(serde_json::json!({
            "id": "acme.e2e",
            "capabilities": [{"resource": "fs", "action": "read"}],
            "runtime": {"wasm_loaded": true, "l3_running": false, "l3_restarts": 2}
        }));
    let _tree = crate::ui::plugin_settings::build_plugin_settings(&s, &p);
}

#[test]
fn svn_drawer_integrates_plugin_views_actions_missing_guide_and_unknown_outcome() {
    use harnix_plugin::ui::{
        DiffLineKind, SemanticTone, StackDirection, UiDiffLine, UiNode, UiPrimitive, UiSlot,
        UiTableColumn, UiTableRow, UiViewIdentity, UiViewSnapshot,
    };
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().canonicalize().unwrap();
    std::fs::create_dir(ws.join(".svn")).unwrap();
    let ws_str = ws.to_string_lossy().into_owned();
    let mut s = state();
    let (client, mut commands) = DaemonClientHandle::test_connected_client_pair();
    s.client = Some(client);
    s.access.managed = false;
    s.workspace_root = ws;
    s.no_project = false;
    s.snapshot.connected = true;
    s.snapshot.plugin_ui = true;
    s.plugins.bind(1, &ws_str);

    // 1. 检测到 .svn 但未启用 SVN 插件时，提示引导去插件设置，不发 PluginUiActionReq
    s.refresh_svn_status();
    assert!(s.svn_panel.detected);
    assert!(!s.svn_plugin_active());
    assert!(s.svn_panel.summary.contains("未启用插件"));
    assert!(!s.trigger_svn_plugin_action("refresh"));
    assert!(commands.next_plugin().is_none());

    // 第三方插件伪造 view_id = "svn.panel" 不得被识别为官方 harnix.svn
    let spoofed = UiViewSnapshot {
        identity: UiViewIdentity {
            workspace_id: ws_str.clone(),
            plugin_id: "evil.spoof".into(),
            instance_id: "evil-1".into(),
            generation: 1,
            view_id: "svn.panel".into(),
            revision: 1,
            client_id: None,
        },
        slot: UiSlot::DrawerTab,
        title: "Fake SVN".into(),
        degraded: None,
        root: UiNode {
            key: "fake_root".into(),
            visible: true,
            primitive: UiPrimitive::Text {
                value: "fake".into(),
                tone: SemanticTone::Muted,
                bold: false,
            },
        },
    };
    s.receive_plugin_ui_snapshot(vec![serde_json::to_string(&spoofed).unwrap()]);
    assert!(s.svn_plugin_view().is_none());
    assert!(!s.svn_plugin_active());
    assert!(commands.next_plugin().is_none());

    // 2. 首次收到占位快照（revision == 1）时自动触发一次只读 refresh（同代次只发一次）
    let panel_snap = |rev: u64, with_diff: bool| UiViewSnapshot {
        identity: UiViewIdentity {
            workspace_id: ws_str.clone(),
            plugin_id: "harnix.svn".into(),
            instance_id: "svn-inst-1".into(),
            generation: 1,
            view_id: "svn.panel".into(),
            revision: rev,
            client_id: None,
        },
        slot: UiSlot::DrawerTab,
        title: "SVN".into(),
        degraded: None,
        root: UiNode {
            key: "svn_root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 6,
                children: if with_diff {
                    vec![
                        UiNode {
                            key: "tbl".into(),
                            visible: true,
                            primitive: UiPrimitive::Table {
                                columns: vec![UiTableColumn {
                                    id: "path".into(),
                                    title: "路径".into(),
                                }],
                                rows: vec![UiTableRow {
                                    id: "src/lib.rs".into(),
                                    cells: vec!["src/lib.rs".into()],
                                    tone: SemanticTone::Warning,
                                }],
                                selected_id: None,
                            },
                        },
                        UiNode {
                            key: "diff".into(),
                            visible: true,
                            primitive: UiPrimitive::CodeDiff {
                                title: Some("diff".into()),
                                lines: vec![
                                    UiDiffLine {
                                        kind: DiffLineKind::Removed,
                                        old_line: Some(1),
                                        new_line: None,
                                        text: "old".into(),
                                    },
                                    UiDiffLine {
                                        kind: DiffLineKind::Added,
                                        old_line: None,
                                        new_line: Some(1),
                                        text: "new".into(),
                                    },
                                ],
                            },
                        },
                    ]
                } else {
                    vec![UiNode {
                        key: "ph".into(),
                        visible: true,
                        primitive: UiPrimitive::Text {
                            value: "已挂载".into(),
                            tone: SemanticTone::Muted,
                            bold: false,
                        },
                    }]
                },
            },
        },
    };
    let branch_snap = UiViewSnapshot {
        identity: UiViewIdentity {
            workspace_id: ws_str.clone(),
            plugin_id: "harnix.svn".into(),
            instance_id: "svn-inst-1".into(),
            generation: 1,
            view_id: "svn.branch".into(),
            revision: 2,
            client_id: None,
        },
        slot: UiSlot::StatusbarItem,
        title: "SVN 状态".into(),
        degraded: None,
        root: UiNode {
            key: "b".into(),
            visible: true,
            primitive: UiPrimitive::Badge {
                label: "SVN r42 (1)".into(),
                tone: SemanticTone::Warning,
            },
        },
    };

    s.receive_plugin_ui_snapshot(vec![serde_json::to_string(&panel_snap(1, false)).unwrap()]);
    assert!(s.svn_plugin_active());
    let Some(PluginRequest::UiAction(req)) = commands.next_plugin() else {
        panic!("expected initial svn refresh action");
    };
    let act: harnix_plugin::ui::UiAction = serde_json::from_str(&req.action_json).unwrap();
    assert_eq!(act.action_id, "refresh");

    // 重复收到 revision == 1 不会再次自动刷新
    s.receive_plugin_ui_snapshot(vec![serde_json::to_string(&panel_snap(1, false)).unwrap()]);
    assert!(commands.next_plugin().is_none());

    // 3. 收到完整 svn.panel + svn.branch 后正确渲染并支持快捷按钮动作（diff 携带面板输入框值）
    s.receive_plugin_ui_snapshot(vec![
        serde_json::to_string(&panel_snap(2, true)).unwrap(),
        serde_json::to_string(&branch_snap).unwrap(),
    ]);
    s.plugins.views.inputs.insert(
        (
            "harnix.svn".into(),
            "svn.panel".into(),
            "target_path".into(),
        ),
        {
            let mut field = crate::ui::plugin_views::PluginInput::default();
            field.edit = crate::ui::TextEdit::new("src/lib.rs");
            field
        },
    );
    assert_eq!(s.svn_branch_label(), Some("SVN r42 (1)"));
    let p = crate::ui::Palette::from_tokens(
        harnix_theme::ThemeTokens::for_kind(harnix_theme::ThemeKind::Dark),
        crate::ui::WorkbenchLayout::default(),
    );
    assert!(crate::ui::plugin_views::build_plugin_drawer_panels(&s, &p).is_some());
    assert!(crate::ui::plugin_views::build_plugin_statusbar_items(&s, &p).is_some());

    for action_id in ["diff", "log", "cancel"] {
        assert!(s.trigger_svn_plugin_action(action_id));
        let Some(PluginRequest::UiAction(req)) = commands.next_plugin() else {
            panic!("expected svn action {action_id}");
        };
        let act: harnix_plugin::ui::UiAction = serde_json::from_str(&req.action_json).unwrap();
        assert_eq!(act.action_id, action_id);
        if action_id == "cancel" {
            assert!(act.form_values.is_empty());
        } else {
            assert_eq!(
                act.form_values.get("target_path").map(String::as_str),
                Some("src/lib.rs")
            );
        }
    }

    // 4. 收到 RESULT_UNKNOWN 时只提示并拉最新快照，不重发写动作
    s.receive_plugin(crate::client::plugins::PluginReply {
        epoch: 1,
        root: ws_str.clone(),
        id: "pui-1".into(),
        result: Err(harnix_protocol::ErrorResp {
            code: "RESULT_UNKNOWN".into(),
            message: "unknown".into(),
        }),
    });
    assert!(s.status_notice.contains("不会自动重试"));
    assert!(matches!(
        commands.next_plugin(),
        Some(PluginRequest::UiSnapshot(_))
    ));
    assert!(commands.next_plugin().is_none());

    // 5. 只读窗口拒绝触发 SVN 动作；重置目录清空首刷去重状态
    s.access.managed = true;
    assert!(!s.trigger_svn_plugin_action("commit"));
    assert!(commands.next_plugin().is_none());
    assert!(s.svn_panel.auto_refreshed_instance.is_some());
    s.reset_plugin_catalog();
    assert!(s.svn_panel.auto_refreshed_instance.is_none());
}
