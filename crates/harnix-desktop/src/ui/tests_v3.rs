use super::*;
use harnix_protocol::{AgentPendingPatch, PtyOpenResp};
use rune::{Env, Runtime};

fn state() -> DesktopState {
    DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now())
}
fn runtime(s: DesktopState, width: f32) -> Runtime<DesktopState> {
    let mut rt = Runtime::new(s, view_desktop, (width, 800.), Env::new(true, 1.));
    rt.on_key = Some(on_key);
    rt.frame(0.);
    rt
}
fn rect(rt: &Runtime<DesktopState>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}
fn bounds(rt: &Runtime<DesktopState>, key: &str) -> [f32; 4] {
    rect(rt, key).unwrap_or_else(|| panic!("找不到 {key}"))
}
fn click(rt: &mut Runtime<DesktopState>, key: &str) {
    let [x, y, w, h] = bounds(rt, key);
    let (x, y) = (x + w / 2., y + h / 2.);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    for _ in 0..64 {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn lsp_references_let_me_choose_the_second_file_and_utf16_column() {
    let root = tempfile::tempdir().unwrap();
    let mut s = state();
    s.workspace_root = root.path().canonicalize().unwrap();
    let first = s.workspace_root.join("lib.rs");
    let second = s.workspace_root.join("main.rs");
    std::fs::write(&first, "pub fn add() {}\n").unwrap();
    std::fs::write(&second, "fn main() {\n    /*🦀*/ add();\n}\n").unwrap();
    s.open_file(&first);
    s.show_tab(DrawerTab::Lsp);
    let query = |locations| ClientEvent::LspQuery {
        kind: "references".into(),
        resp: harnix_protocol::LspQueryResp {
            locations,
            ..Default::default()
        },
    };
    let location = |path: &Path, line, col_utf16| harnix_protocol::LspLocation {
        file_path: path.to_string_lossy().into_owned(),
        line,
        col_utf16,
        ..Default::default()
    };
    s.handle_client_event(query(vec![
        location(&first, 0, 7),
        location(&second, 1, 11),
    ]));
    assert_eq!(s.drawer_tab, DrawerTab::Lsp);
    assert_eq!(
        s.active_tab_ref().unwrap().caret_pos(),
        TextPosition::new(0, 0)
    );
    let mut rt = runtime(s, 1280.);
    bounds(&rt, "lsp-ref-btn");
    bounds(&rt, "lsp-location-0");
    click(&mut rt, "lsp-location-1");
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    let tab = rt.state.active_tab_ref().unwrap();
    assert_eq!(tab.path, second);
    assert_eq!(tab.caret_pos(), TextPosition::new(1, 11));
    rt.state.show_tab(DrawerTab::Lsp);
    rt.state.handle_client_event(query(vec![]));
    rt.frame(0.016);
    assert!(rect(&rt, "lsp-location-0").is_none());
    rt.state.jump_to_file_location("missing.rs", 0, 0, None);
    assert_eq!(
        rt.state.active_tab_ref().unwrap().caret_pos(),
        TextPosition::new(1, 11)
    );
}

#[test]
fn lsp_empty_results_distinguish_indexing_from_no_match() {
    let mut s = state();
    for kind in ["definition", "references", "hover"] {
        for indexing in [true, false] {
            s.handle_client_event(ClientEvent::LspQuery {
                kind: kind.into(),
                resp: harnix_protocol::LspQueryResp {
                    indexing: Some(indexing),
                    ..Default::default()
                },
            });
            let message = if kind == "hover" {
                &s.lsp_hover
            } else {
                &s.status_notice
            };
            assert_eq!(
                message.contains(s.tr("索引", "Indexing")),
                indexing,
                "{kind} {message}"
            );
        }
    }
}

#[test]
fn prototype_layout_at_desktop_overlay_and_mobile_widths() {
    let mut rt = runtime(state(), 1280.);
    assert_eq!(bounds(&rt, "left-rail"), [0., 0., 220., 776.]);
    assert_eq!(bounds(&rt, "agent-stage"), [221., 0., 546., 776.]);
    assert_eq!(bounds(&rt, "right-drawer"), [768., 0., 512., 776.]);
    assert_eq!(bounds(&rt, "statusbar"), [0., 776., 1280., 24.]);
    assert_eq!(bounds(&rt, "composer-card"), [233., 629., 522., 135.]);
    assert!(rect(&rt, "agent-welcome").is_some());
    click(&mut rt, "launcher-Files");
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    assert_eq!(bounds(&rt, "embedded-tree")[2..], [512., 199.]);
    click(&mut rt, "drawer-wide");
    assert!(rt.state.drawer_wide);
    assert!(rect(&rt, "left-rail").is_none());
    assert!(
        (bounds(&rt, "right-drawer")[2] - 845.).abs() < 1.,
        "{:?}",
        bounds(&rt, "right-drawer")
    );
    assert_eq!(bounds(&rt, "embedded-tree")[2].round(), 210.);
    click(&mut rt, "stage-show-left-btn");
    assert!(rect(&rt, "left-rail").is_some());
    let mut rt = runtime(state(), 950.);
    assert!(rect(&rt, "left-rail").is_none());
    assert_eq!(bounds(&rt, "right-drawer")[2], 380.);
    click(&mut rt, "drawer-close");
    assert!(rect(&rt, "right-drawer").is_none());
    assert_eq!(bounds(&rt, "composer-card")[2].round(), 720.);
    let mut rt = runtime(state(), 390.);
    assert!(rect(&rt, "right-drawer").is_none());
    assert!(rect(&rt, "left-rail").is_none());
    assert!(rect(&rt, "agent-open-model-settings-btn").is_none());
    assert!(bounds(&rt, "agent-send-btn")[0] < 358.);
    click(&mut rt, "mobile-SSH 终端");
    assert_eq!(bounds(&rt, "right-drawer")[2], 390.);
    assert!(rect(&rt, "agent-prompt-box").is_none());
    click(&mut rt, "pty-max");
    click(&mut rt, "mobile-Agent");
    assert!(rect(&rt, "agent-prompt-box").is_some());
    assert!(!rt.state.terminal_max);
}

#[test]
fn review_and_composer_share_selection_for_the_active_session() {
    let mut s = state();
    s.snapshot.connected = true;
    s.apply_loaded_session_json(r#"{"session_id":"a","patch_ids":["one","two"]}"#);
    let patch = |name: &str| AgentPendingPatch {
        patch_id: name.into(),
        rel_path: name.into(),
        status: "pending".into(),
        task_id: "other".into(),
        unified_diff: "@@ -1 +1 @@\n-before\n+after".into(),
        ..Default::default()
    };
    s.agent_status = Some(AgentStatusResp {
        pending_patches: vec![patch("one"), patch("two"), patch("outside")],
        ..Default::default()
    });
    s.show_tab(DrawerTab::Review);
    let mut rt = runtime(s, 1280.);
    assert_eq!(rt.state.pending_count(), 2);
    assert!(rect(&rt, "select-outside").is_none());
    assert!(rect(&rt, "strip-approve").is_some());
    click(&mut rt, "select-one");
    assert!(rt.state.unchecked_patches.contains("one"));
    click(&mut rt, "select-two");
    assert_eq!(rt.state.unchecked_patches.len(), 2);
    click(&mut rt, "new-session-btn");
    assert_eq!(rt.state.pending_count(), 0);
    assert!(rect(&rt, "strip-approve").is_none());
    assert!(rect(&rt, "review-approve").is_none());
    assert_eq!(rt.state.pending_count(), 0);
}

#[test]
fn keyboard_palette_opens_and_runs_the_selected_command() {
    let mut rt = runtime(state(), 1280.);
    rt.key(KeyEvent {
        key: Key::Command('k'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.frame(0.016);
    for _ in 0..64 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.command_palette_open);
    assert!(rect(&rt, "palette-input").is_some());
    rt.key(KeyEvent {
        key: Key::Text("view.toggle_theme".into()),
        mods: Default::default(),
    });
    rt.frame(0.032);
    assert_eq!(rt.state.palette_input.text, "view.toggle_theme");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Default::default(),
    });
    rt.frame(0.048);
    assert!(!rt.state.command_palette_open);
    assert_eq!(rt.state.theme_kind, ThemeKind::Light);
}

#[test]
fn terminal_output_and_unsent_commands_stay_with_their_session() {
    let mut s = state();
    let opened = |id| PtyOpenResp {
        session_id: id,
        accepted: true,
        ..Default::default()
    };
    s.handle_client_event(ClientEvent::PtyOpened(opened(3)));
    s.pty_cmd_input = TextEdit::new("primary");
    s.handle_client_event(ClientEvent::SplitOpened(opened(5)));
    s.terminal.input = TextEdit::new("secondary");
    for id in [3, 5, 7] {
        s.handle_client_event(ClientEvent::PtyOutput {
            session_id: id,
            bytes: format!("output-{id}").into_bytes(),
        });
    }
    assert_eq!(s.terminal.grids[0].screen().unwrap().contents(), "output-3");
    assert_eq!(s.terminal.grids[1].screen().unwrap().contents(), "output-5");
    s.handle_client_event(ClientEvent::PtyOpened(opened(7)));
    assert!(s.pty_cmd_input.text.is_empty());
    s.handle_client_event(ClientEvent::PtyOpened(opened(3)));
    assert_eq!(s.pty_cmd_input.text, "primary");
    assert_eq!(s.terminal.input.text, "secondary");
}

#[test]
fn lite_has_no_workspace_controls_and_can_split_markdown() {
    let mut s = DesktopState::new(AppMode::LiteSingleFile, None, None, false, Instant::now());
    s.push_tab("doc.md".into(), EditorDocument::from_text("# 标题\n正文"));
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "agent-stage").is_none());
    assert!(rect(&rt, "right-drawer").is_none());
    assert_eq!(bounds(&rt, "outline")[2], 207.);
    click(&mut rt, "markdown-2");
    assert!(rt.state.split_preview);
    assert!(rect(&rt, "markdown-preview-viewport").is_some());
    assert!(rect(&rt, "editor-rows").is_some());
    assert!(rt.state.client.is_none());
}

#[test]
fn late_session_response_and_transfer_error_leave_the_current_turn_intact() {
    let mut s = state();
    let generation = s.session_generation;
    s.start_new_session();
    s.agent_running = true;
    s.handle_client_event(ClientEvent::AgentSessionLoaded(
        generation,
        harnix_protocol::AgentSessionGetResp {
            ok: true,
            session_json: r#"{"session_id":"old","patch_ids":["old-patch"]}"#.into(),
            ..Default::default()
        },
    ));
    s.handle_client_event(ClientEvent::TransferFailed {
        rel_path: "file".into(),
        message: "已取消".into(),
    });
    assert!(s.agent_active_session_id.is_empty());
    assert!(s.session_patch_ids.is_empty());
    assert!(s.agent_running);
    assert!(s.transfer_history.last().unwrap().contains("已取消"));
}

#[test]
fn conflict_preview_keeps_the_buffer_undo_stack_and_disk_unchanged() {
    let path = std::env::temp_dir().join(format!(
        "harnix-preview-{}-{}.rs",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let original = "fn main() {}\n";
    let disk = "fn other() {}\n";
    std::fs::write(&path, original).unwrap();
    let mut s = state();
    s.open_file(&path);
    let tab = s.active_tab_mut().unwrap();
    tab.doc.insert_at_cursors(&mut tab.cursors, "pub ");
    tab.sync_derived();
    std::fs::write(&path, disk).unwrap();
    s.save_active(false);
    let mut rt = runtime(s, 1280.);
    click(&mut rt, "conflict-diff-btn");
    assert!(rect(&rt, "conflict-preview").is_some());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), disk);
    std::fs::remove_file(path).unwrap();
    let tab = rt.state.active_tab_mut().unwrap();
    assert_eq!(tab.doc.export_string(), format!("pub {original}"));
    assert!(tab.doc.undo(&mut tab.cursors));
    assert_eq!(tab.doc.export_string(), original);
}

#[test]
fn mcp_form_opens_on_request_and_keeps_the_draft() {
    let mut s = state();
    s.open_settings(SettingsSection::Extensions);
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "mcp-draft-name-input").is_none());
    click(&mut rt, "mcp-add-btn");
    assert!(rect(&rt, "mcp-draft-name-input").is_some());
    rt.state.mcp_draft_name = TextEdit::new("filesystem");
    click(&mut rt, "mcp-add-btn");
    assert!(!rt.state.mcp_form_open);
    assert_eq!(rt.state.mcp_draft_name.text, "filesystem");
}

#[test]
fn overlay_shortcut_and_hidden_editor_follow_window_layout() {
    let mut s = state();
    s.push_tab("main.rs".into(), EditorDocument::from_text("fn main() {}"));
    s.show_tab(DrawerTab::Launcher);
    let mut rt = runtime(s, 950.);
    rt.key(KeyEvent {
        key: Key::Text("abc".into()),
        mods: Default::default(),
    });
    rt.frame(1. / 60.);
    assert!(!rt.state.active_tab_ref().unwrap().doc.is_dirty());
    rt.key(KeyEvent {
        key: Key::Command('b'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.frame(1. / 60.);
    assert!(rect(&rt, "left-rail").is_some());
    assert!(rt.state.overlay_open);
}

#[test]
fn rewind_dialog_targets_the_preceding_user_turn_and_escape_closes_it() {
    let mut s = state();
    s.snapshot.connected = true;
    s.apply_loaded_session_json(
        r#"{
        "session_id":"s",
        "turn_checkpoints":[{"message_index":0,"pre_edit_snapshot_id":"first"}],
        "messages":[{"role":"user","content":[{"type":"text","text":"修改标题"}]},
                    {"role":"assistant","content":[{"type":"text","text":"已修改"}]}]
    }"#,
    );
    let mut rt = runtime(s, 1280.);
    click(&mut rt, "msg-rewind-1");
    assert!(
        matches!(&rt.state.dialog,Some(conversation::Dialog::Rewind{index:0,snapshot:Some(id)}) if id=="first")
    );
    assert!(rect(&rt, "rewind-rewind_both").is_some());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(1. / 60.);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.agent_timeline.len(), 2);
}

mod daily;

#[test]
fn startup_probe_only_runs_when_requested_and_keeps_initial_sync() {
    let mut s = state();
    s.snapshot.connected = true;
    s.snapshot.connecting = false;
    let mut rt = runtime(s, 1280.);
    rt.update(|s, tx| {
        poll_desktop(s, 0., tx);
    });
    assert!(rt.state.initial_sync_sent);
    assert!(!rt.state.startup_armed);
    rt.state.measure_startup = true;
    rt.update(|s, tx| {
        poll_desktop(s, 0., tx);
    });
    assert!(rt.state.startup_armed);
    let phases = startup_phases(
        rt.state.proc_start,
        rt.state.proc_start + Duration::from_millis(35),
    );
    assert_eq!(phases["ready_ms"], 35.);
    assert!(phases["harnix.first_poll"].is_number());
}

#[test]
fn terminal_preserves_fragmented_unicode_and_applies_cursor_motion() {
    let mut s = state();
    s.handle_client_event(ClientEvent::PtyOpened(PtyOpenResp {
        session_id: 8,
        accepted: true,
        scrollback: b"\x1b[31mold".to_vec(),
        ..Default::default()
    }));
    for byte in "\r\x1b[2K好🙂\x1b[0mxx\x1b[1D!".as_bytes() {
        s.handle_client_event(ClientEvent::PtyOutput {
            session_id: 8,
            bytes: vec![*byte],
        });
    }
    let grid = &mut s.terminal.grids[0];
    let screen = grid.screen().unwrap();
    assert_eq!(screen.contents(), "好🙂x!");
    assert_eq!(screen.cursor_position(), (0, 6));
    assert_eq!(screen.cell(0, 0).unwrap().fgcolor(), vt100::Color::Idx(1));
    assert!(screen.cell(0, 1).unwrap().is_wide_continuation());
    assert_eq!(screen.cell(0, 4).unwrap().fgcolor(), vt100::Color::Default);
    grid.process(b"\x1b[?1049h\x1b[2J\x1b[H\x1b[38;2;12;34;56mVim");
    assert!(grid.screen().unwrap().alternate_screen());
    assert_eq!(
        grid.screen().unwrap().cell(0, 0).unwrap().fgcolor(),
        vt100::Color::Rgb(12, 34, 56)
    );
    grid.process(b"\x1b[?1049l");
    assert_eq!(grid.screen().unwrap().contents(), "好🙂x!");
}

#[cfg(unix)]
mod terminal_live;

#[test]
fn agent_turn_is_not_ended_by_an_unrelated_error() {
    let mut s = state();
    s.agent_running = true;
    s.agent_active_task_id = "active".into();
    s.handle_client_event(ClientEvent::BackendError("Git 状态读取失败".into()));
    assert!(s.agent_running);
}

#[test]
fn early_agent_events_are_matched_to_the_confirmed_task() {
    let mut s = state();
    s.agent_running = true;
    for (task_id, kind, delta) in [
        ("other", "text_delta", "wrong"),
        ("active", "text_delta", "right"),
        ("active", "task_completed", "done"),
    ] {
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: task_id.into(),
                kind: kind.into(),
                delta: delta.into(),
                ..Default::default()
            },
        ));
    }
    assert!(s.agent_streaming_text.is_empty());
    s.handle_client_event(ClientEvent::AgentSessionTurnStarted(
        0,
        harnix_protocol::AgentSessionTurnResp {
            ok: true,
            task_id: "active".into(),
            session_id: "current".into(),
            ..Default::default()
        },
    ));
    assert!(!s.agent_running);
    assert_eq!(s.agent_timeline.len(), 1);
    assert_eq!(s.agent_timeline[0].body, "right");
}

#[test]
fn editing_a_failed_agent_message_never_submits_or_discards_a_draft() {
    let failed = |performed_tool: bool| {
        let mut s = state();
        s.snapshot.connected = true;
        s.agent_running = true;
        s.agent_active_task_id = "current".into();
        s.turn = turn::Turn::submitted("请改正测试");
        let event = |kind: &str| {
            ClientEvent::AgentStream(harnix_protocol::AgentStreamEvent {
                task_id: "current".into(),
                kind: kind.into(),
                delta: "HTTP 401".into(),
                ..Default::default()
            })
        };
        if performed_tool {
            s.handle_client_event(event("file_edited"));
        }
        s.handle_client_event(event("task_failed"));
        runtime(s, 1280.)
    };
    let mut rt = failed(false);
    rt.update(|s, _| s.agent_prompt_input = TextEdit::new("已有草稿"));
    rt.frame(0.);
    click(&mut rt, "turn-edit-retry");
    assert_eq!(rt.state.agent_prompt_input.text, "已有草稿");
    rt.update(|s, _| s.agent_prompt_input = TextEdit::new(""));
    rt.frame(0.);
    click(&mut rt, "turn-edit-retry");
    assert_eq!(rt.state.agent_prompt_input.text, "请改正测试");
    assert!(!rt.state.agent_running);
    assert!(rect(&rt, "turn-edit-retry").is_none());

    let mut after_edit = failed(true);
    assert!(rect(&after_edit, "turn-interrupted").is_some());
    assert!(rect(&after_edit, "turn-edit-retry").is_none());
    after_edit.state.start_new_session();
    assert!(after_edit.state.agent_prompt_input.text.is_empty());
}

#[test]
fn provider_check_button_is_available_on_both_settings_pages() {
    for section in [SettingsSection::Providers, SettingsSection::Models] {
        let mut s = state();
        s.snapshot.connected = true;
        s.open_settings(section);
        let rt = runtime(s, 1280.);
        assert!(rect(&rt, "provider-check-btn").is_some(), "{section:?}");
        assert!(rt.state.agent_api_key_input.is_secure());
    }
}

#[test]
fn stop_before_ack_and_old_cancel_response_are_scoped_to_their_task() {
    let mut s = state();
    s.agent_running = true;
    s.trigger_agent_cancel();
    assert!(s.turn.stop_requested);
    s.agent_active_task_id = "current".into();
    let cancelled = harnix_protocol::AgentCancelResp {
        ok: true,
        message: "已取消".into(),
    };
    s.handle_client_event(ClientEvent::AgentCancelled("old".into(), cancelled.clone()));
    assert!(s.agent_running);
    s.handle_client_event(ClientEvent::AgentCancelled("current".into(), cancelled));
    assert!(s.agent_running, "收到停止回执时，命令仍有可能在运行");
    s.handle_client_event(ClientEvent::AgentStream(
        harnix_protocol::AgentStreamEvent {
            task_id: "current".into(),
            kind: "task_cancelled".into(),
            ..Default::default()
        },
    ));
    assert!(!s.agent_running);
    assert!(!s.turn.stop_requested);
}

#[test]
fn restoring_a_session_never_sends_the_last_providers_credentials_to_another_model() {
    let mut s = state();
    s.agent_provider = "deepseek".into();
    s.agent_base_url_input = TextEdit::new("https://private.invalid");
    s.agent_api_key_input = TextEdit::new("private-key").secure();
    s.agent_egress_mode = "local_only".into();
    s.apply_loaded_session_json(
        r#"{"session_id":"other","provider":"anthropic","model":"claude"}"#,
    );
    assert_eq!(s.agent_provider, "anthropic");
    assert_eq!(s.agent_model_input.text, "claude");
    assert_eq!(s.agent_egress_mode, "local_only");
    assert!(s.agent_api_key_input.text.is_empty());
    assert!(!s.agent_base_url_input.text.contains("private.invalid"));
}
mod hosts;
mod navigation;
#[cfg(unix)]
mod release;
mod workspace;

#[test]
fn git_diff_lines_have_unique_keys_across_files_and_hunks() {
    use harnix_protocol::{GitDiffHunk, GitDiffLine, GitFileDiff};
    let mut s = state();
    s.show_tab(DrawerTab::Git);
    s.git_diff = Some(GitDiffResp {
        files: ["measure.py", "test_measure.py"]
            .into_iter()
            .map(|path| GitFileDiff {
                path: path.into(),
                hunks: [1, 20]
                    .into_iter()
                    .map(|line| GitDiffHunk {
                        header: format!("@@ -{line} +{line} @@"),
                        lines: vec![GitDiffLine {
                            kind: "add".into(),
                            text: "added".into(),
                            new_line: line,
                            ..Default::default()
                        }],
                    })
                    .collect(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    });
    let rt = runtime(s, 1280.);
    for path in ["measure.py", "test_measure.py"] {
        for hunk in 0..2 {
            bounds(&rt, &format!("diff-l-{path}-{hunk}-0"));
        }
    }
}

#[test]
fn agent_command_card_keeps_command_exit_and_output_on_reload() {
    use serde_json::json;
    let record = json!({"call_id":"t","tool_name":"proc_exec","arguments":{"program":"cargo","args":["test","--offline","-p","harnix-core"]},"exit_code":101,"sandbox_backend":"macos-seatbelt","output":"error[E0308]: mismatched types","is_error":true});
    let mut s = state();
    s.handle_client_event(ClientEvent::AgentStream(
        harnix_protocol::AgentStreamEvent {
            kind: "tool_result".into(),
            delta: "proc_exec -> 失败".into(),
            detail_json: json!({"record":record}).to_string(),
            ..Default::default()
        },
    ));
    let check = |card: &AgentToolCard| {
        assert!(
            card.title.contains("cargo test") && card.title.contains("101"),
            "{}",
            card.title
        );
        assert!(
            card.detail.contains("cargo test --offline -p harnix-core")
                && card.detail.contains("E0308")
        );
        assert!(!card.detail.contains("call_id"));
    };
    check(&s.agent_pending_tool_cards[0]);
    s.apply_loaded_session_json(&json!({"messages":[
        {"role":"user","content":[{"type":"text","text":"运行测试"}]},
        {"role":"assistant","content":[{"type":"tool_call","name":"proc_exec","id":"t","arguments":record["arguments"]}]},
        {"role":"tool","content":[{"type":"tool_result","tool_call_id":"t","is_error":true,"content":record["output"]}]},
        {"role":"assistant","content":[{"type":"text","text":"编译失败"}]}
    ],"tool_records":[record]}).to_string());
    check(&s.agent_timeline.last().unwrap().tool_cards[0]);
}

#[test]
fn cancelled_tool_results_stay_with_their_turn_without_a_final_reply() {
    use serde_json::json;
    let record = json!({"tool_name":"fs_edit","call_id":"edit","arguments":{"path":"a.rs","new_text":"PRIVATE_CODE"},"is_error":true,"output":"用户已取消，未执行此工具。"});
    let mut s = state();
    s.apply_loaded_session_json(&json!({"status":"cancelled","messages":[
        {"role":"user","content":[{"type":"text","text":"修复"}]},
        {"role":"assistant","content":[{"type":"tool_call","name":"fs_edit","id":"edit","arguments":record["arguments"]}]},
        {"role":"tool","content":[{"type":"tool_result","tool_call_id":"edit","is_error":true,"content":record["output"]}]}
    ],"tool_records":[record]}).to_string());
    let card = &s.agent_timeline.last().unwrap().tool_cards[0];
    assert!(card.title.contains("未执行") && card.detail.contains("a.rs"));
    assert!(!card.detail.contains("PRIVATE_CODE"));
}

#[test]
fn live_plan_output_usage_fallback_and_interrupted_notice_render() {
    use serde_json::json;
    for width in [390., 1280.] {
        let mut s = state();
        s.agent_running = true;
        s.agent_active_task_id = "task-live".into();
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-live".into(),
                kind: "task_started".into(),
                detail_json: json!({
                    "binding": {
                        "provider": "deepseek",
                        "model": "deepseek-chat",
                        "source_layer": "global"
                    }
                })
                .to_string(),
                ..Default::default()
            },
        ));
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-live".into(),
                kind: "model_fallback".into(),
                delta: "回退".into(),
                detail_json: json!({ "to": "anthropic/claude-sonnet-4" }).to_string(),
                ..Default::default()
            },
        ));
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-live".into(),
                kind: "usage".into(),
                detail_json: json!({ "input_tokens": 1200, "output_tokens": 300 }).to_string(),
                ..Default::default()
            },
        ));
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-live".into(),
                kind: "plan_updated".into(),
                delta: "已更新".into(),
                detail_json: json!({
                    "steps": [
                        { "id": "s1", "title": "定位报错", "status": "completed", "note": "" },
                        { "id": "s2", "title": "运行测试", "status": "in_progress", "note": "cargo test" }
                    ]
                })
                .to_string(),
                ..Default::default()
            },
        ));
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-live".into(),
                kind: "tool_call".into(),
                delta: "调用工具 proc_exec".into(),
                ..Default::default()
            },
        ));
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-live".into(),
                kind: "tool_output_delta".into(),
                delta: "running 6 tests\n".into(),
                ..Default::default()
            },
        ));
        assert_eq!(s.active_role_display_model(), "anthropic/claude-sonnet-4");
        assert_eq!(s.context_tokens, 1500);
        let rt = runtime(s, width);
        assert!(rect(&rt, "agent-plan-card").is_some(), "width={width}");
        assert!(rect(&rt, "agent-plan-step-0").is_some(), "width={width}");
        assert!(
            rect(&rt, "agent-live-tool-output").is_some(),
            "width={width}"
        );
    }

    let mut restored = state();
    restored.apply_loaded_session_json(
        &json!({
            "session_id": "sess-int",
            "status": "interrupted",
            "error": "上次任务未正常结束，请核对文件。",
            "messages": [{"role":"user","content":[{"type":"text","text":"修复"}]}],
            "task_plan": [{"id":"p1","title":"排查","status":"completed","note":""}]
        })
        .to_string(),
    );
    let rt = runtime(restored, 1280.);
    assert!(rect(&rt, "turn-interrupted").is_some());
    assert!(rect(&rt, "agent-plan-card").is_some());
    assert!(!rt.state.agent_running);
}

#[test]
fn review_panel_supports_per_hunk_toggle_and_undo_last_change() {
    use harnix_protocol::{AgentPendingPatch, AgentShadowSnapshot, AgentStatusResp};
    let mut s = state();
    s.show_tab(DrawerTab::Review);
    s.agent_active_task_id = "t-hunk".into();
    s.agent_status = Some(AgentStatusResp {
        pending_patches: vec![AgentPendingPatch {
            patch_id: "p-multi".into(),
            task_id: "t-hunk".into(),
            rel_path: "src/lib.rs".into(),
            summary: "two hunks".into(),
            unified_diff: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,3 +2,3 @@\n a\n-old1\n+new1\n@@ -40,3 +40,3 @@\n z\n-old2\n+new2\n".into(),
            approval_token: "1:tok".into(),
            status: "pending".into(),
            ..Default::default()
        }],
        snapshots: vec![AgentShadowSnapshot {
            id: "snap-0007".into(),
            label: "auto-exec".into(),
            created_ms: 123,
            git_commit: "abc123".into(),
        }],
        ..Default::default()
    });

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "hunk-p-multi-0").is_some());
    assert!(rect(&rt, "hunk-p-multi-1").is_some());
    assert!(rect(&rt, "review-undo-last-btn").is_some());

    // 取消勾选第一个 hunk，仅保留 hunk 1
    click(&mut rt, "hunk-p-multi-0");
    assert!(
        rt.state
            .unchecked_hunks
            .get("p-multi")
            .is_some_and(|set| set.contains(&0))
    );
    let patch = &rt.state.agent_status.as_ref().unwrap().pending_patches[0];
    assert_eq!(
        review::selected_hunk_indices_for_test(&rt.state, patch),
        vec![1]
    );

    // 点击“撤销最近改动”应弹出 Rollback 确认框
    click(&mut rt, "review-undo-last-btn");
    assert!(rect(&rt, "restore-snapshot").is_some());
}

#[test]
fn review_panel_batch_conflict_banner_and_rebase_action() {
    use harnix_protocol::{AgentPendingPatch, AgentStatusResp};
    for width in [390., 1280.] {
        let mut s = state();
        s.snapshot.connected = true;
        s.show_tab(DrawerTab::Review);
        s.agent_active_task_id = "t-batch".into();
        s.agent_status = Some(AgentStatusResp {
            pending_patches: vec![
                AgentPendingPatch {
                    patch_id: "p1".into(),
                    task_id: "t-batch".into(),
                    rel_path: "src/a.rs".into(),
                    summary: "a".into(),
                    unified_diff: "@@ -1 +1 @@\n-old\n+new\n".into(),
                    approval_token: "1:a".into(),
                    status: "pending".into(),
                    disk_conflicted: true,
                    conflict_reason: "磁盘已变化".into(),
                    ..Default::default()
                },
                AgentPendingPatch {
                    patch_id: "p2".into(),
                    task_id: "t-batch".into(),
                    rel_path: "src/b.rs".into(),
                    summary: "b".into(),
                    unified_diff: "@@ -1 +1 @@\n-x\n+y\n".into(),
                    approval_token: "1:b".into(),
                    status: "pending".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let mut rt = runtime(s, width);
        assert!(rect(&rt, "review-conflict-banner").is_some());
        assert!(rect(&rt, "review-rebase-p1").is_some());
        assert!(rect(&rt, "review-rebase-p2").is_none());
        assert!(rect(&rt, "review-select-all-btn").is_some());
        assert!(rect(&rt, "review-collapse-all-btn").is_some());

        click(&mut rt, "review-select-all-btn");
        assert_eq!(rt.state.unchecked_patches.len(), 2);
        click(&mut rt, "review-select-all-btn");
        assert!(rt.state.unchecked_patches.is_empty());

        click(&mut rt, "review-collapse-all-btn");
        assert_eq!(rt.state.collapsed_patches.len(), 2);
        click(&mut rt, "review-collapse-all-btn");
        assert!(rt.state.collapsed_patches.is_empty());
    }
}

#[test]
fn quick_fix_menu_applies_edits_with_single_undo_and_rejects_unopened_file() {
    use harnix_protocol::{LspCodeAction, LspQueryResp, LspTextEdit};
    let mut s = state();
    s.snapshot.connected = true;
    s.tabs.push(TabDoc::from_loaded(
        PathBuf::from("/work/main.rs"),
        EditorDocument::from_text("fn main() {\n    let unused = 1;\n}\n"),
    ));
    s.active_tab = s.tabs.len() - 1;
    s.move_to_location(TextPosition::new(1, 9), None);
    s.show_tab(DrawerTab::Files);
    let mut rt = runtime(s, 1280.);
    let path_str = rt
        .state
        .active_tab_ref()
        .unwrap()
        .path
        .to_string_lossy()
        .into_owned();
    let resp = LspQueryResp {
        code_actions: vec![
            LspCodeAction {
                title: "Prefix with _".into(),
                kind: "quickfix".into(),
                is_preferred: true,
                edits: vec![LspTextEdit {
                    file_path: path_str,
                    start_line: 1,
                    start_col_utf16: 8,
                    end_line: 1,
                    end_col_utf16: 14,
                    new_text: "_unused".into(),
                }],
            },
            LspCodeAction {
                title: "Cross file fix".into(),
                kind: "quickfix".into(),
                is_preferred: false,
                edits: vec![LspTextEdit {
                    file_path: "/work/other.rs".into(),
                    start_line: 0,
                    start_col_utf16: 0,
                    end_line: 0,
                    end_col_utf16: 1,
                    new_text: "x".into(),
                }],
            },
        ],
        ..Default::default()
    };
    rt.update(|s, _| {
        s.start_assist("code_action", false);
        let t_cur = s.assist.current_ticket_for_test();
        s.receive_assist(t_cur, Ok(Box::new(resp.clone())));
    });
    rt.frame(0.016);
    assert_eq!(
        rt.state.assist.actions.len(),
        2,
        "notice={}",
        rt.state.status_notice
    );
    assert!(rect(&rt, "quickfix-menu").is_some());
    assert!(rect(&rt, "quickfix-0").is_some());
    click(&mut rt, "quickfix-0");
    assert!(
        rt.state
            .active_tab_ref()
            .unwrap()
            .doc
            .export_string()
            .contains("_unused")
    );
    rt.state.execute_command("editor.undo", None);
    assert!(
        rt.state
            .active_tab_ref()
            .unwrap()
            .doc
            .export_string()
            .contains("let unused = 1;")
    );

    // 跨文件工作区外目标应被拒绝并保留原文
    rt.update(|s, _| {
        s.start_assist("code_action", false);
        let t_cur2 = s.assist.current_ticket_for_test();
        s.receive_assist(t_cur2, Ok(Box::new(resp)));
    });
    rt.frame(0.016);
    click(&mut rt, "quickfix-1");
    assert!(
        rt.state.status_notice.contains("工作区"),
        "notice={}",
        rt.state.status_notice
    );
    assert!(
        rt.state
            .active_tab_ref()
            .unwrap()
            .doc
            .export_string()
            .contains("let unused = 1;")
    );
}

#[test]
fn quick_fix_applies_cross_file_unopened_workspace_file_with_single_undo_and_rejects_unsafe_targets()
 {
    use harnix_protocol::{LspCodeAction, LspQueryResp, LspTextEdit};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("harnix-qf-cross-{nanos}"));
    let ws = base.join("ws");
    let outside = base.join("outside.rs");
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    let main_path = ws.join("main.rs");
    let helper_path = ws.join("helper.rs");
    let git_cfg = ws.join(".git").join("config");
    let main_src = "fn main() {\n    let unused = 1;\n}\n";
    let helper_src = "pub fn add(a: i32) -> i32 { a }\n";
    std::fs::write(&main_path, main_src).unwrap();
    std::fs::write(&helper_path, helper_src).unwrap();
    std::fs::write(&outside, "pub fn secret() {}\n").unwrap();
    std::fs::write(&git_cfg, "[core]\n").unwrap();
    #[cfg(unix)]
    let link_path = {
        let p = ws.join("link.rs");
        std::os::unix::fs::symlink(&outside, &p).unwrap();
        p
    };

    let mut s = state();
    s.workspace_root = ws.clone();
    s.snapshot.connected = true;
    s.tabs.push(TabDoc::from_loaded(
        main_path.clone(),
        EditorDocument::from_text(main_src),
    ));
    s.active_tab = s.tabs.len() - 1;
    let main_tab_idx = s.active_tab;
    s.move_to_location(TextPosition::new(1, 9), None);
    s.show_tab(DrawerTab::Files);
    let mut rt = runtime(s, 1280.);

    let cross_ok = LspCodeAction {
        title: "Cross-file local fix".into(),
        kind: "quickfix".into(),
        is_preferred: true,
        edits: vec![
            LspTextEdit {
                file_path: main_path.to_string_lossy().into_owned(),
                start_line: 1,
                start_col_utf16: 8,
                end_line: 1,
                end_col_utf16: 14,
                new_text: "_unused".into(),
            },
            LspTextEdit {
                file_path: helper_path.to_string_lossy().into_owned(),
                start_line: 0,
                start_col_utf16: 7,
                end_line: 0,
                end_col_utf16: 10,
                new_text: "sum".into(),
            },
        ],
    };
    let bad_outside = LspCodeAction {
        title: "Bad outside".into(),
        kind: "quickfix".into(),
        is_preferred: false,
        edits: vec![
            LspTextEdit {
                file_path: main_path.to_string_lossy().into_owned(),
                start_line: 1,
                start_col_utf16: 8,
                end_line: 1,
                end_col_utf16: 14,
                new_text: "_never".into(),
            },
            LspTextEdit {
                file_path: outside.to_string_lossy().into_owned(),
                start_line: 0,
                start_col_utf16: 0,
                end_line: 0,
                end_col_utf16: 3,
                new_text: "bad".into(),
            },
        ],
    };
    let bad_git = LspCodeAction {
        title: "Bad git".into(),
        kind: "quickfix".into(),
        is_preferred: false,
        edits: vec![LspTextEdit {
            file_path: git_cfg.to_string_lossy().into_owned(),
            start_line: 0,
            start_col_utf16: 0,
            end_line: 0,
            end_col_utf16: 1,
            new_text: "x".into(),
        }],
    };
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut actions = vec![cross_ok, bad_outside, bad_git];
    #[cfg(unix)]
    actions.push(LspCodeAction {
        title: "Bad symlink".into(),
        kind: "quickfix".into(),
        is_preferred: false,
        edits: vec![LspTextEdit {
            file_path: link_path.to_string_lossy().into_owned(),
            start_line: 0,
            start_col_utf16: 0,
            end_line: 0,
            end_col_utf16: 3,
            new_text: "bad".into(),
        }],
    });
    let resp = LspQueryResp {
        code_actions: actions,
        ..Default::default()
    };

    // 1. 拒绝工作区外、.git 与符号链接目标，不改变 main.rs 与标签数量
    let initial_tabs = rt.state.tabs.len();
    for bad_idx in 1..resp.code_actions.len() {
        rt.update(|s, _| {
            s.start_assist("code_action", false);
            let t_cur = s.assist.current_ticket_for_test();
            s.receive_assist(t_cur, Ok(Box::new(resp.clone())));
        });
        rt.frame(0.016);
        click(&mut rt, &format!("quickfix-{bad_idx}"));
        assert_eq!(rt.state.tabs.len(), initial_tabs, "bad_idx={bad_idx}");
        assert!(
            rt.state.tabs[main_tab_idx]
                .doc
                .export_string()
                .contains("let unused = 1;"),
            "bad_idx={bad_idx}"
        );
        assert!(
            rt.state.status_notice.contains("工作区")
                || rt.state.status_notice.contains("路径无效"),
            "notice={}",
            rt.state.status_notice
        );
    }

    // 2. 应用跨文件快速修复到已打开的 main.rs + 未打开的 helper.rs，不自动写盘且焦点不变
    rt.update(|s, _| {
        s.start_assist("code_action", false);
        let t_cur = s.assist.current_ticket_for_test();
        s.receive_assist(t_cur, Ok(Box::new(resp.clone())));
    });
    rt.frame(0.016);
    click(&mut rt, "quickfix-0");
    assert_eq!(rt.state.active_tab, main_tab_idx);
    assert_eq!(rt.state.tabs.len(), initial_tabs + 1);
    assert!(
        rt.state.status_notice.contains("2 个文件"),
        "notice={}",
        rt.state.status_notice
    );
    assert!(
        rt.state.tabs[main_tab_idx]
            .doc
            .export_string()
            .contains("_unused")
    );
    let helper_idx = initial_tabs;
    assert!(rt.state.tabs[helper_idx].doc.is_dirty());
    assert!(
        rt.state.tabs[helper_idx]
            .doc
            .export_string()
            .contains("pub fn sum(")
    );
    assert_eq!(
        std::fs::read_to_string(&helper_path).unwrap(),
        helper_src,
        "跨文件快速修复不应自动写盘"
    );

    // 两个文件各自支持单步撤销
    rt.update(|s, _| {
        s.execute_command("editor.undo", None);
        s.active_tab = helper_idx;
        s.execute_command("editor.undo", None);
        s.active_tab = main_tab_idx;
    });
    assert!(
        rt.state.tabs[main_tab_idx]
            .doc
            .export_string()
            .contains("let unused = 1;")
    );
    assert_eq!(rt.state.tabs[helper_idx].doc.export_string(), helper_src);

    // 3. 远端模式下拒绝修改未打开文件
    let remote = crate::remote::RemoteTarget {
        host: "dev-box".into(),
        remote_workspace: "/srv/app".into(),
        ..Default::default()
    };
    rt.update(|s, _| {
        s.remote = Some(remote.clone());
        s.tabs[main_tab_idx].remote_origin = Some(remote.clone());
        s.tabs.truncate(initial_tabs);
        s.active_tab = main_tab_idx;
        s.start_assist("code_action", false);
        let t_cur = s.assist.current_ticket_for_test();
        s.receive_assist(t_cur, Ok(Box::new(resp)));
    });
    rt.frame(0.016);
    click(&mut rt, "quickfix-0");
    assert!(
        rt.state.status_notice.contains("未打开"),
        "notice={}",
        rt.state.status_notice
    );
    assert!(
        rt.state.tabs[main_tab_idx]
            .doc
            .export_string()
            .contains("let unused = 1;")
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn go_diagnostic_drafts_agent_prompt_and_respects_unsaved_edits() {
    use harnix_protocol::LspDiagnostic;
    let mut s = state();
    s.snapshot.connected = true;
    s.show_tab(DrawerTab::Lsp);
    let ws_root = s.workspace_root.clone();
    let go_path = ws_root.join("main.go");
    s.tabs.push(TabDoc::from_loaded(
        go_path.clone(),
        EditorDocument::from_text("package main\n\nfunc main() {\n\tx := 1\n}\n"),
    ));
    s.active_tab = s.tabs.len() - 1;
    s.lsp_diagnostics = vec![LspDiagnostic {
        file_path: go_path.to_string_lossy().into_owned(),
        severity: "error".into(),
        line: 3,
        col_utf16: 1,
        message: "declared and not used: x".into(),
        source: "compiler".into(),
        ..Default::default()
    }];
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "diag-quickfix-0").is_some());
    click(&mut rt, "diag-agent-0");
    assert!(rt.state.agent_prompt_input.text.contains("main.go:4:2"));
    assert!(
        rt.state
            .agent_prompt_input
            .text
            .contains("declared and not used: x")
    );

    // 未保存改动时应拦截再次加入草稿
    let prev = rt.state.agent_prompt_input.text.clone();
    let idx = rt.state.active_tab;
    let tab = &mut rt.state.tabs[idx];
    tab.doc.insert_at_cursors(&mut tab.cursors, "// dirty\n");
    rt.state.show_tab(DrawerTab::Lsp);
    rt.frame(0.016);
    click(&mut rt, "diag-agent-0");
    assert_eq!(rt.state.agent_prompt_input.text, prev);
    assert!(rt.state.status_notice.contains("保存"));
}

#[test]
fn paused_turn_offers_resume_draft_and_renders_verification_summary() {
    use harnix_protocol::AgentStreamEvent;
    for width in [390., 1280.] {
        let mut s = state();
        s.snapshot.connected = true;
        s.agent_running = true;
        s.agent_active_task_id = "t-pause".into();
        s.agent_plan = vec![
            AgentPlanStep {
                id: "1".into(),
                title: "定位缺陷".into(),
                status: "completed".into(),
                note: String::new(),
            },
            AgentPlanStep {
                id: "2".into(),
                title: "运行 cargo test".into(),
                status: "pending".into(),
                note: String::new(),
            },
        ];
        let mut rt = runtime(s, width);
        assert!(rect(&rt, "agent-pause-btn").is_some());

        // 模拟收到 task_paused 事件
        rt.update(|s, _| {
            s.handle_client_event(ClientEvent::AgentStream(AgentStreamEvent {
                task_id: "t-pause".into(),
                kind: "task_paused".into(),
                delta: "已暂停".into(),
                detail_json: r#"{"modified_files":["src/lib.rs"],"verification_status":"unverified"}"#.into(),
                timestamp_ms: 1,
            }));
        });
        rt.frame(0.016);
        assert!(!rt.state.agent_running);
        assert!(rect(&rt, "turn-resume-btn").is_some());
        assert!(rect(&rt, "turn-verify-summary-0").is_some());

        // 点击继续仅写入草稿，绝不自动发送
        click(&mut rt, "turn-resume-btn");
        assert!(!rt.state.agent_running);
        assert!(rt.state.agent_prompt_input.text.contains("运行 cargo test"));
        assert!(!rt.state.agent_prompt_input.text.contains("定位缺陷"));

        // 模拟验证通过的 task_completed 摘要
        rt.update(|s, _| {
            s.agent_running = true;
            s.agent_active_task_id = "t-ok".into();
            s.handle_client_event(ClientEvent::AgentStream(AgentStreamEvent {
                task_id: "t-ok".into(),
                kind: "task_completed".into(),
                delta: "all good".into(),
                detail_json: r#"{"modified_files":["src/lib.rs"],"verification_status":"verified","last_verification_command":"cargo test --offline"}"#.into(),
                timestamp_ms: 2,
            }));
        });
        rt.frame(0.016);
        assert!(rect(&rt, "turn-verify-summary-1").is_some());
        assert!(rect(&rt, "turn-file-1-0").is_some());
    }
}

#[test]
fn clean_open_tabs_reload_from_disk_while_dirty_tabs_stay_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let clean_path = root.join("clean.rs");
    let dirty_path = root.join("dirty.rs");
    std::fs::write(&clean_path, "let v = 1;\n").unwrap();
    std::fs::write(&dirty_path, "let d = 1;\n").unwrap();

    let mut s = state();
    s.workspace_root = root;
    s.open_file(&clean_path);
    s.open_file(&dirty_path);
    s.active_tab = 1;
    let tab = &mut s.tabs[1];
    tab.doc.insert_at_cursors(&mut tab.cursors, "// unsaved\n");
    assert!(s.tabs[1].doc.is_dirty());

    std::fs::write(&clean_path, "let v = 2;\n").unwrap();
    std::fs::write(&dirty_path, "let d = 999;\n").unwrap();

    s.reload_clean_open_tabs();
    assert_eq!(s.active_tab, 1);
    assert_eq!(s.tabs[0].doc.export_string(), "let v = 2;\n");
    assert!(!s.tabs[0].doc.is_dirty());
    assert!(s.tabs[1].doc.is_dirty());
    assert!(s.tabs[1].doc.export_string().contains("// unsaved"));
}

#[test]
fn step_progress_and_context_window_pill_render_and_compact() {
    use harnix_protocol::AgentStreamEvent;
    let mut s = state();
    s.agent_running = true;
    s.agent_active_task_id = "t-step".into();
    s.agent_active_session_id = "s-step".into();
    let mut rt = runtime(s, 1280.);
    rt.update(|s, _| {
        s.handle_client_event(ClientEvent::AgentStream(AgentStreamEvent {
            task_id: "t-step".into(),
            kind: "step_progress".into(),
            delta: "步骤 2".into(),
            detail_json:
                r#"{"step":2,"active_context_tokens":72000,"context_window_tokens":100000}"#.into(),
            timestamp_ms: 1,
        }));
    });
    rt.frame(0.016);
    assert_eq!(rt.state.agent_current_step, 2);
    assert_eq!(rt.state.agent_active_context_tokens, 72000);
    assert_eq!(rt.state.agent_context_window_tokens, 100000);
    assert!(rect(&rt, "ctx-window-pill").is_some());
    let rendered: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(
        rendered.iter().any(|t| t.contains("步骤 2")),
        "运行状态应显示步骤 2：{rendered:?}"
    );
    assert!(
        !rendered
            .iter()
            .any(|t| t.contains("步骤 2/") || t.contains("/24")),
        "运行状态不应显示 /总数：{rendered:?}"
    );

    // 运行中点击仅提示等待，不误发压缩请求
    click(&mut rt, "ctx-window-pill");
    assert!(rt.state.status_notice.contains("运行中"));

    // 结束后点击提示/触发压缩（无 client 时验证状态切换），context_compacted 重置占用
    rt.update(|s, _| {
        s.handle_client_event(ClientEvent::AgentStream(AgentStreamEvent {
            task_id: "t-step".into(),
            kind: "context_compacted".into(),
            delta: "已压缩".into(),
            detail_json: r#"{"summary":"ok"}"#.into(),
            timestamp_ms: 2,
        }));
        s.handle_client_event(ClientEvent::AgentStream(AgentStreamEvent {
            task_id: "t-step".into(),
            kind: "task_completed".into(),
            delta: "done".into(),
            detail_json: r#"{}"#.into(),
            timestamp_ms: 3,
        }));
    });
    rt.frame(0.016);
    assert_eq!(rt.state.agent_current_step, 0);
    assert_eq!(rt.state.agent_active_context_tokens, 0);
}

#[test]
fn settings_require_verification_toggle_updates_state() {
    let mut s = state();
    s.open_settings(SettingsSection::Models);
    let mut rt = Runtime::new(s, view_desktop, (1280., 1600.), Env::new(true, 1.));
    rt.on_key = Some(on_key);
    rt.frame(0.);
    let r = rect(&rt, "settings-require-verification-toggle").expect("toggle visible");
    assert!(!rt.state.agent_require_verification_before_finish);
    click(&mut rt, "settings-require-verification-toggle");
    assert!(
        rt.state.agent_require_verification_before_finish,
        "rect before/after={r:?} / {:?}",
        rect(&rt, "settings-require-verification-toggle")
    );
}

#[test]
fn settings_modal_clips_its_contents_to_all_four_corners() {
    for width in [390., 1280.] {
        let mut s = state();
        s.open_settings(SettingsSection::Appearance);
        let rt = runtime(s, width);
        let [x, y, w, h] = bounds(&rt, "settings-modal");
        // 内层要沿着 1 像素边框裁切，否则标题栏和侧栏的底色会盖住圆角。
        let inner = [x + 1., y + 1., x + w - 1., y + h - 1.];
        assert!(
            rt.instances().iter().any(|item| {
                item.clip == inner && rune::render::unpack_clip_radii(item.fade[3]) == [11.; 4]
            }),
            "窗口宽度 {width} 时设置弹窗缺少圆角裁切"
        );
    }
}

#[test]
fn settings_opens_as_independent_modal_without_creating_drawer_tab() {
    let mut s = state();
    s.show_tab(DrawerTab::Files);
    let mut rt = runtime(s, 1280.);

    // 从左下角按钮打开设置：弹窗出现，右侧抽屉保留在 Files 且不新增 Settings 标签
    click(&mut rt, "rail-settings");
    assert!(rt.state.settings_open);
    assert!(rect(&rt, "settings-modal").is_some());
    assert!(rect(&rt, "settings-modal-header").is_some());
    assert!(rect(&rt, "settings-close-btn").is_some());
    assert!(rect(&rt, "settings-page-root").is_some());
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    assert!(!rt.state.drawer_tabs.contains(&DrawerTab::Settings));
    assert!(rect(&rt, "drawer-tab-Settings").is_none());

    // Esc 关闭弹窗，背后抽屉仍在 Files
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.settings_open);
    assert!(rect(&rt, "settings-modal").is_none());
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    assert!(rt.state.drawer_open);

    // 点击关闭按钮同样关闭独立弹窗
    rt.update(|s, _| s.open_settings(SettingsSection::Providers));
    rt.frame(0.016);
    assert!(rect(&rt, "settings-modal").is_some());
    click(&mut rt, "settings-close-btn");
    assert!(!rt.state.settings_open);
    assert!(rect(&rt, "settings-modal").is_none());

    // 390px 窄屏也能正常渲染弹窗
    let mut narrow = state();
    narrow.open_settings(SettingsSection::Appearance);
    let rt_narrow = runtime(narrow, 390.);
    assert!(rect(&rt_narrow, "settings-modal").is_some());
    assert!(rect(&rt_narrow, "settings-page-root").is_some());
}

#[test]
fn settings_copy_contains_no_internal_dev_jargon() {
    let banned = [
        "D60",
        "D65",
        "D67",
        "D26",
        "FR-F",
        "M4b",
        "Proto v",
        "harnixd",
        "unsafe_code",
        "GIT_DIR",
        "buildScripts",
        "procMacro",
    ];
    for &sec in SettingsSection::ALL {
        for word in banned {
            assert!(
                !sec.title().contains(word) && !sec.subtitle().contains(word),
                "SettingsSection::{sec:?} 文案包含内部开发术语 `{word}`"
            );
        }
    }
    let ui_src = include_str!("../ui.rs");
    let start = ui_src
        .find("fn build_settings_modal(")
        .expect("settings modal fn");
    let end = ui_src[start..]
        .find("fn render_agent_markdown(")
        .expect("end of settings fns");
    let settings_src = &ui_src[start..start + end];
    for word in banned {
        assert!(
            !settings_src.contains(word),
            "设置界面源码包含内部开发术语 `{word}`"
        );
    }
}

#[test]
fn composer_image_attachments_validate_remove_and_send() {
    let dir = std::env::temp_dir().join(format!("harnix-composer-images-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    for i in 1..=5 {
        std::fs::write(dir.join(format!("img{i}.png")), png).unwrap();
    }
    std::fs::write(dir.join("note.txt"), b"hello").unwrap();
    let outside = std::env::temp_dir().join(format!("harnix-outside-{}.png", std::process::id()));
    std::fs::write(&outside, png).unwrap();

    let mut s = state();
    s.workspace_root = dir.clone();

    // 工作区外的合法截图（如桌面截图）自动以内联方式附带
    s.attach_workspace_image_paths(vec![outside.clone()]);
    assert_eq!(s.agent_attached_images.len(), 1);
    assert!(s.agent_attached_images[0].workspace_rel_path.is_none());
    assert!(s.agent_attached_images[0].inline_bytes.is_some());
    s.remove_attached_image(0);
    assert!(s.agent_attached_images.is_empty());

    s.attach_workspace_image_paths(vec![dir.join("note.txt")]);
    assert!(s.agent_attached_images.is_empty());
    assert!(s.status_notice.contains("PNG"));

    s.attach_workspace_image_paths((1..=5).map(|i| dir.join(format!("img{i}.png"))).collect());
    assert_eq!(s.agent_attached_images.len(), 4);
    assert!(s.status_notice.contains("4 张"));

    s.remove_attached_image(1);
    let names: Vec<&str> = s
        .agent_attached_images
        .iter()
        .map(|i| i.display_name.as_str())
        .collect();
    assert_eq!(names, vec!["img1.png", "img3.png", "img4.png"]);

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "composer-attach-image-btn").is_some());
    assert!(rect(&rt, "composer-image-bar").is_some());
    assert!(rect(&rt, "composer-image-chip-0").is_some());

    click(&mut rt, "composer-image-remove-0");
    let names_after: Vec<&str> = rt
        .state
        .agent_attached_images
        .iter()
        .map(|i| i.display_name.as_str())
        .collect();
    assert_eq!(names_after, vec!["img3.png", "img4.png"]);

    // 模拟发送并检查实际下发的 AgentSessionTurnReq.image_paths
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    rt.update(|s, _| {
        s.snapshot.connected = true;
        s.snapshot.sftp_only = false;
        s.client = Some(client);
        s.agent_prompt_input = TextEdit::new("请检查截图");
        s.trigger_agent_run();
    });
    assert!(rt.state.agent_attached_images.is_empty());
    assert_eq!(
        rt.state.agent_timeline.last().unwrap().body,
        "请检查截图\n[附件图片: img3.png, img4.png]"
    );
    let req = rx
        .next_session_turn()
        .expect("expected AgentSessionTurn command");
    assert_eq!(req.image_paths, vec!["img3.png", "img4.png"]);
    assert!(req.inline_images.is_empty());

    let _ = std::fs::remove_file(outside);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn clipboard_paste_and_remote_drag_drop_attach_inline_images() {
    let dir = std::env::temp_dir().join(format!("harnix-remote-img-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x01";
    let drop_png = dir.join("screen.png");
    std::fs::write(&drop_png, png).unwrap();

    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.workspace_root = dir.clone();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.is_remote = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);

    // 无效字节拒绝粘贴；超 4 MiB 拒绝粘贴
    assert!(!s.paste_image_bytes("bad.png".into(), b"not png".to_vec()));
    let mut huge = png.to_vec();
    huge.resize(4 * 1024 * 1024 + 1, 0);
    assert!(!s.paste_image_bytes("huge.png".into(), huge));

    // 合法截图粘贴为内联图片
    assert!(s.paste_image_bytes("clipboard.png".into(), png.to_vec()));
    assert_eq!(s.agent_attached_images.len(), 1);

    // SSH 远端模式下拖入本机图片同样以内联方式上传
    let mut rt = runtime(s, 1280.);
    rt.drop_files(vec![drop_png], None);
    rt.frame(0.);
    assert_eq!(
        rt.state.agent_attached_images.len(),
        2,
        "status_notice={} center_mode={:?} dialog={} pending={}",
        rt.state.status_notice,
        rt.state.center_mode,
        rt.state.dialog.is_some(),
        rt.state.files.pending.is_some(),
    );

    rt.update(|s, _| {
        s.agent_prompt_input = TextEdit::new("分析远端截图");
        s.trigger_agent_run();
    });
    let req = rx
        .next_session_turn()
        .expect("expected AgentSessionTurn command");
    assert!(req.image_paths.is_empty());
    assert_eq!(req.inline_images.len(), 2);
    assert_eq!(req.inline_images[0].filename, "clipboard.png");
    assert_eq!(req.inline_images[1].filename, "screen.png");
    assert_eq!(req.inline_images[0].mime, "image/png");
    assert_eq!(req.inline_images[0].data, png);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn running_task_supports_steer_queue_and_ask_user_card() {
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.agent_running = true;
    s.agent_active_task_id = "task-live".into();
    s.agent_active_session_id = "sess-live".into();

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "agent-steer-btn").is_some());
    assert!(rect(&rt, "agent-queue-btn").is_some());

    // 插话
    rt.update(|s, _| {
        s.agent_prompt_input = TextEdit::new("改用方案 B");
    });
    click(&mut rt, "agent-steer-btn");
    let steer = rx.next_steer().expect("expected steer command");
    assert_eq!(steer.task_id, "task-live");
    assert_eq!(steer.message, "改用方案 B");
    assert!(rt.state.agent_prompt_input.text.is_empty());

    // 排队
    rt.update(|s, _| {
        s.agent_prompt_input = TextEdit::new("下一步补测试");
    });
    click(&mut rt, "agent-queue-btn");
    assert_eq!(rt.state.agent_queued_prompts.len(), 1);
    assert!(rect(&rt, "agent-queue-bar").is_some());
    assert!(rect(&rt, "agent-queue-item-0").is_some());

    // 澄清问题卡片在 1280px 与 390px 下都能正常渲染
    let ask_ev = harnix_protocol::AgentStreamEvent {
        task_id: "task-live".into(),
        kind: "user_question_requested".into(),
        delta: "保留旧接口吗？".into(),
        detail_json: serde_json::json!({
            "question": {
                "question_id": "ask-1",
                "task_id": "task-live",
                "session_id": "sess-live",
                "question": "保留旧接口吗？",
                "options": ["保留", "删除"],
                "allow_multiple": false,
                "created_ms": 1
            }
        })
        .to_string(),
        ..Default::default()
    };
    rt.update(|s, _| s.handle_client_event(ClientEvent::AgentStream(ask_ev.clone())));
    rt.frame(0.016);
    assert!(rect(&rt, "agent-question-card").is_some());
    assert!(rect(&rt, "question-opt-0").is_some());

    let mut narrow = state();
    narrow.agent_running = true;
    narrow.agent_active_task_id = "task-live".into();
    narrow.handle_client_event(ClientEvent::AgentStream(ask_ev));
    let rt_narrow = runtime(narrow, 390.);
    assert!(rect(&rt_narrow, "agent-question-card").is_some());
    assert!(rect(&rt_narrow, "question-submit-btn").is_some());

    // 选选项 + 填写补充说明 + 确认回复
    click(&mut rt, "question-opt-0");
    rt.update(|s, _| {
        s.agent_pending_question.as_mut().unwrap().free_text_input =
            TextEdit::new("下个版本再移除");
    });
    click(&mut rt, "question-submit-btn");
    assert!(rt.state.agent_pending_question.is_none());
    let ans = rx
        .next_question_answer()
        .expect("expected question answer command");
    assert_eq!(ans.question_id, "ask-1");
    assert_eq!(ans.selected_options, vec!["保留"]);
    assert_eq!(ans.free_text, "下个版本再移除");
    assert!(!ans.skipped);

    // task_failed 保留待发队列，绝不自动重跑
    rt.update(|s, _| {
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-live".into(),
                kind: "task_failed".into(),
                delta: "boom".into(),
                ..Default::default()
            },
        ));
    });
    assert!(!rt.state.agent_running);
    assert_eq!(rt.state.agent_queued_prompts.len(), 1);
    assert!(rx.next_session_turn().is_none());

    // task_completed 自动派发待发队列首条
    rt.update(|s, _| {
        s.agent_running = true;
        s.agent_active_task_id = "task-2".into();
        s.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-2".into(),
                kind: "task_completed".into(),
                delta: "done".into(),
                ..Default::default()
            },
        ));
    });
    assert!(rt.state.agent_queued_prompts.is_empty());
    assert!(rt.state.agent_running);
    let next_turn = rx
        .next_session_turn()
        .expect("expected queued prompt auto-dispatch");
    assert_eq!(next_turn.prompt, "下一步补测试");
}

#[test]
fn bg_procs_bar_renders_and_stops_running_process() {
    use harnix_protocol::{AgentBgProcProto, AgentStatusResp};
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.snapshot.connected = true;
    s.client = Some(client);
    s.agent_status = Some(AgentStatusResp {
        background_procs: vec![AgentBgProcProto {
            bg_id: "bg-1".into(),
            command_preview: "cargo watch".into(),
            backend_name: "seatbelt".into(),
            pid: 1234,
            running: true,
            exit_code: 0,
            has_exit_code: false,
            elapsed_ms: 4200,
            total_bytes: 128,
        }],
        ..Default::default()
    });

    for width in [390., 1280.] {
        let mut rt = runtime(state(), width);
        rt.update(|st, _| {
            st.agent_status = s.agent_status.clone();
        });
        rt.frame(0.016);
        assert!(rect(&rt, "agent-bg-procs-bar").is_some(), "width={width}");
        assert!(rect(&rt, "agent-bg-proc-bg-1").is_some(), "width={width}");
        assert!(
            rect(&rt, "agent-bg-proc-stop-bg-1").is_some(),
            "width={width}"
        );
    }

    let mut rt = runtime(s, 1280.);
    click(&mut rt, "agent-bg-proc-stop-bg-1");
    let stop = rx.next_bg_proc_stop().expect("expected AgentBgProcStopReq");
    assert_eq!(stop.bg_id, "bg-1");
}

#[test]
fn custom_slash_commands_suggest_render_and_project_hooks_toggle_works() {
    use harnix_protocol::{AgentCustomCommandProto, AgentStatusResp};
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.agent_status = Some(AgentStatusResp {
        custom_commands: vec![AgentCustomCommandProto {
            name: "review".into(),
            description: "代码风险审查".into(),
            template: "请重点审查 $ARGUMENTS 的边界条件".into(),
            source_path: ".harnix/commands/review.md".into(),
        }],
        ..Default::default()
    });
    s.agent_prompt_input = TextEdit::new("/rev");

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "slash-opt-/review").is_some());
    click(&mut rt, "slash-opt-/review");
    assert_eq!(rt.state.agent_prompt_input.text, "/review ");

    rt.update(|st, _| {
        st.agent_prompt_input = TextEdit::new("/review src/lib.rs");
        st.trigger_agent_run();
    });
    let turn = rx
        .next_session_turn()
        .expect("expected rendered custom command turn");
    assert_eq!(turn.prompt, "请重点审查 src/lib.rs 的边界条件");

    let mut rt = Runtime::new(
        {
            let mut s2 = state();
            s2.snapshot.connected = true;
            s2.snapshot.sftp_only = false;
            let (client2, rx2) = crate::client::DaemonClientHandle::test_connected_client_pair();
            s2.client = Some(client2);
            rx = rx2;
            s2.open_settings(SettingsSection::Models);
            s2
        },
        view_desktop,
        (1280., 1600.),
        Env::new(true, 1.),
    );
    rt.on_key = Some(on_key);
    rt.frame(0.);
    assert!(!rt.state.agent_enable_project_hooks);
    click(&mut rt, "settings-enable-project-hooks-toggle");
    assert!(rt.state.agent_enable_project_hooks);
    click(&mut rt, "settings-save-roles-btn");
    let mut cfg_req = None;
    while let Some(req) = rx.next_provider_config() {
        if req.save_roles {
            cfg_req = Some(req);
            break;
        }
    }
    let cfg_req = cfg_req.expect("expected save_roles AgentProviderConfigReq");
    assert!(cfg_req.enable_project_hooks);
}

#[test]
fn plan_mode_picker_slash_plan_and_approve_execute_button() {
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.mode_menu = true;

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "mode-opt-plan").is_some());
    assert!(rect(&rt, "mode-opt-advisor").is_some());
    assert!(rect(&rt, "mode-opt-execute").is_some());
    click(&mut rt, "mode-opt-plan");
    assert_eq!(rt.state.agent_exec_mode, "plan");

    rt.update(|st, _| {
        st.agent_prompt_input = TextEdit::new("/plan 设计缓存层");
        st.trigger_agent_run();
    });
    let plan_turn = rx.next_session_turn().expect("expected plan turn");
    assert_eq!(plan_turn.mode, "plan");
    assert_eq!(plan_turn.prompt, "设计缓存层");

    rt.update(|st, _| {
        st.agent_running = false;
        st.agent_plan = vec![AgentPlanStep {
            id: "1".into(),
            title: "梳理现有调用点".into(),
            status: "completed".into(),
            note: String::new(),
        }];
    });
    rt.frame(0.016);
    assert!(rect(&rt, "agent-plan-approve-bar").is_some());
    click(&mut rt, "plan-approve-execute-btn");
    assert_eq!(rt.state.agent_exec_mode, "execute");
    let exec_turn = rx.next_session_turn().expect("expected execute turn");
    assert_eq!(exec_turn.mode, "execute");
    assert!(exec_turn.prompt.contains("已确认的方案"));
}

#[test]
fn reasoning_effort_settings_slash_and_turn_forwarding() {
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);

    let mut rt = Runtime::new(s, view_desktop, (1280., 1600.), Env::new(true, 1.));
    rt.on_key = Some(on_key);
    rt.frame(0.);

    rt.update(|st, _| {
        assert!(st.try_handle_slash_command("/effort high"));
        st.agent_prompt_input = TextEdit::new("分析并发问题");
        st.trigger_agent_run();
    });
    let turn = rx.next_session_turn().expect("expected turn");
    assert_eq!(turn.reasoning_effort, "high");

    rt.update(|st, _| {
        st.agent_reasoning_effort = "auto".into();
        st.open_settings(SettingsSection::Models);
    });
    rt.frame(0.016);
    click(&mut rt, "settings-reasoning-effort-btn");
    assert_eq!(rt.state.agent_reasoning_effort, "low");
    click(&mut rt, "settings-reasoning-effort-btn");
    assert_eq!(rt.state.agent_reasoning_effort, "medium");
    click(&mut rt, "settings-save-roles-btn");
    let mut saved = None;
    while let Some(req) = rx.next_provider_config() {
        if req.save_roles {
            saved = Some(req);
            break;
        }
    }
    assert_eq!(
        saved.expect("expected save_roles").reasoning_effort,
        "medium"
    );
}

#[test]
fn slash_memory_displays_saved_memory_summary() {
    use harnix_protocol::AgentStatusResp;
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.agent_status = Some(AgentStatusResp {
        memory_summary: "[项目记忆]\n优先运行 cargo test --offline".into(),
        ..Default::default()
    });
    let mut rt = runtime(s, 1280.);
    rt.update(|st, tx| {
        assert!(st.try_handle_slash_command("/memory"));
        tx.instant();
    });
    assert!(matches!(
        rt.state.dialog,
        Some(conversation::Dialog::Memory)
    ));
    rt.frame(1.0 / 60.0);
    assert!(rect(&rt, "memory-dialog").is_some());
}

#[test]
fn git_panel_ai_draft_button_fills_commit_input_without_committing() {
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.show_tab(DrawerTab::Git);

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "git-ai-draft-btn").is_some());
    click(&mut rt, "git-ai-draft-btn");
    assert!(rx.next_git_draft().is_some());

    rt.update(|st, _| {
        st.handle_client_event(ClientEvent::AgentGitDraft(
            harnix_protocol::AgentGitDraftResp {
                ok: true,
                commit_message: "fix: 修复边界条件".into(),
                pr_title: "修复边界".into(),
                pr_body: "补充了边界检查".into(),
                suggest_signoff: true,
                changed_summary: "M src/lib.rs".into(),
                message: "已生成草案".into(),
            },
        ));
    });
    rt.frame(0.016);
    assert_eq!(rt.state.git_commit_input.text, "fix: 修复边界条件");
    assert!(rt.state.git_signoff);
    assert!(rect(&rt, "git-pr-draft-card").is_some());
}

#[test]
fn editor_inline_edit_opens_previews_applies_with_single_undo_and_cancels() {
    let km = Keymap::default_platform();
    assert_eq!(
        km.lookup(&KeyChord::new(true, false, false, KeyCode::Char('i'))),
        Some("agent.inline_edit")
    );

    let root = tempfile::tempdir().unwrap();
    let ws = root.path().canonicalize().unwrap();
    let file = ws.join("main.rs");
    let orig = "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    std::fs::write(&file, orig).unwrap();

    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.workspace_root = ws;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.open_file(&file);
    // 光标放到第 2 行 "    a + b"
    let tab = s.active_tab_mut().unwrap();
    let line1_start = tab.doc.line_start_byte(1);
    tab.cursors.set_single(line1_start);

    let mut rt = runtime(s, 1280.);
    rt.update(|st, tx| {
        st.execute_command("agent.inline_edit", Some(tx));
        st.inline_edit_input = TextEdit::new("使用 checked_add 并 unwrap");
    });
    rt.frame(0.016);
    assert!(rect(&rt, "inline-edit-card").is_some());
    assert!(rect(&rt, "inline-edit-run-btn").is_some());

    click(&mut rt, "inline-edit-run-btn");
    let req = rx
        .next_inline_edit()
        .expect("should emit AgentInlineEditReq");
    assert_eq!(req.selected_text, "    a + b");
    assert_eq!(req.instruction, "使用 checked_add 并 unwrap");

    rt.update(|st, _| {
        st.handle_client_event(ClientEvent::AgentInlineEdit(
            harnix_protocol::AgentInlineEditResp {
                ok: true,
                replacement: "    a.checked_add(b).unwrap()".into(),
                unified_diff:
                    "--- a/main.rs\n+++ b/main.rs\n-    a + b\n+    a.checked_add(b).unwrap()\n"
                        .into(),
                message: "ok".into(),
                provider: "openai-compat".into(),
                model: "mock".into(),
                input_tokens: 10,
                output_tokens: 8,
            },
        ));
    });
    rt.frame(0.016);
    assert!(rect(&rt, "inline-edit-diff").is_some());
    assert!(rect(&rt, "inline-edit-accept-btn").is_some());

    click(&mut rt, "inline-edit-accept-btn");
    assert!(rt.state.inline_edit.is_none());
    let tab = rt.state.active_tab_ref().unwrap();
    assert!(tab.doc.is_dirty());
    assert!(tab.doc.export_string().contains("checked_add"));
    // 绝不自动写盘
    assert_eq!(std::fs::read_to_string(&file).unwrap(), orig);

    // 单次 Undo 即可完整还原
    let tab = rt.state.active_tab_mut().unwrap();
    assert!(tab.doc.undo(&mut tab.cursors));
    tab.sync_derived();
    assert_eq!(tab.doc.export_string(), orig);

    // 再次打开并按取消关闭
    rt.update(|st, tx| {
        st.execute_command("agent.inline_edit", Some(tx));
    });
    rt.frame(0.016);
    assert!(rect(&rt, "inline-edit-card").is_some());
    click(&mut rt, "inline-edit-cancel-btn");
    assert!(rt.state.inline_edit.is_none());
}

#[test]
fn mcp_settings_supports_http_transport_and_displays_resources_and_prompts() {
    let mut s = state();
    s.open_settings(SettingsSection::Extensions);
    s.mcp_form_open = true;
    s.mcp_servers = vec![harnix_protocol::AgentMcpServerInfo {
        name: "docs".into(),
        scope: "project".into(),
        transport: "http".into(),
        url: "http://127.0.0.1:9999/mcp".into(),
        command_preview: "http://127.0.0.1:9999/mcp".into(),
        capabilities: vec!["tools".into(), "resources".into(), "prompts".into()],
        trusted: true,
        status: "running".into(),
        fingerprint: "abcdef0123456789".into(),
        resources: vec![harnix_protocol::AgentMcpResourceInfo {
            uri: "doc://readme".into(),
            name: "项目说明".into(),
            description: "README".into(),
            mime_type: "text/markdown".into(),
        }],
        prompts: vec![harnix_protocol::AgentMcpPromptInfo {
            name: "review-guide".into(),
            description: "审查模板".into(),
            arguments: vec![],
        }],
        ..Default::default()
    }];
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "mcp-card-docs").is_some());
    assert!(rect(&rt, "mcp-transport-http").is_some());
    click(&mut rt, "mcp-transport-http");
    assert_eq!(rt.state.mcp_draft_transport, "http");
    assert!(rect(&rt, "mcp-draft-url-input").is_some());
}

#[test]
fn composer_suggests_and_inserts_mcp_resources_and_prompts() {
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.mcp_servers = vec![harnix_protocol::AgentMcpServerInfo {
        name: "docs".into(),
        scope: "project".into(),
        transport: "http".into(),
        url: "http://127.0.0.1:9999/mcp".into(),
        trusted: true,
        enabled: true,
        status: "running".into(),
        resources: vec![harnix_protocol::AgentMcpResourceInfo {
            uri: "doc://guide".into(),
            name: "开发指南".into(),
            description: "Guide".into(),
            mime_type: "text/markdown".into(),
        }],
        prompts: vec![harnix_protocol::AgentMcpPromptInfo {
            name: "review".into(),
            description: "代码审查模板".into(),
            arguments: vec![harnix_protocol::AgentMcpPromptArgInfo {
                name: "area".into(),
                description: "模块".into(),
                required: true,
            }],
        }],
        ..Default::default()
    }];
    s.agent_prompt_input = TextEdit::new("请参考 @mcp:");
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "agent-at-suggestions").is_some());
    assert!(rect(&rt, "at-opt-mcp:docs:doc://guide").is_some());
    click(&mut rt, "at-opt-mcp:docs:doc://guide");
    assert!(
        rt.state
            .agent_prompt_input
            .text
            .contains("@mcp:docs:doc://guide ")
    );

    rt.update(|st, _| {
        st.agent_prompt_input = TextEdit::new("/mcp:");
    });
    rt.frame(0.016);
    assert!(rect(&rt, "agent-slash-suggestions").is_some());
    assert!(rect(&rt, "slash-opt-/mcp:docs:review").is_some());
    click(&mut rt, "slash-opt-/mcp:docs:review");
    assert_eq!(rt.state.agent_prompt_input.text, "/mcp:docs:review ");
}

#[test]
fn turn_quick_rewind_reloads_clean_tab_prefills_prompt_and_guards_dirty_tabs() {
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().canonicalize().unwrap();
    let file = ws.join("lib.rs");
    std::fs::write(&file, "pub fn v() -> i32 { 2 }\n").unwrap();

    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.workspace_root = ws;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.open_file(&file);
    s.apply_loaded_session_json(
        r#"{
        "session_id":"s-qw",
        "turn_checkpoints":[{"message_index":0,"pre_edit_snapshot_id":"snap-0"}],
        "messages":[{"role":"user","content":[{"type":"text","text":"把返回值改成 2"}]},
                    {"role":"assistant","content":[{"type":"text","text":"已改成 2"}]}]
    }"#,
    );

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "msg-quick-rewind-1").is_some());
    click(&mut rt, "msg-quick-rewind-1");
    let req = rx.next_session_branch().expect("expected rewind_both rpc");
    assert_eq!(req.action, "rewind_both");
    assert_eq!(req.target_message_index, 0);

    // 模拟磁盘已恢复为 1，收到回执后应自动重载干净标签并回填原提问
    std::fs::write(&file, "pub fn v() -> i32 { 1 }\n").unwrap();
    rt.update(|st, _| {
        st.handle_client_event(ClientEvent::AgentSessionBranched(
            harnix_protocol::AgentSessionBranchResp {
                ok: true,
                session_id: "s-qw".into(),
                restored_snapshot_id: "snap-0".into(),
                pre_rewind_snapshot_id: "pre-rewind-1".into(),
                rewound_prompt: "把返回值改成 2".into(),
                session_json: r#"{"session_id":"s-qw","messages":[]}"#.into(),
                message: "已回退".into(),
            },
        ));
    });
    assert_eq!(
        rt.state.active_tab_ref().unwrap().doc.export_string(),
        "pub fn v() -> i32 { 1 }\n"
    );
    assert_eq!(rt.state.agent_prompt_input.text, "把返回值改成 2");

    // 若编辑器存在未保存改动，一键撤回应弹出提示对话框与“先保存全部文件”按钮
    rt.update(|st, _| {
        st.apply_loaded_session_json(
            r#"{
            "session_id":"s-qw",
            "turn_checkpoints":[{"message_index":0,"pre_edit_snapshot_id":"snap-0"}],
            "messages":[{"role":"user","content":[{"type":"text","text":"再改"}]},
                        {"role":"assistant","content":[{"type":"text","text":"好的"}]}]
        }"#,
        );
        let tab = st.active_tab_mut().unwrap();
        let _ = tab
            .doc
            .apply_edits(&mut tab.cursors, vec![(0..0, "// dirty\n".into())]);
    });
    rt.frame(0.016);
    click(&mut rt, "msg-quick-rewind-1");
    assert!(matches!(
        rt.state.dialog,
        Some(conversation::Dialog::Rewind { .. })
    ));
    assert!(rect(&rt, "rewind-dirty-warning").is_some());
    assert!(rect(&rt, "rewind-save-all-btn").is_some());
}

#[test]
fn workspace_parallel_tasks_bar_switches_starts_new_and_stops_specific_task() {
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.agent_active_session_id = "s-1".into();
    s.agent_active_task_id = "t-1".into();
    s.agent_running = true;
    s.active_tasks = vec![
        harnix_protocol::AgentActiveTaskProto {
            task_id: "t-1".into(),
            session_id: "s-1".into(),
            title: "修复编码".into(),
            mode: "execute".into(),
            role: "implementer".into(),
            status: "running".into(),
            current_step: 2,
            active_tool: "fs_read".into(),
            started_ms: 100,
        },
        harnix_protocol::AgentActiveTaskProto {
            task_id: "t-2".into(),
            session_id: "s-2".into(),
            title: "审查 PR".into(),
            mode: "plan".into(),
            role: "reviewer".into(),
            status: "running".into(),
            current_step: 1,
            active_tool: "git_diff".into(),
            started_ms: 101,
        },
    ];

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "agent-parallel-tasks-bar").is_some());
    assert!(rect(&rt, "parallel-task-t-1").is_some());
    assert!(rect(&rt, "parallel-task-t-2").is_some());
    let stage = bounds(&rt, "agent-stage");
    let detail = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("parallel-task-detail-t-1"))
        .expect("应渲染并行任务详情");
    assert!(
        detail
            .text
            .as_deref()
            .is_some_and(|t| t.contains("执行 · 第 2 步 · fs_read")),
        "{:?}",
        detail.text
    );
    assert!(
        detail.rect[2] > 80.0,
        "详情不应被固定宽度截断：{:?}",
        detail.rect
    );
    let new_btn = bounds(&rt, "new-parallel-task-btn");
    assert!(
        new_btn[0] + new_btn[2] <= stage[0] + stage[2],
        "新建并行任务按钮应在可见舞台内：{new_btn:?} / {stage:?}"
    );

    // 点击 "+ 并行任务" 打开空白可发送会话，不清空后台运行任务列表
    click(&mut rt, "new-parallel-task-btn");
    assert!(rt.state.agent_active_session_id.is_empty());
    assert!(!rt.state.agent_running);
    assert_eq!(rt.state.active_tasks.len(), 2);

    // 直接停止后台并行任务 t-2，不需要先切换过去
    click(&mut rt, "parallel-task-stop-t-2");
    let cancel = rx.next_agent_cancel().expect("expected AgentCancelReq");
    assert_eq!(cancel.task_id, "t-2");
}

#[test]
fn rune_ui_enhancements_render_selectable_markdown_quote_and_boundaries() {
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.apply_loaded_session_json(
        r##"{
        "session_id":"s-rune-ui",
        "messages":[
            {"role":"user","content":[{"type":"text","text":"总结改动"}]},
            {"role":"assistant","content":[{"type":"text","text":"# 标题\n\n> 重要引用\n\n正文段落\n\n```rust\nfn ok() -> bool { true }\n```\n\n| 项 | 状态 |\n| --- | --- |\n| 渲染 | 完成 |"}]}
        ]
    }"##,
    );
    let rt = runtime(s, 1280.);
    // 确认标题、引用、正文、代码块、表格均正常渲染且外层面板异常隔离不影响键名
    assert!(rect(&rt, "ag-md-1-h-0").is_some());
    assert!(rect(&rt, "ag-md-1-q-1").is_some());
    assert!(rect(&rt, "ag-md-1-p-2").is_some());
    assert!(rect(&rt, "ag-md-1-c-3").is_some());
    assert!(rect(&rt, "ag-md-1-tbl-4").is_some());
    // 引用块左侧有 3px 强调边线（非四周统一边框）
    let quote_rect = bounds(&rt, "ag-md-1-q-1");
    assert!(quote_rect[2] > 0. && quote_rect[3] > 0.);
    // 确认关键面板在异常隔离边界下正常挂载
    assert!(rect(&rt, "agent-center-header").is_some());
    assert!(rect(&rt, "drawer-header").is_some());
    assert!(rect(&rt, "boundary-center-agent-fallback").is_none());
    assert!(rect(&rt, "boundary-right-drawer-fallback").is_none());
}

#[test]
fn multi_provider_model_picker_auto_mode_inline_edit_and_role_dropdown() {
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().canonicalize().unwrap();
    let file = ws.join("lib.rs");
    std::fs::write(&file, "pub fn a() -> i32 { 1 }\n").unwrap();

    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.workspace_root = ws;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.open_file(&file);
    s.handle_client_event(ClientEvent::AgentProviderConfig(
        harnix_protocol::AgentProviderConfigResp {
            ok: true,
            default_provider: "auto".into(),
            default_model: "auto".into(),
            base_url: String::new(),
            egress_mode: "cloud_direct".into(),
            presets: vec![
                harnix_protocol::AgentProviderPresetProto {
                    id: "deepseek".into(),
                    display_name: "DeepSeek".into(),
                    default_base_url: "https://api.deepseek.com".into(),
                    default_model: "deepseek-chat".into(),
                    suggested_models: vec!["deepseek-chat".into()],
                    api_key_env: "DEEPSEEK_API_KEY".into(),
                    is_local: false,
                    has_credential: true,
                    credential_source: "credentials".into(),
                    configured_base_url: "https://api.deepseek.com".into(),
                    fetched_models: vec!["deepseek-chat".into(), "deepseek-reasoner".into()],
                    models_fetched_live: true,
                    fetch_error: String::new(),
                },
                harnix_protocol::AgentProviderPresetProto {
                    id: "openai".into(),
                    display_name: "OpenAI".into(),
                    default_base_url: "https://api.openai.com/v1".into(),
                    default_model: "gpt-4.1".into(),
                    suggested_models: vec!["gpt-4.1".into()],
                    api_key_env: "OPENAI_API_KEY".into(),
                    is_local: false,
                    has_credential: true,
                    credential_source: "credentials".into(),
                    configured_base_url: "https://api.openai.com/v1".into(),
                    fetched_models: vec!["gpt-4.1".into()],
                    models_fetched_live: true,
                    fetch_error: String::new(),
                },
            ],
            message: "ok".into(),
            roles: vec![harnix_protocol::AgentRoleBindingProto {
                name: "reviewer".into(),
                title: "代码审查 (reviewer)".into(),
                description: "审查".into(),
                source: "builtin".into(),
                template_model: String::new(),
                configured_binding: String::new(),
                configured_fallbacks: Vec::new(),
                effective_provider: "deepseek".into(),
                effective_model: "deepseek-reasoner".into(),
                source_layer: "auto(推理分析)".into(),
                warnings: Vec::new(),
            }],
            ignore_same_model_review_warning: false,
            require_verification_before_finish: false,
            enable_project_hooks: false,
            reasoning_effort: "auto".into(),
            available_models: vec![
                harnix_protocol::AgentAvailableModelProto {
                    provider: "deepseek".into(),
                    provider_name: "DeepSeek".into(),
                    id: "deepseek-chat".into(),
                    display_name: "deepseek-chat".into(),
                    supports_vision: false,
                    supports_reasoning: false,
                    context_window: 128_000,
                    source: "live".into(),
                },
                harnix_protocol::AgentAvailableModelProto {
                    provider: "deepseek".into(),
                    provider_name: "DeepSeek".into(),
                    id: "deepseek-reasoner".into(),
                    display_name: "deepseek-reasoner".into(),
                    supports_vision: false,
                    supports_reasoning: true,
                    context_window: 128_000,
                    source: "live".into(),
                },
                harnix_protocol::AgentAvailableModelProto {
                    provider: "openai".into(),
                    provider_name: "OpenAI".into(),
                    id: "gpt-4.1".into(),
                    display_name: "gpt-4.1".into(),
                    supports_vision: true,
                    supports_reasoning: false,
                    context_window: 128_000,
                    source: "live".into(),
                },
            ],
            auto_resolved_label: "deepseek/deepseek-chat".into(),
        },
    ));

    let mut rt = runtime(s, 1280.);
    // 1. 打开对话底栏模型选择器，确认自动模式和跨供应商模型均可见
    click(&mut rt, "agent-model-picker-btn");
    assert!(rect(&rt, "model-picker-panel").is_some());
    assert!(rect(&rt, "model-opt-auto").is_some());
    assert!(rect(&rt, "model-opt-deepseek-deepseek-chat").is_some());
    assert!(rect(&rt, "model-opt-openai-gpt-4.1").is_some());

    // 2. 搜索过滤后只保留 openai/gpt-4.1，并切换过去
    rt.update(|st, _| st.model_search_input = TextEdit::new("gpt-4"));
    rt.frame(0.016);
    assert!(rect(&rt, "model-opt-deepseek-deepseek-chat").is_none());
    assert!(rect(&rt, "model-opt-openai-gpt-4.1").is_some());
    click(&mut rt, "model-opt-openai-gpt-4.1");
    assert_eq!(rt.state.agent_provider, "openai");
    assert_eq!(rt.state.agent_model, "gpt-4.1");
    assert!(rect(&rt, "model-picker-panel").is_none());

    // 3. 在设置-模型供应商页编辑另一供应商，不覆盖当前活跃对话模型
    rt.update(|st, _| st.open_settings(SettingsSection::Providers));
    rt.frame(0.016);
    click(&mut rt, "settings-preset-deepseek");
    assert_eq!(rt.state.settings_editing_provider, "deepseek");
    assert_eq!(rt.state.agent_provider, "openai");
    assert_eq!(rt.state.agent_model, "gpt-4.1");
    click(&mut rt, "settings-save-provider-btn");
    let save_req = rx
        .next_provider_config()
        .expect("expected save_provider_only req");
    // 先取出 open_settings 触发的只读拉取请求
    let save_req = if save_req.save_provider_only {
        save_req
    } else {
        rx.next_provider_config()
            .expect("expected save_provider_only req")
    };
    assert!(save_req.save_provider_only);
    assert_eq!(save_req.default_provider, "deepseek");

    // 4. 在设置-模型与隐私页通过角色下拉直接选中跨供应商模型
    rt.update(|st, _| st.open_settings(SettingsSection::Models));
    rt.frame(0.016);
    click(&mut rt, "role-pick-btn-reviewer");
    assert!(rect(&rt, "role-picker-panel-reviewer").is_some());
    click(&mut rt, "role-opt-reviewer-openai-gpt-4.1");
    assert_eq!(
        rt.state
            .agent_role_binding_inputs
            .get("reviewer")
            .unwrap()
            .text,
        "openai::gpt-4.1"
    );

    // 5. 关闭设置后在内联 AI 改写浮卡里切换模型并验证发出的请求
    click(&mut rt, "settings-close-btn");
    rt.update(|st, tx| {
        st.execute_command("agent.inline_edit", Some(tx));
        st.inline_edit_input = TextEdit::new("改成 2");
    });
    rt.frame(0.016);
    click(&mut rt, "inline-edit-model-btn");
    assert!(rect(&rt, "inline-edit-model-picker").is_some());
    click(&mut rt, "inline-edit-model-opt-deepseek-deepseek-reasoner");
    click(&mut rt, "inline-edit-run-btn");
    let ie_req = rx.next_inline_edit().expect("expected inline edit req");
    assert_eq!(ie_req.provider_override, "deepseek");
    assert_eq!(ie_req.model_override, "deepseek-reasoner");
}
