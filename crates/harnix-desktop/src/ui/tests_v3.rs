use super::*;
use harnix_protocol::{AgentPendingPatch, PtyOpenResp};
use rune::{Env, Runtime};

fn state() -> DesktopState {
    let mut s = DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
    s.agent_presets = vec![test_preset(
        "deepseek",
        "DeepSeek",
        "https://api.deepseek.com",
        "deepseek-chat",
        &["deepseek-chat"],
    )];
    s.agent_connections = vec![test_conn(
        "deepseek",
        "deepseek",
        "DeepSeek 主力",
        &["deepseek-chat"],
    )];
    s.agent_available_models = vec![harnix_protocol::AgentAvailableModelProto {
        provider: "deepseek".into(),
        provider_name: "DeepSeek 主力".into(),
        id: "deepseek-chat".into(),
        display_name: "deepseek-chat".into(),
        supports_vision: false,
        supports_reasoning: false,
        context_window: 128_000,
        source: "live".into(),
        provider_kind: "deepseek".into(),
        supports_reasoning_effort: false,
    }];
    s
}
fn test_conn(
    id: &str,
    kind: &str,
    name: &str,
    models: &[&str],
) -> harnix_protocol::AgentProviderConnectionProto {
    harnix_protocol::AgentProviderConnectionProto {
        id: id.into(),
        kind: kind.into(),
        display_name: name.into(),
        base_url: String::new(),
        default_base_url: format!("https://{id}.example/v1"),
        api_key_env: String::new(),
        is_local: false,
        has_credential: true,
        credential_source: "credentials".into(),
        fetched_models: models.iter().map(|m| m.to_string()).collect(),
        models_fetched_live: true,
        fetch_error: String::new(),
    }
}

fn test_preset(
    id: &str,
    name: &str,
    base: &str,
    model: &str,
    models: &[&str],
) -> harnix_protocol::AgentProviderPresetProto {
    harnix_protocol::AgentProviderPresetProto {
        id: id.into(),
        display_name: name.into(),
        default_base_url: base.into(),
        default_model: model.into(),
        suggested_models: models.iter().map(|m| m.to_string()).collect(),
        ..Default::default()
    }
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
fn click_at(rt: &mut Runtime<DesktopState>, x: f32, y: f32) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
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
fn assert_attached_popup(
    rt: &Runtime<DesktopState>,
    trigger_key: &str,
    panel_key: &str,
    min_w: f32,
    max_w: f32,
) {
    let trig = bounds(rt, trigger_key);
    let panel = bounds(rt, panel_key);
    assert!(
        (min_w - 1.0..=max_w + 1.0).contains(&panel[2]),
        "{panel_key} 宽度 {:.1} 不在 {min_w:.0}..={max_w:.0} 内：{panel:?}",
        panel[2]
    );
    let horizontal_overlap = panel[0] < trig[0] + trig[2] && panel[0] + panel[2] > trig[0];
    assert!(
        horizontal_overlap,
        "{panel_key} 没有贴着 {trigger_key}：button={trig:?} panel={panel:?}"
    );
    let below_gap = panel[1] - (trig[1] + trig[3]);
    let above_gap = trig[1] - (panel[1] + panel[3]);
    assert!(
        (below_gap - 6.0).abs() <= 2.0 || (above_gap - 6.0).abs() <= 2.0,
        "{panel_key} 没有紧贴 {trigger_key} 弹出：button={trig:?} panel={panel:?} below={below_gap} above={above_gap}"
    );
}

#[test]
fn hover_highlight_is_generous_on_composer_controls() {
    let mut rt = runtime(state(), 1280.);
    let info = |rt: &Runtime<DesktopState>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("找不到 {key}"))
    };

    let before = info(&rt, "composer-project");
    assert!(
        before.rect[3] >= 28.0,
        "工作区选择器高度太小: {:?}",
        before.rect
    );
    assert!(
        before.radius >= 12.0,
        "工作区选择器圆角太小: {}",
        before.radius
    );
    assert_eq!(before.help.as_deref(), Some("选择项目"));
    rt.pointer_move(
        before.rect[0] + before.rect[2] / 2.,
        before.rect[1] + before.rect[3] / 2.,
    );
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    let hovered = info(&rt, "composer-project");
    assert!(
        hovered.effective_fill != before.effective_fill,
        "悬停后工作区选择器应出现背景高亮"
    );

    let mode = info(&rt, "agent-mode-toggle-btn");
    assert!(
        mode.rect[3] >= 28.0,
        "执行模式按钮高度太小: {:?}",
        mode.rect
    );
    assert!(mode.radius >= 12.0, "执行模式按钮圆角太小: {}", mode.radius);

    let plus = info(&rt, "composer-quick-plus");
    assert!(
        plus.rect[2] >= 30.0 && plus.rect[3] >= 30.0,
        "快捷按钮点击区太小: {:?}",
        plus.rect
    );
    assert_eq!(plus.help.as_deref(), Some("添加上下文"));

    let mut s = state();
    s.launcher_open = true;
    let mut rt = runtime(s, 1280.);
    for key in ["file-menu", "launcher-git-branch"] {
        let before = info(&rt, key);
        rt.pointer_move(
            before.rect[0] + before.rect[2] / 2.,
            before.rect[1] + before.rect[3] / 2.,
        );
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        let hovered = info(&rt, key);
        assert!(
            hovered.effective_fill != before.effective_fill,
            "{key} 悬停后应出现背景高亮"
        );
    }
}

#[test]
fn clickable_controls_show_pointer_cursor_and_inputs_keep_text_cursor() {
    let mut rt = runtime(state(), 1280.);
    let [x, y, w, h] = bounds(&rt, "composer-project");
    rt.pointer_move(x + w / 2., y + h / 2.);
    assert_eq!(rt.cursor(), Cursor::Pointer);

    let [x, y, w, h] = bounds(&rt, "agent-prompt-input");
    rt.pointer_move(x + w / 2., y + h / 2.);
    assert_eq!(rt.cursor(), Cursor::Text);

    let [x, y, w, h] = bounds(&rt, "left-splitter");
    rt.pointer_move(x + w / 2., y + h / 2.);
    assert_eq!(
        rt.cursor(),
        Cursor::ResizeEw,
        "面板宽度分隔条应显示拖拽列宽光标，而不是手形"
    );

    click(&mut rt, "composer-project");
    let [x, y, w, h] = bounds(&rt, "workspace-new-project");
    rt.pointer_move(x + w / 2., y + h / 2.);
    assert_eq!(rt.cursor(), Cursor::Pointer);

    let mut s = state();
    s.activate_tab(DrawerTab::Transfer);
    let mut rt = runtime(s, 1280.);
    let [x, y, w, h] = bounds(&rt, "xfer-pane-splitter");
    rt.pointer_move(x + w / 2., y + h / 2.);
    assert_eq!(rt.cursor(), Cursor::ResizeEw);
    let [x, y, w, h] = bounds(&rt, "xfer-queue-splitter");
    rt.pointer_move(x + w / 2., y + h / 2.);
    assert_eq!(rt.cursor(), Cursor::ResizeNs);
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
    assert_eq!(bounds(&rt, "custom-titlebar"), [0., 0., 1280., 40.]);
    assert_eq!(bounds(&rt, "left-rail"), [0., 40., 220., 736.]);
    assert_eq!(bounds(&rt, "agent-stage"), [221., 40., 1059., 736.]);
    assert!(rect(&rt, "right-drawer").is_none());
    assert!(rect(&rt, "subagent-corner-dock").is_none());
    assert_eq!(bounds(&rt, "statusbar"), [0., 776., 1280., 24.]);
    let composer_without_float = bounds(&rt, "composer-card");
    assert!(
        composer_without_float[2] > 700. && composer_without_float[2] <= 720.5,
        "无抽屉时输入框应占满居中栏宽：{composer_without_float:?}"
    );
    // 展开右上角悬浮任务窗时纯悬浮在表层，主对话区与输入框位置和宽度完全不变（不挤压）
    click(&mut rt, "subagent-dock-toggle");
    assert!(rect(&rt, "subagent-corner-dock").is_some());
    let composer_with_float = bounds(&rt, "composer-card");
    assert_eq!(
        composer_without_float, composer_with_float,
        "展开右上角悬浮窗前后输入框位置和宽度应完全一致，不被挤压"
    );
    assert!(rect(&rt, "agent-welcome").is_some());

    // 点左侧“工作台”弹出居中窗口，不再把入口塞进右侧抽屉
    click(&mut rt, "rail-home");
    assert!(rt.state.launcher_open);
    assert!(rect(&rt, "launcher-modal").is_some());
    assert!(rect(&rt, "right-drawer").is_none());
    let modal = bounds(&rt, "launcher-modal");
    assert!(modal[0] > 0. && (modal[0] * 2. + modal[2] - 1280.).abs() <= 2.);
    assert!(modal[2] <= 760.5);

    click(&mut rt, "launcher-Files");
    assert!(!rt.state.launcher_open);
    assert!(rect(&rt, "launcher-modal").is_none());
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    assert_eq!(bounds(&rt, "right-drawer"), [768., 40., 512., 736.]);
    assert!(rect(&rt, "subagent-corner-dock").is_none());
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
    click(&mut rt, "toggle-left-btn");
    assert!(rect(&rt, "left-rail").is_some());

    let mut s = state();
    s.subagent_dock_open = false;
    s.show_tab(DrawerTab::Files);
    let mut rt = runtime(s, 950.);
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
    s.show_tab(DrawerTab::Review);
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
mod plugins;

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
        // 旧“服务商”入口会跳到模型页；没有连接时点添加供应商展开表单再测试连接。
        s.begin_new_connection();
        let rt = runtime(s, 1280.);
        assert!(rect(&rt, "connection-test-btn").is_some(), "{section:?}");
        assert!(
            rt.state
                .connection_editor
                .as_ref()
                .unwrap()
                .api_key
                .is_secure()
        );
    }
}
#[test]
fn model_settings_separates_config_warnings_from_connection_notices() {
    let warning = "agent.unknown: 未知配置键 'unknown'（按 Schema 忽略校验）";
    let mut s = state();
    s.open_settings(SettingsSection::Models);
    s.agent_config_warnings = vec![warning.into()];
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "connection-notices").is_some());
    assert!(rect(&rt, "connection-notice-add-btn").is_none());
    click(&mut rt, "connection-warning-dismiss");
    assert!(rt.state.dismissed_config_warnings.contains(warning));
    assert!(rect(&rt, "connection-notices").is_none());

    let error = "agent.egress_mode: 未知出境模式 'bad'";
    let mut s = state();
    s.open_settings(SettingsSection::Models);
    s.agent_config_warnings = vec![warning.into()];
    s.agent_config_errors = vec![error.into()];
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "connection-config-error-0").is_some());
    click(&mut rt, "connection-warning-dismiss");
    assert!(
        rect(&rt, "connection-warning-dismiss").is_none(),
        "普通警告关闭后应消失"
    );
    assert!(
        rect(&rt, "connection-config-error-0").is_some(),
        "错误级配置诊断不能被普通警告的关闭按钮隐藏"
    );

    let mut s = state();
    s.open_settings(SettingsSection::Models);
    s.agent_config_notices =
        vec!["供应商 deepseek 只有环境变量密钥；请重新添加供应商连接并填写 API Key".into()];
    let rt = runtime(s, 1280.);
    assert!(rect(&rt, "connection-notice-add-btn").is_some());
}

#[test]
fn composer_security_badge_shows_readable_egress_mode() {
    for (mode, expected) in [
        ("cloud_direct", "云端直连"),
        ("client_proxy", "经客户端代理"),
        ("local_only", "仅限本机"),
    ] {
        let mut s = state();
        s.agent_egress_mode = mode.into();
        let mut rt = runtime(s, 1280.);
        let sec = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("composer-security"))
            .expect("应渲染输入区沙箱入口");
        assert!(
            sec.help.as_deref().is_some_and(|h| h.contains(expected)),
            "输入区沙箱悬停说明应包含可读策略：{expected}，实际={:?}",
            sec.help
        );
        click(&mut rt, "subagent-dock-toggle");
        click(&mut rt, "corner-sec-env");
        let badge = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("corner-egress-label"))
            .expect("右上角环境信息应展示可读策略标签");
        assert!(
            badge.text.as_deref().is_some_and(|t| t.contains(expected)),
            "环境信息不应直接显示内部策略枚举值：{mode}，实际={:?}",
            badge.text
        );
    }
}

#[test]
fn role_warning_wraps_inside_role_card() {
    let warning = "审查角色（reviewer）和实现角色（implementer）当前使用同一模型（deepseek/deepseek-chat），交叉审查容易存在盲区，建议为两个角色绑定不同模型。";
    let mut s = state();
    s.open_settings(SettingsSection::Models);
    s.agent_roles = vec![AgentRoleBindingProto {
        name: "reviewer".into(),
        title: "代码审查 (reviewer)".into(),
        description: "审查改动".into(),
        source: "builtin".into(),
        template_model: String::new(),
        configured_binding: "deepseek::deepseek-chat".into(),
        configured_fallbacks: Vec::new(),
        effective_provider: "deepseek".into(),
        effective_model: "deepseek-chat".into(),
        source_layer: "role_config(reviewer)".into(),
        warnings: vec![warning.into()],
    }];
    let rt = runtime(s, 1280.);
    let card = bounds(&rt, "settings-role-routing-card");
    let warning_rect = bounds(&rt, "role-warning-reviewer");
    assert!(
        warning_rect[0] >= card[0] && warning_rect[0] + warning_rect[2] <= card[0] + card[2] + 0.5,
        "角色警告不应超出卡片右边界：card={card:?} warning={warning_rect:?}"
    );
    assert!(
        warning_rect[3] > 24.0,
        "长角色警告应换行显示：warning={warning_rect:?}"
    );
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
fn restoring_a_session_restores_connection_model_effort_and_falls_back_when_missing() {
    let mut s = state();
    s.agent_connections = vec![test_conn("openai-1", "openai", "OpenAI 主力", &["gpt-4.1"])];
    s.agent_egress_mode = "local_only".into();
    s.apply_loaded_session_json(
        r#"{"session_id":"other","selected_provider":"openai-1","selected_model":"gpt-4.1","reasoning_effort":"low"}"#,
    );
    assert_eq!(s.selected_connection_id, "openai-1");
    assert_eq!(s.selected_model, "gpt-4.1");
    assert_eq!(s.selected_reasoning_effort, "low");
    assert_eq!(s.agent_egress_mode, "local_only");
    let req = s.build_session_turn_request("hi".into(), String::new(), Vec::new(), Vec::new());
    assert_eq!(req.provider_override, "openai-1");
    assert_eq!(req.model_override, "gpt-4.1");
    assert!(req.base_url_override.is_empty());
    assert!(req.api_key_override.is_empty());
    assert_eq!(req.reasoning_effort, "low");

    // 自动选型会话必须保持自动，即使历史 JSON 里记录了上次解析出的实际模型。
    // （修复前后端把 selected_* 写成空串，这里会被误判成旧会话并锁死到 gpt-4.1。）
    s.apply_loaded_session_json(
        r#"{"session_id":"auto","selected_provider":"auto","selected_model":"auto","provider":"openai-1","model":"gpt-4.1","reasoning_effort":"medium"}"#,
    );
    assert!(s.is_auto_model());
    assert_eq!(s.selected_reasoning_effort, "medium");
    let req = s.build_session_turn_request("hi".into(), String::new(), Vec::new(), Vec::new());
    assert!(req.provider_override.is_empty());
    assert!(req.model_override.is_empty());

    // 删除连接后重开会话回退自动选型，不再带着已不存在的连接发请求。
    s.apply_loaded_session_json(
        r#"{"session_id":"gone","selected_provider":"deleted","selected_model":"m","reasoning_effort":"high"}"#,
    );
    assert!(s.is_auto_model());
    assert_eq!(s.selected_reasoning_effort, "high");
    assert!(s.status_notice.contains("连接已不存在"));
    let req = s.build_session_turn_request("hi".into(), String::new(), Vec::new(), Vec::new());
    assert!(req.provider_override.is_empty());
    assert!(req.model_override.is_empty());
}
mod hosts;
mod navigation;
#[cfg(unix)]
mod release;
mod workspace;
mod workspaces;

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
                item.clip == inner && rune::render::unpack_clip_radii(item.fade[3]) == [17.; 4]
            }),
            "窗口宽度 {width} 时设置弹窗缺少圆角裁切"
        );
    }
}

#[test]
fn settings_page_uses_grouped_sidebar_and_inline_controls() {
    let mut s = state();
    s.open_settings(SettingsSection::Preferences);
    let rt = runtime(s, 1280.);
    let sidebar = bounds(&rt, "settings-sidebar");
    assert!(
        (sidebar[2] - 232.0).abs() <= 1.0,
        "设置侧栏宽度应贴近参考稿：{sidebar:?}"
    );
    let search = bounds(&rt, "settings-search-box");
    let pref_nav = bounds(&rt, "settings-nav-偏好设置");
    assert!(
        search[1] + search[3] <= pref_nav[1] + 1.0,
        "搜索框应该位于导航分组上方：search={search:?} nav={pref_nav:?}"
    );
    let footer = bounds(&rt, "settings-workspace-footer");
    assert!(
        footer[1] > pref_nav[1] + pref_nav[3],
        "工作区信息应位于侧栏底部：footer={footer:?}"
    );
    let header = bounds(&rt, "settings-modal-header");
    let close = bounds(&rt, "settings-close-btn");
    assert!(
        header[0] >= sidebar[0] + sidebar[2],
        "主内容标题行不应再占用侧栏：header={header:?} sidebar={sidebar:?}"
    );
    assert!(
        close[0] + close[2] <= header[0] + header[2] + 0.5,
        "关闭按钮应在标题行右上角：header={header:?} close={close:?}"
    );

    let card = bounds(&rt, "settings-pref-card");
    let picker = bounds(&rt, "settings-exec-mode-pill");
    assert!(
        picker[0] > card[0] + card[2] * 0.5,
        "下拉胶囊应靠设置项右侧排布：card={card:?} picker={picker:?}"
    );
    let toggle = bounds(&rt, "settings-signoff-toggle");
    assert!(
        (toggle[2] - 42.0).abs() <= 1.0 && (toggle[3] - 24.0).abs() <= 1.0,
        "开关尺寸应跟参考稿的胶囊比例一致：{toggle:?}"
    );

    let mut models = state();
    models.open_settings(SettingsSection::Models);
    let models_rt = runtime(models, 1280.);
    let models_card = bounds(&models_rt, "settings-role-routing-card");
    let egress = bounds(&models_rt, "settings-egress-cloud_direct");
    assert!(rect(&models_rt, "settings-model-page").is_some());
    assert!(
        egress[0] > models_card[0] + models_card[2] * 0.5,
        "数据发送策略应作为右侧分段胶囊展示：card={models_card:?} egress={egress:?}"
    );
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
fn workbench_opens_as_centered_modal_without_owning_drawer_tab() {
    let mut rt = runtime(state(), 1280.);
    assert!(rect(&rt, "right-drawer").is_none());
    assert!(!rt.state.drawer_tabs.contains(&DrawerTab::Launcher));

    click(&mut rt, "rail-home");
    assert!(rt.state.launcher_open);
    assert!(!rt.state.drawer_open);
    assert!(rect(&rt, "launcher-modal").is_some());
    assert!(rect(&rt, "launcher-modal-header").is_some());
    assert!(rect(&rt, "launcher-close-btn").is_some());
    assert!(rect(&rt, "launcher-workspace").is_some());
    assert!(rect(&rt, "launcher-search").is_some());
    let modal = bounds(&rt, "launcher-modal");
    assert!(modal[0] > 0. && (modal[0] * 2. + modal[2] - 1280.).abs() <= 2.);
    assert!((modal[1] * 2. + modal[3] - 800.).abs() <= 2.);
    assert!(modal[2] <= 760.5);

    // 入口里的搜索行直接切到命令面板弹窗，不留两层模态
    click(&mut rt, "launcher-search");
    assert!(!rt.state.launcher_open);
    assert!(rt.state.command_palette_open);
    assert!(rect(&rt, "command-palette-modal").is_some());
    assert!(rect(&rt, "launcher-modal").is_none());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.command_palette_open);

    // 关闭按钮与点外部都能退出弹窗
    click(&mut rt, "rail-home");
    click(&mut rt, "launcher-close-btn");
    assert!(!rt.state.launcher_open);
    assert!(rect(&rt, "launcher-modal").is_none());
    click(&mut rt, "rail-home");
    click_at(&mut rt, 12., 12.);
    assert!(!rt.state.launcher_open);
    assert!(rect(&rt, "launcher-modal").is_none());

    // 右侧抽屉的 + 也弹窗，关闭后抽屉仍停在原标签
    rt.update(|s, _| {
        s.show_tab(DrawerTab::Files);
    });
    rt.frame(0.016);
    click(&mut rt, "drawer-add");
    assert!(rt.state.launcher_open);
    assert!(rect(&rt, "launcher-modal").is_some());
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    assert!(rt.state.drawer_open);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.launcher_open);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    assert!(rt.state.drawer_open);

    let mut narrow = state();
    narrow.open_launcher();
    let rt_narrow = runtime(narrow, 390.);
    assert!(rect(&rt_narrow, "launcher-modal").is_some());
    assert!(rect(&rt_narrow, "launcher-close-btn").is_some());
}

#[test]
fn global_search_opens_as_centered_modal_without_owning_drawer_tab() {
    let mut rt = runtime(state(), 1280.);
    rt.update(|s, tx| s.execute_command("search.global", Some(tx)));
    rt.frame(0.016);
    assert!(rt.state.global_search_open);
    assert!(!rt.state.drawer_open);
    assert!(rt.state.drawer_tabs.iter().all(|t| *t != DrawerTab::Search));
    assert!(rect(&rt, "global-search-modal").is_some());
    assert!(rect(&rt, "global-search-modal-header").is_some());
    assert!(rect(&rt, "global-search-close-btn").is_some());
    assert!(rect(&rt, "search-input").is_some());
    assert!(rect(&rt, "global-search-body").is_some());
    assert!(rect(&rt, "right-drawer").is_none());
    let modal = bounds(&rt, "global-search-modal");
    assert!(modal[0] > 0. && (modal[0] * 2. + modal[2] - 1280.).abs() <= 2.);
    assert!((modal[1] * 2. + modal[3] - 800.).abs() <= 2.);

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.global_search_open);
    assert!(rect(&rt, "global-search-modal").is_none());

    // 从工作台弹窗点“搜索”，应切换成全局搜索弹窗而不是打开右侧抽屉
    click(&mut rt, "rail-home");
    click(&mut rt, "launcher-Search");
    assert!(!rt.state.launcher_open);
    assert!(rt.state.global_search_open);
    assert!(rect(&rt, "global-search-modal").is_some());
    assert!(rect(&rt, "right-drawer").is_none());
    click(&mut rt, "global-search-close-btn");
    assert!(!rt.state.global_search_open);
    assert!(rect(&rt, "global-search-modal").is_none());

    let mut narrow = state();
    narrow.open_global_search();
    let rt_narrow = runtime(narrow, 390.);
    assert!(rect(&rt_narrow, "global-search-modal").is_some());
    assert!(rect(&rt_narrow, "global-search-close-btn").is_some());
}

#[test]
fn global_search_entry_points_share_focus_and_retrigger_behavior() {
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.client = Some(client);
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.show_tab(DrawerTab::Files);
    let mut rt = runtime(s, 1280.);

    click(&mut rt, "rail-home");
    click(&mut rt, "launcher-Search");
    assert!(rt.state.global_search_open);
    assert!(rt.state.search_input.focused);
    assert!(rx.next_search().is_none(), "空关键词不应发搜索请求");
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);

    rt.update(|s, _| s.search_input = TextEdit::new("needle"));
    rt.frame(0.016);

    click(&mut rt, "rail-home");
    click(&mut rt, "launcher-Search");
    assert!(rt.state.search_input.focused);
    assert_eq!(
        rx.next_search().expect("工作台入口应重发已有搜索").query,
        "needle"
    );
    assert!(rx.next_search().is_none());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);

    rt.update(|s, tx| s.execute_command("search.global", Some(tx)));
    rt.frame(0.016);
    assert!(rt.state.search_input.focused);
    assert_eq!(
        rx.next_search().expect("命令入口应重发已有搜索").query,
        "needle"
    );
    assert!(rx.next_search().is_none());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);

    click(&mut rt, "composer-quick-plus");
    click(&mut rt, "quick-action-search");
    assert!(rt.state.global_search_open);
    assert!(rt.state.search_input.focused);
    assert_eq!(
        rx.next_search().expect("快捷菜单入口应重发已有搜索").query,
        "needle"
    );
    assert!(rx.next_search().is_none());
}

#[test]
fn settings_and_global_search_inputs_center_text_vertically() {
    // 空输入框的光标和占位文字也要在内容框里垂直居中。
    let mut s = state();
    s.open_settings(SettingsSection::Preferences);
    let rt = runtime(s, 1280.);
    let field = bounds(&rt, "settings-search-input");
    let caret = rt
        .reveal_caret("settings-search-input")
        .expect("空设置搜索框也应能取到光标位置");
    let top_gap = caret[1] - field[1];
    let bottom_gap = field[1] + field[3] - (caret[1] + caret[3]);
    assert!(
        (top_gap - bottom_gap).abs() <= 2.0,
        "空设置搜索框文字应垂直居中：field={field:?} caret={caret:?} top={top_gap:.2} bottom={bottom_gap:.2}"
    );

    let mut s = state();
    s.settings_search_input = TextEdit::new("隐私");
    s.open_settings(SettingsSection::Preferences);
    let rt = runtime(s, 1280.);
    let field = bounds(&rt, "settings-search-input");
    let caret = rt
        .reveal_caret("settings-search-input")
        .expect("设置搜索框应能取到文字光标位置");
    let top_gap = caret[1] - field[1];
    let bottom_gap = field[1] + field[3] - (caret[1] + caret[3]);
    assert!(
        (top_gap - bottom_gap).abs() <= 2.0,
        "设置搜索框文字应垂直居中：field={field:?} caret={caret:?} top={top_gap:.2} bottom={bottom_gap:.2}"
    );

    let mut s = state();
    s.search_input = TextEdit::new("workspace");
    s.open_global_search();
    let rt = runtime(s, 1280.);
    let field = bounds(&rt, "search-input");
    let caret = rt
        .reveal_caret("search-input")
        .expect("全局搜索框应能取到文字光标位置");
    let top_gap = caret[1] - field[1];
    let bottom_gap = field[1] + field[3] - (caret[1] + caret[3]);
    assert!(
        (top_gap - bottom_gap).abs() <= 2.0,
        "全局搜索框文字应垂直居中：field={field:?} caret={caret:?} top={top_gap:.2} bottom={bottom_gap:.2}"
    );
}

#[test]
fn global_search_input_accepts_keyboard_and_ime_editing() {
    let mut s = state();
    s.show_tab(DrawerTab::Files);
    let mut rt = runtime(s, 1280.);
    assert!(rt.state.drawer_open);
    click(&mut rt, "rail-home");
    click(&mut rt, "launcher-Search");
    assert!(rt.state.global_search_open);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    assert!(rt.state.drawer_open);
    click(&mut rt, "search-input");
    rt.ime(Ime::Preedit(String::new(), Some((0, 0)), Vec::new()));
    rt.frame(0.016);
    rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    rt.frame(0.016);
    rt.ime(Ime::Commit("你".into()));
    rt.frame(0.016);
    assert_eq!(rt.state.search_input.text, "你");
    for ch in ['s', 'e', 'a', 'r', 'c', 'h'] {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: rune::Mods::default(),
        });
        rt.frame(0.016);
    }
    assert_eq!(rt.state.search_input.text, "你search");
    let field = bounds(&rt, "search-input");
    let caret = rt.reveal_caret("search-input").expect("编辑后应有光标");
    let top_gap = caret[1] - field[1];
    let bottom_gap = field[1] + field[3] - (caret[1] + caret[3]);
    assert!((top_gap - bottom_gap).abs() <= 2.0);

    rt.ime(Ime::Preedit("sou".into(), Some((3, 3)), Vec::new()));
    rt.frame(0.016);
    assert!(rt.state.global_search_open);
    rt.ime(Ime::Commit("搜索".into()));
    rt.frame(0.016);
    assert_eq!(rt.state.search_input.text, "你search搜索");
}

#[test]
fn global_search_modal_renders_unicode_result_highlights() {
    let mut s = state();
    s.search_input = TextEdit::new("测试");
    s.search_results = vec![SearchMatch {
        file: "src/中文.rs".into(),
        line: 4,
        col_utf16: 3,
        text: "这是测试文本".into(),
    }];
    s.open_global_search();
    let rt = runtime(s, 1280.);
    assert!(rect(&rt, "global-search-modal").is_some());
    assert!(rect(&rt, "hit-src/中文.rs-4-3").is_some());
    assert!(rect(&rt, "global-search-body").is_some());
}

#[test]
fn global_search_modal_renders_at_all_breakpoints() {
    for (width, height) in [
        (360., 640.),
        (390., 800.),
        (640., 720.),
        (950., 800.),
        (1060., 800.),
        (1280., 800.),
        (1600., 1000.),
    ] {
        let mut s = state();
        s.show_tab(DrawerTab::Files);
        s.open_global_search();
        let mut rt = Runtime::new(s, view_desktop, (width, height), Env::new(true, 1.));
        rt.on_key = Some(on_key);
        rt.frame(0.);
        assert!(
            rect(&rt, "global-search-modal").is_some(),
            "open global search at {width}x{height}"
        );
        assert!(rect(&rt, "search-input").is_some());
    }
}

#[test]
fn command_palette_runs_global_search_as_a_single_modal() {
    let mut rt = runtime(state(), 1280.);
    rt.update(|s, tx| s.execute_command("workbench.command_palette", Some(tx)));
    rt.frame(0.016);
    rt.update(|s, _| s.palette_input = TextEdit::new("全文"));
    rt.frame(0.016);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.command_palette_open);
    assert!(rt.state.global_search_open);
    assert!(rect(&rt, "global-search-modal").is_some());
    assert!(rect(&rt, "command-palette-modal").is_none());
}

#[test]
fn command_palette_traps_focus_and_only_closes_by_its_own_dismiss_paths() {
    let mut rt = runtime(state(), 1280.);
    rt.update(|s, tx| s.execute_command("workbench.command_palette", Some(tx)));
    rt.frame(0.016);
    assert!(rt.state.command_palette_open);
    assert!(rect(&rt, "command-palette-modal").is_some());
    assert_eq!(rt.presented_focus_key(), Some("palette-input"));

    for _ in 0..6 {
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: rune::Mods::default(),
        });
        rt.frame(0.016);
        let focused = rt.presented_focus_key();
        assert!(
            focused.is_some_and(|key| key == "palette-input" || key.starts_with("palette-item-")),
            "Tab 把焦点移出了命令面板：{focused:?}"
        );
        assert!(rt.state.command_palette_open);
    }

    click_at(&mut rt, 8., 8.);
    assert!(!rt.state.command_palette_open);
    assert!(rect(&rt, "command-palette-modal").is_none());
}

#[test]
fn modal_cards_absorb_blank_clicks_while_backdrops_close() {
    let mut rt = runtime(state(), 1280.);

    click(&mut rt, "rail-home");
    let card = bounds(&rt, "launcher-modal");
    click_at(&mut rt, card[0] + card[2] / 2., card[1] + 24.);
    assert!(rt.state.launcher_open, "点工作台卡片空白处不应关闭弹窗");
    click_at(&mut rt, 12., 12.);
    assert!(!rt.state.launcher_open);

    rt.update(|s, tx| s.execute_command("search.global", Some(tx)));
    rt.frame(0.016);
    let card = bounds(&rt, "global-search-modal");
    click_at(&mut rt, card[0] + card[2] / 2., card[1] + 24.);
    assert!(
        rt.state.global_search_open,
        "点全文搜索卡片空白处不应关闭弹窗"
    );
    click_at(&mut rt, 12., 12.);
    assert!(!rt.state.global_search_open);

    rt.update(|s, _| s.open_settings(SettingsSection::Preferences));
    rt.frame(0.016);
    let card = bounds(&rt, "settings-modal");
    click_at(&mut rt, card[0] + card[2] / 2., card[1] + 24.);
    assert!(rt.state.settings_open, "点设置卡片空白处不应关闭弹窗");
    click_at(&mut rt, 12., 12.);
    assert!(!rt.state.settings_open);
}

#[test]
fn global_search_ime_escape_cancels_composition_before_closing() {
    let mut rt = runtime(state(), 1280.);
    rt.update(|s, tx| s.execute_command("search.global", Some(tx)));
    rt.frame(0.016);
    click(&mut rt, "search-input");
    rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    rt.frame(0.016);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(
        rt.state.global_search_open,
        "输入法还在组合时，第一次 Esc 只取消组合，不应关闭弹窗"
    );
}

#[test]
fn settings_and_palette_inputs_accept_real_editing_and_stay_centered() {
    let mut rt = runtime(state(), 1280.);
    rt.update(|s, _| s.open_settings(SettingsSection::Preferences));
    rt.frame(0.016);
    click(&mut rt, "settings-search-input");
    for ch in ['p', 'r', 'i', 'v'] {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: rune::Mods::default(),
        });
        rt.frame(0.016);
    }
    assert_eq!(rt.state.settings_search_input.text, "priv");
    rt.key(KeyEvent {
        key: Key::Backspace,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.settings_search_input.text, "pri");
    let field = bounds(&rt, "settings-search-input");
    let caret = rt
        .reveal_caret("settings-search-input")
        .expect("设置搜索框编辑后应有光标");
    let top_gap = caret[1] - field[1];
    let bottom_gap = field[1] + field[3] - (caret[1] + caret[3]);
    assert!(
        (top_gap - bottom_gap).abs() <= 2.0,
        "设置搜索框编辑后文字应垂直居中：field={field:?} caret={caret:?}"
    );

    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.key(KeyEvent {
        key: Key::Text("x".into()),
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.settings_search_input.text, "x");
    rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    rt.frame(0.016);
    rt.ime(Ime::Commit("你".into()));
    rt.frame(0.016);
    assert_eq!(rt.state.settings_search_input.text, "x你");

    rt.update(|s, tx| s.execute_command("workbench.command_palette", Some(tx)));
    rt.frame(0.016);
    for ch in ['a', 'b'] {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: rune::Mods::default(),
        });
        rt.frame(0.016);
    }
    rt.key(KeyEvent {
        key: Key::Backspace,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.palette_input.text, "a");
    let field = bounds(&rt, "palette-input");
    let caret = rt
        .reveal_caret("palette-input")
        .expect("命令面板输入框编辑后应有光标");
    let top_gap = caret[1] - field[1];
    let bottom_gap = field[1] + field[3] - (caret[1] + caret[3]);
    assert!(
        (top_gap - bottom_gap).abs() <= 2.0,
        "命令面板输入框编辑后文字应垂直居中：field={field:?} caret={caret:?}"
    );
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

    // 已退出的后台命令不再显示在底部或流式运行区
    rt.update(|st, _| {
        if let Some(status) = st.agent_status.as_mut() {
            for proc_info in &mut status.background_procs {
                proc_info.running = false;
                proc_info.has_exit_code = true;
                proc_info.exit_code = 0;
            }
        }
    });
    rt.frame(0.016);
    assert!(rect(&rt, "agent-bg-procs-bar").is_none());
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
    click(&mut rt, "model-role-save-btn");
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
    s.open_picker(PickerMenu::Mode, None);

    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "mode-opt-advisor").is_some());
    assert!(rect(&rt, "mode-opt-execute").is_some());
    assert!(rect(&rt, "mode-opt-full").is_some());
    click(&mut rt, "mode-opt-full");
    assert_eq!(rt.state.agent_exec_mode, "full");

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
    for _ in 0..32 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rect(&rt, "plan-approve-execute-btn").is_some());
    click(&mut rt, "plan-approve-execute-btn");
    assert_eq!(rt.state.agent_exec_mode, "execute");
    let exec_turn = rx.next_session_turn().expect("expected execute turn");
    assert_eq!(exec_turn.mode, "execute");
    assert!(exec_turn.prompt.contains("已确认的方案"));
}

#[test]
fn reasoning_effort_slash_and_model_menu_select_session_level_only() {
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.agent_presets = vec![test_preset(
        "openai",
        "OpenAI",
        "https://api.openai.com/v1",
        "gpt-4.1",
        &["gpt-4.1"],
    )];
    s.agent_connections = vec![test_conn("openai-1", "openai", "OpenAI 主力", &["gpt-4.1"])];
    s.agent_available_models = vec![harnix_protocol::AgentAvailableModelProto {
        provider: "openai-1".into(),
        provider_name: "OpenAI 主力".into(),
        id: "gpt-4.1".into(),
        display_name: "gpt-4.1".into(),
        supports_vision: true,
        supports_reasoning: true,
        context_window: 128_000,
        source: "live".into(),
        provider_kind: "openai".into(),
        supports_reasoning_effort: true,
    }];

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
    assert!(
        turn.provider_override.is_empty(),
        "自动选型发空 provider 让后端选"
    );
    assert!(turn.model_override.is_empty());

    // 推理等级现在只在模型下拉里选择，并且只改会话；再发一轮就带上新等级。
    rt.update(|st, _| st.close_picker(None));
    rt.frame(0.016);
    click(&mut rt, "agent-model-picker-btn");
    click(&mut rt, "model-effort-toggle-auto");
    assert!(rect(&rt, "model-effort-opt-auto").is_some());
    click(&mut rt, "model-effort-medium");
    assert_eq!(rt.state.selected_reasoning_effort, "medium");
    assert!(rt.state.is_auto_model(), "自动行选等级仍保持自动选型");
    rt.update(|st, _| {
        st.agent_running = false;
        st.agent_prompt_input = TextEdit::new("再来一轮");
        st.trigger_agent_run();
    });
    let turn = rx.next_session_turn().expect("second turn");
    assert_eq!(turn.reasoning_effort, "medium");

    // 设置页不再有独立思考深度；保存角色也不会写全局推理等级。
    rt.update(|st, _| st.open_settings(SettingsSection::Models));
    rt.frame(0.016);
    assert!(rect(&rt, "settings-reasoning-effort-btn").is_none());
    click(&mut rt, "model-role-save-btn");
    let mut saved = None;
    while let Some(req) = rx.next_provider_config() {
        if req.save_roles {
            saved = Some(req);
            break;
        }
    }
    assert!(
        saved
            .expect("expected save_roles")
            .reasoning_effort
            .is_empty()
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
    assert_attached_popup(
        &rt,
        "agent-prompt-box",
        "agent-at-suggestions",
        340.0,
        400.0,
    );
    let at_opt = bounds(&rt, "at-opt-mcp:docs:doc://guide");
    assert!(at_opt[2] <= bounds(&rt, "agent-at-suggestions")[2]);
    // 联想条是非模态的：点别处不会像菜单一样被遮罩接管。
    click_at(&mut rt, 640.0, 120.0);
    assert!(rect(&rt, "agent-at-suggestions").is_some());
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
    assert_attached_popup(
        &rt,
        "agent-prompt-box",
        "agent-slash-suggestions",
        340.0,
        400.0,
    );
    let slash_opt = bounds(&rt, "slash-opt-/mcp:docs:review");
    assert!(slash_opt[2] <= bounds(&rt, "agent-slash-suggestions")[2]);
    let prompt_with_sugg = bounds(&rt, "agent-prompt-box");
    click(&mut rt, "slash-opt-/mcp:docs:review");
    assert_eq!(rt.state.agent_prompt_input.text, "/mcp:docs:review ");
    rt.update(|st, _| {
        st.agent_prompt_input = TextEdit::new("");
    });
    rt.frame(0.016);
    assert!(rect(&rt, "agent-slash-suggestions").is_none());
    assert_eq!(bounds(&rt, "agent-prompt-box"), prompt_with_sugg);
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
            "turn_checkpoints":[{"message_index":0,"pre_edit_snapshot_id":"snap-0","written_files":["lib.rs"]}],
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
    assert!(rect(&rt, "rewind-files").is_some());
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
            .is_some_and(|t| t.contains("自动判断 · 第 2 步 · fs_read")),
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
    s.show_tab(DrawerTab::Files);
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
                    provider_kind: String::new(),
                    supports_reasoning_effort: false,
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
                    provider_kind: String::new(),
                    supports_reasoning_effort: false,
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
                    provider_kind: String::new(),
                    supports_reasoning_effort: false,
                    source: "live".into(),
                },
            ],
            auto_resolved_label: "deepseek/deepseek-chat".into(),
            connections: vec![
                test_conn(
                    "deepseek",
                    "deepseek",
                    "DeepSeek 主力",
                    &["deepseek-chat", "deepseek-reasoner"],
                ),
                test_conn("openai", "openai", "OpenAI 主力", &["gpt-4.1"]),
            ],
            config_notices: Vec::new(),
            config_warnings: Vec::new(),
            config_errors: Vec::new(),
            config_error: String::new(),
            ..Default::default()
        },
    ));

    let mut rt = runtime(s, 1280.);
    // 1. 打开对话底栏模型选择器，确认自动模式和跨供应商模型均可见
    click(&mut rt, "agent-model-picker-btn");
    assert!(rect(&rt, "model-picker-panel").is_some());
    assert!(rect(&rt, "model-picker-refresh").is_some());
    assert!(rect(&rt, "model-opt-auto").is_some());
    assert!(rect(&rt, "model-opt-deepseek-deepseek-chat").is_some());
    assert!(rect(&rt, "model-opt-openai-gpt-4.1").is_some());

    // 2. 搜索过滤后只保留 openai/gpt-4.1，并切换过去
    rt.update(|st, _| st.model_search_input = TextEdit::new("gpt-4"));
    rt.frame(0.016);
    assert!(rect(&rt, "model-opt-deepseek-deepseek-chat").is_none());
    assert!(rect(&rt, "model-opt-openai-gpt-4.1").is_some());
    click(&mut rt, "model-opt-openai-gpt-4.1");
    assert_eq!(rt.state.selected_connection_id, "openai");
    assert_eq!(rt.state.selected_model, "gpt-4.1");
    assert!(rect(&rt, "model-picker-panel").is_none());
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rt.state.model_search_input.text.is_empty());
    assert!(!rt.state.model_search_input.focused);

    // 3. 在设置里新增一条连接走新的连接表单，不会覆盖当前活跃对话模型。
    rt.update(|st, _| st.open_settings(SettingsSection::Providers));
    rt.frame(0.016);
    assert_eq!(
        rt.state.settings_section,
        SettingsSection::Models,
        "旧入口跳到模型页"
    );
    click(&mut rt, "model-conn-add");
    assert!(rt.state.connection_editor.is_some());
    click(&mut rt, "connection-kind-field");
    assert!(rect(&rt, "connection-kind-picker-panel").is_some());
    click(&mut rt, "connection-kind-opt-openai");
    rt.update(|st, _| {
        let ed = st.connection_editor.as_mut().unwrap();
        ed.name = TextEdit::new("备用 OpenAI");
        ed.base_url = TextEdit::new("https://backup.example/v1");
        ed.api_key = TextEdit::new("sk-backup").secure();
    });
    rt.frame(0.016);
    click(&mut rt, "connection-save-btn");
    let mut save_req = None;
    while let Some(req) = rx.next_provider_config() {
        if req.connection_save {
            save_req = Some(req);
            break;
        }
    }
    let save_req = save_req.expect("expected connection_save req");
    assert_eq!(save_req.connection_kind, "openai");
    assert_eq!(save_req.connection_display_name, "备用 OpenAI");
    assert_eq!(save_req.base_url, "https://backup.example/v1");
    assert_eq!(save_req.api_key, "sk-backup");
    assert!(!save_req.save_provider_only && !save_req.save);
    assert_eq!(rt.state.selected_connection_id, "openai");
    assert_eq!(rt.state.selected_model, "gpt-4.1");
    // 4. 在设置-模型与隐私页通过角色下拉直接选中跨供应商模型
    rt.update(|st, _| {
        st.connection_editor = None;
        st.open_settings(SettingsSection::Models);
    });
    rt.frame(0.016);
    // 设置页比视口长，先把角色区域滚进可见范围再点击。
    rt.wheel(640.0, 380.0, -500.0);
    rt.frame(0.016);
    assert!(rect(&rt, "role-bind-box-reviewer").is_none());
    click(&mut rt, "role-pick-btn-reviewer");
    let role_btn = bounds(&rt, "role-pick-btn-reviewer");
    let role_panel = bounds(&rt, "role-picker-panel-reviewer");
    assert!(
        (360.0..=400.0).contains(&role_panel[2]),
        "设置角色模型浮层宽度异常：{role_panel:?}"
    );
    assert!(
        (role_panel[0] - role_btn[0]).abs() <= 2.0,
        "设置角色模型浮层没有贴着按钮：button={role_btn:?} panel={role_panel:?}"
    );
    let below_gap = role_panel[1] - (role_btn[1] + role_btn[3]);
    let above_gap = role_btn[1] - (role_panel[1] + role_panel[3]);
    assert!(
        (below_gap - 6.0).abs() <= 2.0 || (above_gap - 6.0).abs() <= 2.0,
        "设置角色模型浮层没有紧贴按钮：button={role_btn:?} panel={role_panel:?} below={below_gap} above={above_gap}"
    );
    let option_rect = bounds(&rt, "role-model-opt-reviewer-openai-gpt-4.1");
    assert!(
        option_rect[2] <= role_panel[2] && option_rect[3] < role_panel[3],
        "设置角色模型选项没有竖排收在浮层里：option={option_rect:?} panel={role_panel:?}"
    );
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rt.state.settings_open);
    assert!(rect(&rt, "settings-modal").is_some());
    assert!(rect(&rt, "role-picker-panel-reviewer").is_none());
    click(&mut rt, "role-pick-btn-reviewer");
    click(&mut rt, "role-model-opt-reviewer-openai-gpt-4.1");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "role-picker-panel-reviewer").is_none());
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
    let inline_btn = bounds(&rt, "inline-edit-model-btn");
    let inline_panel = bounds(&rt, "inline-edit-model-picker");
    assert!(
        (320.0..=360.0).contains(&inline_panel[2]),
        "内联模型浮层宽度异常：{inline_panel:?}"
    );
    assert!(
        inline_panel[1] >= inline_btn[1] + inline_btn[3] - 1.0,
        "内联模型浮层没有在按钮下方：button={inline_btn:?} panel={inline_panel:?}"
    );
    let inline_opt = bounds(&rt, "inline-edit-model-opt-deepseek-deepseek-reasoner");
    assert!(inline_opt[2] <= inline_panel[2]);
    click(&mut rt, "inline-edit-model-opt-deepseek-deepseek-reasoner");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "inline-edit-model-picker").is_none());
    click(&mut rt, "inline-edit-run-btn");
    let ie_req = rx.next_inline_edit().expect("expected inline edit req");
    assert_eq!(ie_req.provider_override, "deepseek");
    assert_eq!(ie_req.model_override, "deepseek-reasoner");
}

#[test]
fn picker_popovers_anchor_to_triggers_and_clear_focus_when_dismissed() {
    let (client, _rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.agent_available_models = vec![
        harnix_protocol::AgentAvailableModelProto {
            provider: "deepseek".into(),
            provider_name: "DeepSeek".into(),
            id: "deepseek-chat".into(),
            display_name: "deepseek-chat".into(),
            supports_vision: false,
            supports_reasoning: false,
            context_window: 128_000,
            provider_kind: String::new(),
            supports_reasoning_effort: false,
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
            provider_kind: String::new(),
            supports_reasoning_effort: false,
            source: "live".into(),
        },
    ];
    s.agent_connections = vec![
        test_conn("deepseek", "deepseek", "DeepSeek 主力", &["deepseek-chat"]),
        test_conn("openai", "openai", "OpenAI 主力", &["gpt-4.1"]),
    ];
    s.agent_auto_resolved_label = "deepseek/deepseek-chat".into();
    let mut rt = runtime(s, 1280.);

    // 1. 角色菜单贴着触发按钮向上弹出，选项竖排且比窗口窄。
    click(&mut rt, "agent-role-cycle-btn");
    let trig = bounds(&rt, "agent-role-cycle-btn");
    let panel = bounds(&rt, "composer-picker-panel");
    assert!(
        (360.0..=400.0).contains(&panel[2]),
        "角色浮层宽度异常：{panel:?}"
    );
    assert!(
        (panel[0] - trig[0]).abs() <= 2.0,
        "角色浮层没有左对齐触发按钮：button={trig:?} panel={panel:?}"
    );
    let gap = trig[1] - (panel[1] + panel[3]);
    assert!(
        (gap - 6.0).abs() <= 2.0,
        "角色浮层没有紧贴按钮上方：button={trig:?} panel={panel:?} gap={gap}"
    );
    let first = bounds(&rt, "role-opt-designer");
    let second = bounds(&rt, "role-opt-implementer");
    assert!(
        second[1] >= first[1] + first[3] - 1.0,
        "角色选项没有竖排：first={first:?} second={second:?}"
    );
    assert!(first[2] <= panel[2]);
    assert!(
        first[3] >= 44.0,
        "角色选项应保留图标、标题和说明的富菜单高度：{first:?}"
    );

    // 2. 点外部关闭，状态清干净。
    click_at(&mut rt, 640.0, 180.0);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "composer-picker-panel").is_none());

    // 3. 执行权限三档贴着按钮向上弹出，选中后直接写入并关闭。
    click(&mut rt, "agent-mode-toggle-btn");
    let mode_trig = bounds(&rt, "agent-mode-toggle-btn");
    let mode_panel = bounds(&rt, "composer-picker-panel");
    assert!((mode_panel[0] - mode_trig[0]).abs() <= 2.0);
    assert!((mode_trig[1] - (mode_panel[1] + mode_panel[3]) - 6.0).abs() <= 2.0);
    assert!(rect(&rt, "mode-opt-advisor").is_some());
    assert!(rect(&rt, "mode-opt-execute").is_some());
    assert!(rect(&rt, "mode-opt-full").is_some());
    click(&mut rt, "mode-opt-advisor");
    assert_eq!(rt.state.agent_exec_mode, "advisor");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);

    // 4. 模型浮层贴着按钮向上弹出，打开后直接键入就能过滤。
    click(&mut rt, "agent-model-picker-btn");
    let model_trig = bounds(&rt, "agent-model-picker-btn");
    let model_panel = bounds(&rt, "model-picker-panel");
    assert!(
        (380.0..=420.0).contains(&model_panel[2]),
        "模型浮层宽度异常：{model_panel:?}"
    );
    assert!(
        (model_panel[0] - model_trig[0]).abs() <= 2.0,
        "模型浮层没有左对齐触发按钮：button={model_trig:?} panel={model_panel:?}"
    );
    assert!(
        model_panel[1] + model_panel[3] <= model_trig[1],
        "模型浮层没有在按钮上方：button={model_trig:?} panel={model_panel:?}"
    );
    rt.key(KeyEvent {
        key: Key::Text("gpt".into()),
        mods: Default::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.model_search_input.text, "gpt");
    assert!(rect(&rt, "model-opt-openai-gpt-4.1").is_some());
    assert!(rect(&rt, "model-opt-deepseek-deepseek-chat").is_none());

    // 5. Esc 关闭并清掉搜索框焦点和内容，再打开点外部同样清干净。
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "model-picker-panel").is_none());
    assert!(rt.state.model_search_input.text.is_empty());
    assert!(!rt.state.model_search_input.focused);

    click(&mut rt, "agent-model-picker-btn");
    assert!(rt.state.model_search_input.focused);
    click_at(&mut rt, 640.0, 180.0);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "model-picker-panel").is_none());
    assert!(rt.state.model_search_input.text.is_empty());
    assert!(!rt.state.model_search_input.focused);
}

#[test]
fn composer_plus_opens_anchored_context_menu_instead_of_launcher_tab() {
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.drawer_tab = DrawerTab::Files;
    let mut rt = runtime(s, 1280.);

    click(&mut rt, "composer-quick-plus");
    assert_eq!(rt.state.picker_menu, PickerMenu::QuickActions);
    assert_eq!(
        rt.state.drawer_tab,
        DrawerTab::Files,
        "点击 + 不应直接切到右侧快捷入口 tab"
    );
    assert_attached_popup(
        &rt,
        "composer-quick-plus",
        "composer-quick-actions-panel",
        230.0,
        270.0,
    );
    let trig = bounds(&rt, "composer-quick-plus");
    let panel = bounds(&rt, "composer-quick-actions-panel");
    assert!(
        panel[1] + panel[3] <= trig[1] + 1.0,
        "添加上下文菜单应在 + 按钮上方：button={trig:?} panel={panel:?}"
    );
    let first = bounds(&rt, "quick-action-mentions");
    let second = bounds(&rt, "quick-action-slash");
    assert!(
        second[1] >= first[1] + first[3] - 1.0,
        "菜单项应竖排：first={first:?} second={second:?}"
    );
    for key in [
        "quick-action-mentions",
        "quick-action-slash",
        "quick-action-files",
        "quick-action-review",
        "quick-action-search",
        "quick-action-more",
    ] {
        assert!(rect(&rt, key).is_some(), "添加上下文菜单缺少 {key}");
    }

    click_at(&mut rt, 20.0, 20.0);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);
    assert!(rect(&rt, "composer-quick-actions-panel").is_none());

    click(&mut rt, "composer-quick-plus");
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);

    click(&mut rt, "composer-quick-plus");
    click(&mut rt, "quick-action-mentions");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert_eq!(rt.state.agent_prompt_input.text, "@");
    assert!(rt.state.agent_prompt_input.focused);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Files);

    // 已有草稿时点快捷命令：不继续往草稿里塞 `/`，只聚焦输入框并提示。
    click(&mut rt, "composer-quick-plus");
    click(&mut rt, "quick-action-slash");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert_eq!(rt.state.agent_prompt_input.text, "@");
    assert!(rt.state.agent_prompt_input.focused);
    assert!(
        rt.state.status_notice.contains("清空"),
        "非空草稿应提示先清空：{}",
        rt.state.status_notice
    );
    assert!(rect(&rt, "agent-slash-suggestions").is_none());

    // 空草稿时点快捷命令：插入 `/` 并弹出命令列表。
    rt.update(|s, _| s.agent_prompt_input = TextEdit::new(""));
    rt.frame(0.016);
    click(&mut rt, "composer-quick-plus");
    click(&mut rt, "quick-action-slash");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert_eq!(rt.state.agent_prompt_input.text, "/");
    assert!(rt.state.agent_prompt_input.focused);
    assert!(rect(&rt, "agent-slash-suggestions").is_some());
    rt.update(|s, _| s.agent_prompt_input = TextEdit::new(""));
    rt.frame(0.016);

    click(&mut rt, "composer-quick-plus");
    click(&mut rt, "quick-action-review");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Review);

    click(&mut rt, "composer-quick-plus");
    click(&mut rt, "quick-action-search");
    assert!(rt.state.global_search_open);
    assert!(
        rt.state.search_input.focused,
        "快捷菜单打开全文搜索后焦点应直接落在搜索框"
    );
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Review);
    assert!(rect(&rt, "global-search-modal").is_some());
    assert!(rect(&rt, "composer-quick-actions-panel").is_none());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.global_search_open);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Review);

    click(&mut rt, "composer-quick-plus");
    click(&mut rt, "quick-action-more");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rt.state.launcher_open);
    assert!(rect(&rt, "launcher-modal").is_some());
    assert_eq!(
        rt.state.drawer_tab,
        DrawerTab::Review,
        "从快捷菜单打开工作台弹窗不应改动背后的抽屉标签"
    );
}

#[test]
fn command_palette_shortcut_closes_open_picker_menu() {
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    let mut rt = runtime(s, 1280.);

    click(&mut rt, "composer-quick-plus");
    assert_eq!(rt.state.picker_menu, PickerMenu::QuickActions);
    assert!(rect(&rt, "composer-quick-actions-panel").is_some());

    rt.key(KeyEvent {
        key: Key::Command('k'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.frame(0.016);
    assert!(rt.state.command_palette_open);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "composer-quick-actions-panel").is_none());

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.command_palette_open);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(
        rect(&rt, "composer-quick-actions-panel").is_none(),
        "关闭命令面板后旧 picker 浮层不应重新出现"
    );
}

#[test]
fn settings_pills_open_anchored_menus_with_full_options() {
    let mut s = state();
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    let mut rt = Runtime::new(s, view_desktop, (1280., 1600.), Env::new(true, 1.));
    rt.on_key = Some(on_key);
    rt.frame(0.0);
    rt.update(|st, _| st.open_settings(SettingsSection::Preferences));
    rt.frame(0.016);

    // 0. 设置里的下拉浮层点外面只关自己不关设置弹窗。
    click(&mut rt, "settings-exec-mode-pill");
    assert!(rect(&rt, "settings-exec-mode-picker-panel").is_some());
    click_at(&mut rt, 20.0, 20.0);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rt.state.settings_open);
    assert!(rect(&rt, "settings-modal").is_some());
    assert!(rect(&rt, "settings-exec-mode-picker-panel").is_none());

    // 1. 默认执行权限：三档都在，选中后写回并收起。
    click(&mut rt, "settings-exec-mode-pill");
    assert_attached_popup(
        &rt,
        "settings-exec-mode-pill",
        "settings-exec-mode-picker-panel",
        320.0,
        360.0,
    );
    assert!(rect(&rt, "settings-exec-mode-opt-advisor").is_some());
    assert!(rect(&rt, "settings-exec-mode-opt-execute").is_some());
    assert!(rect(&rt, "settings-exec-mode-opt-full").is_some());
    click(&mut rt, "settings-exec-mode-opt-full");
    assert_eq!(rt.state.agent_exec_mode, "full");
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "settings-exec-mode-picker-panel").is_none());

    // 2. 默认助手角色：与输入框角色菜单共用同一份顺序和选项。
    let expected_roles = rt.state.agent_role_names();
    click(&mut rt, "settings-role-pill");
    assert_attached_popup(
        &rt,
        "settings-role-pill",
        "settings-role-picker-panel",
        360.0,
        400.0,
    );
    for role in &expected_roles {
        assert!(
            rect(&rt, &format!("settings-role-opt-{role}")).is_some(),
            "设置角色菜单缺少 {role}"
        );
    }
    let target = if rt.state.agent_role == "designer" {
        "implementer"
    } else {
        "designer"
    };
    click(&mut rt, &format!("settings-role-opt-{target}"));
    assert_eq!(rt.state.agent_role, target);
    assert!(rect(&rt, "settings-role-picker-panel").is_none());

    // 3. 界面语言：选择 English 后立即生效，再切回中文。
    rt.update(|st, _| st.settings_section = SettingsSection::Appearance);
    rt.frame(0.016);
    click(&mut rt, "settings-locale-pill");
    assert_attached_popup(
        &rt,
        "settings-locale-pill",
        "settings-locale-picker-panel",
        320.0,
        360.0,
    );
    assert!(rect(&rt, "settings-locale-opt-zh").is_some());
    assert!(rect(&rt, "settings-locale-opt-en").is_some());
    click(&mut rt, "settings-locale-opt-en");
    assert_eq!(rt.state.locale, Locale::EnUs);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    click(&mut rt, "settings-locale-pill");
    click(&mut rt, "settings-locale-opt-zh");
    assert_eq!(rt.state.locale, Locale::ZhCn);

    // 4. 模型页的供应商类型菜单同样贴着表单控件展开；换分区后不残留。
    rt.update(|st, _| {
        st.settings_section = SettingsSection::Models;
        st.agent_presets = vec![test_preset(
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            "gpt-4.1",
            &["gpt-4.1"],
        )];
        st.begin_new_connection();
    });
    rt.frame(0.016);
    click(&mut rt, "connection-kind-field");
    assert!(rect(&rt, "connection-kind-picker-panel").is_some());
    assert_attached_popup(
        &rt,
        "connection-kind-field",
        "connection-kind-picker-panel",
        320.0,
        360.0,
    );
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "connection-kind-picker-panel").is_none());
    assert!(rt.state.settings_open);
}
#[test]
fn compact_composer_does_not_float_hidden_model_picker_at_origin() {
    let (client, _rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.open_picker(PickerMenu::Model, None);
    let rt = runtime(s, 420.);
    assert!(rect(&rt, "agent-model-picker-btn").is_none());
    assert!(rect(&rt, "model-picker-panel").is_none());
}

#[test]
fn inline_model_popup_closes_with_card_or_hidden_editor() {
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().canonicalize().unwrap();
    let file = ws.join("main.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();
    let (client, _rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.workspace_root = ws;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.open_file(&file);
    let mut rt = runtime(s, 1280.);
    rt.update(|st, tx| st.execute_command("agent.inline_edit", Some(tx)));
    rt.frame(0.016);
    click(&mut rt, "inline-edit-model-btn");
    assert!(rect(&rt, "inline-edit-model-picker").is_some());
    rt.update(|st, _| st.cancel_inline_edit(None));
    rt.frame(0.016);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "inline-edit-model-picker").is_none());

    rt.update(|st, tx| st.execute_command("agent.inline_edit", Some(tx)));
    rt.frame(0.016);
    click(&mut rt, "inline-edit-model-btn");
    assert!(rect(&rt, "inline-edit-model-picker").is_some());
    rt.update(|st, _| {
        st.show_tab(DrawerTab::Review);
    });
    rt.frame(0.016);
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    assert!(rect(&rt, "inline-edit-model-picker").is_none());
    rt.update(|st, _| {
        st.show_tab(DrawerTab::Files);
    });
    rt.frame(0.016);
    assert!(rect(&rt, "inline-edit-model-picker").is_none());

    click(&mut rt, "inline-edit-model-btn");
    assert!(rect(&rt, "inline-edit-model-picker").is_some());
    rt.update(|st, _| st.drawer_tab = DrawerTab::Review);
    rt.frame(0.016);
    assert!(
        rect(&rt, "inline-edit-model-picker").is_none(),
        "按钮不在树上时浮层不能挂到左上角"
    );
}

#[test]
fn model_picker_fits_short_window_and_scrolls_long_list() {
    let (client, _rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    let mut s = state();
    s.center_mode = CenterMode::Agent;
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.client = Some(client);
    s.agent_connections = vec![test_conn("openai", "openai", "OpenAI 主力", &[])];
    s.agent_available_models = (0..30)
        .map(|i| harnix_protocol::AgentAvailableModelProto {
            provider: "openai".into(),
            provider_name: "OpenAI 主力".into(),
            id: format!("gpt-model-{i:02}"),
            display_name: format!("gpt-model-{i:02}"),
            supports_vision: false,
            supports_reasoning: false,
            context_window: 128_000,
            provider_kind: String::new(),
            supports_reasoning_effort: false,
            source: "live".into(),
        })
        .collect();
    let mut rt = Runtime::new(s, view_desktop, (1280., 420.), Env::new(true, 1.));
    rt.on_key = Some(on_key);
    rt.frame(0.0);
    click(&mut rt, "agent-model-picker-btn");
    let trig = bounds(&rt, "agent-model-picker-btn");
    let panel = bounds(&rt, "model-picker-panel");
    assert!(
        panel[1] >= 8.0 && panel[1] + panel[3] <= trig[1],
        "矮窗口下模型浮层越界：button={trig:?} panel={panel:?}"
    );
    assert!(panel[3] < 340.0, "浮层没有按可用高度收缩：{panel:?}");
    assert!(rect(&rt, "model-picker-search").is_some());
    assert!(rect(&rt, "model-opt-openai-gpt-model-00").is_some());
}

#[test]
fn fallback_catalog_skips_unconfigured_default_address_connection() {
    let mut s = state();
    s.agent_available_models.clear();
    s.agent_presets = vec![test_preset(
        "openai",
        "OpenAI",
        "https://api.openai.com/v1",
        "gpt-4.1",
        &["gpt-4.1"],
    )];
    let mut conn = test_conn("openai", "openai", "OpenAI", &[]);
    conn.has_credential = false;
    conn.credential_source = "none".into();
    conn.models_fetched_live = false;
    conn.base_url = "https://api.openai.com/v1".into();
    conn.default_base_url = "https://api.openai.com/v1".into();
    s.agent_connections = vec![conn];
    assert!(
        s.catalog_models().is_empty(),
        "未配密钥且使用默认地址的非本机连接不应进入回退目录"
    );
    s.agent_connections[0].base_url = "https://proxy.example/v1".into();
    assert_eq!(s.catalog_models().len(), 1);
}

#[test]
fn normalized_url_matches_backend_path_case_rules() {
    let normalize = super::model_settings::normalized_url;
    assert_eq!(
        normalize("HTTPS://API.Example/v1/"),
        normalize("https://api.example/v1")
    );
    assert_ne!(
        normalize("https://api.example/v1"),
        normalize("https://api.example/V1")
    );
}

#[test]
fn agent_preview_groups_readonly_tools_surfaces_errors_and_toggles_plan_and_files() {
    let mut s = state();
    s.agent_active_session_id = "s-preview".into();
    s.agent_timeline.push(AgentTimelineEntry {
        role_tag: "implementer".into(),
        body: "已完成排查并定位失败原因。".into(),
        reasoning: "先读两个文件，再跑一次测试。".into(),
        meta: String::new(),
        tool_cards: vec![
            AgentToolCard {
                title: "fs_read src/a.rs · 完成".into(),
                detail: "fs_read src/a.rs\nseatbelt 完成\n\nfn a() {}".into(),
                expanded: false,
            },
            AgentToolCard {
                title: "fs_search needle · 完成".into(),
                detail: "fs_search needle\nseatbelt 完成\n\nsrc/a.rs:1".into(),
                expanded: false,
            },
            AgentToolCard {
                title: "独立代码审查 · 完成".into(),
                detail: "subagent_review\n\n审查通过".into(),
                expanded: false,
            },
            AgentToolCard {
                title: "cargo test · exit 101".into(),
                detail: "cargo test\nseatbelt exit 101\n\ntest failed".into(),
                expanded: false,
            },
        ],
        modified_files: vec![
            "src/a.rs".into(),
            "src/b.rs".into(),
            "src/c.rs".into(),
            "src/d.rs".into(),
            "src/e.rs".into(),
        ],
        verification_status: "verified".into(),
        last_verification_command: "cargo test".into(),
        ..Default::default()
    });
    s.agent_plan = vec![
        AgentPlanStep {
            id: "1".into(),
            title: "梳理入口".into(),
            status: "completed".into(),
            note: String::new(),
        },
        AgentPlanStep {
            id: "2".into(),
            title: "改造预览区".into(),
            status: "in_progress".into(),
            note: String::new(),
        },
    ];
    // 仅有 1 个当前会话任务时，顶部并行任务条不占空间
    s.active_tasks = vec![harnix_protocol::AgentActiveTaskProto {
        task_id: "t-only".into(),
        session_id: "s-preview".into(),
        title: "当前任务".into(),
        mode: "execute".into(),
        role: "implementer".into(),
        status: "running".into(),
        current_step: 1,
        active_tool: "fs_read".into(),
        started_ms: 100,
    }];

    let mut rt = runtime(s, 1280.);
    // 1. 单任务隐藏并行条
    assert!(rect(&rt, "agent-parallel-tasks-bar").is_none());

    // 2. 过程块默认折叠，但失败工具直接露出不隐藏
    assert!(rect(&rt, "turn-activity-0").is_some());
    assert!(rect(&rt, "agent-explore-0-0").is_none());
    assert!(rect(&rt, "agent-tool-0-3").is_some());

    // 3. 展开过程块：连续只读工具合并成探索组，子代理与命令独立成行
    click(&mut rt, "turn-activity-0");
    assert!(rect(&rt, "agent-explore-0-0").is_some());
    assert!(rect(&rt, "agent-tool-0-0").is_none());
    assert!(rect(&rt, "agent-tool-0-2").is_some());
    click(&mut rt, "agent-explore-0-0");
    assert!(rect(&rt, "agent-tool-0-0").is_some());
    assert!(rect(&rt, "agent-tool-0-1").is_some());

    // 4. 任务计划吸顶条：进行中默认展开，点击可收起
    assert!(rect(&rt, "agent-plan-card").is_some());
    assert!(rect(&rt, "agent-plan-step-0").is_some());
    click(&mut rt, "agent-plan-toggle");
    assert!(rect(&rt, "agent-plan-step-0").is_none());

    // 5. 改动文件超 3 个时可展开查看全部
    assert!(rect(&rt, "turn-file-0-2").is_some());
    assert!(rect(&rt, "turn-file-0-3").is_none());
    click(&mut rt, "turn-files-more-0");
    assert!(rect(&rt, "turn-file-0-3").is_some());
    assert!(rect(&rt, "turn-file-0-4").is_some());
}

#[test]
fn streaming_subagent_card_tracks_live_progress_and_completion() {
    use serde_json::json;
    let mut s = state();
    s.agent_running = true;
    s.agent_active_task_id = "task-sub".into();
    s.agent_current_step = 51;
    s.agent_active_tool_label = "调用工具 proc_poll".into();
    s.agent_streaming_reasoning = "正在核对最新编译输出…".into();
    s.agent_streaming_text = "正在等待编译完成…".into();
    s.agent_pending_tool_cards = vec![
        AgentToolCard {
            title: "proc_poll bg-1 · 完成".into(),
            detail: "proc_poll bg-1\n\nrunning".into(),
            expanded: false,
        },
        AgentToolCard {
            title: "proc_poll bg-1 · 完成".into(),
            detail: "proc_poll bg-1\n\nrunning".into(),
            expanded: false,
        },
    ];
    s.handle_client_event(ClientEvent::AgentStream(
        harnix_protocol::AgentStreamEvent {
            task_id: "task-sub".into(),
            kind: "subagent_started".into(),
            delta: "启动隔离工作树子任务".into(),
            detail_json: json!({
                "subagent_id": "sub-wt-1",
                "kind": "worktree",
                "goal": "重构配置解析",
                "scope": "crates/harnix-agent",
                "model": "deepseek/deepseek-chat",
            })
            .to_string(),
            ..Default::default()
        },
    ));
    s.handle_client_event(ClientEvent::AgentStream(
        harnix_protocol::AgentStreamEvent {
            task_id: "task-sub".into(),
            kind: "subagent_progress".into(),
            delta: "第 2 步 · fs_read, fs_search".into(),
            detail_json: json!({
                "subagent_id": "sub-wt-1",
                "kind": "worktree",
                "step": 2,
                "tool_calls": 3,
                "active_tool": "fs_read, fs_search",
                "input_tokens": 1800,
                "output_tokens": 420,
                "elapsed_ms": 2400,
            })
            .to_string(),
            ..Default::default()
        },
    ));

    let mut rt = runtime(s, 1280.);
    // 1. 对齐原型 v4：去掉每轮重复 Harnix 头像头；顺着时间线「工具步骤 → Markdown 正文 → 沉底思考区 → 沉底状态行」
    assert!(rect(&rt, "agent-streaming-speaker").is_none());
    assert!(rect(&rt, "stream-activity-toggle").is_some());
    assert!(rect(&rt, "ag-md-stream-p-0").is_some());
    assert!(rect(&rt, "stream-poll-0").is_some());
    let tools_rect = bounds(&rt, "agent-streaming-tools");
    let thinking_rect = bounds(&rt, "agent-streaming-thinking");
    let md_rect = bounds(&rt, "ag-md-stream-p-0");
    let status_rect = bounds(&rt, "agent-live-status-row");
    assert!(
        md_rect[1] > tools_rect[1]
            && thinking_rect[1] > md_rect[1]
            && status_rect[1] > thinking_rect[1],
        "应保持「工具步骤 → Markdown 正文 → 沉底滚动思考 → 沉底状态行」顺序：tools={tools_rect:?} md={md_rect:?} thinking={thinking_rect:?} status={status_rect:?}"
    );
    click(&mut rt, "stream-activity-toggle");
    assert!(rect(&rt, "agent-streaming-tools").is_none());
    click(&mut rt, "stream-activity-toggle");
    assert!(rect(&rt, "agent-streaming-tools").is_some());

    // 2. 右上角独立悬浮任务窗默认贴边显示，点击顶栏胶囊可隐藏与重新显示
    assert!(rect(&rt, "subagent-dock-toggle").is_some());
    assert!(rect(&rt, "subagent-corner-dock").is_some());
    assert!(rect(&rt, "subagent-dock-list").is_some());
    click(&mut rt, "subagent-dock-toggle");
    assert!(rect(&rt, "subagent-corner-dock").is_none());
    click(&mut rt, "subagent-dock-toggle");
    assert!(rect(&rt, "subagent-corner-dock").is_some());

    // 3. 点击悬浮窗里的子任务条目，直接打开右侧工作抽屉详情，并自动收起右上角悬浮窗避免遮挡
    assert!(rect(&rt, "subagent-dock-item-sub-wt-1").is_some());
    click(&mut rt, "subagent-dock-item-sub-wt-1");
    assert_eq!(rt.state.drawer_tab, DrawerTab::Subagents);
    assert!(rt.state.drawer_open);
    assert!(rect(&rt, "subagent-corner-dock").is_none());
    assert!(rect(&rt, "subagent-drawer-detail-sub-wt-1").is_some());
    assert!(rect(&rt, "subagent-live-sub-wt-1").is_some());
    assert!(rect(&rt, "subagent-meta-sub-wt-1").is_some());

    // 4. 子任务完成后，同会话刷新历史不会清掉子任务，右侧详情实时展示结论与审阅入口
    rt.update(|st, _| {
        st.agent_active_session_id = "sess-sub-keep".into();
        st.handle_client_event(ClientEvent::AgentStream(
            harnix_protocol::AgentStreamEvent {
                task_id: "task-sub".into(),
                kind: "subagent_completed".into(),
                delta: "隔离工作树子任务结束（2 个待审补丁）".into(),
                detail_json: json!({
                    "subagent_id": "sub-wt-1",
                    "kind": "worktree",
                    "status": "completed",
                    "steps": 3,
                    "tool_calls": 5,
                    "staged_patches": 2,
                    "input_tokens": 2400,
                    "output_tokens": 600,
                    "elapsed_ms": 4800,
                    "summary": "已完成配置解析重构并通过单元测试。",
                })
                .to_string(),
                ..Default::default()
            },
        ));
        st.apply_loaded_session_json(
            &json!({
                "session_id": "sess-sub-keep",
                "status": "completed",
                "messages": []
            })
            .to_string(),
        );
    });
    rt.frame(0.016);
    assert!(rect(&rt, "subagent-dock-toggle").is_some());
    assert!(rect(&rt, "subagent-summary-sub-wt-1").is_some());
    assert!(rect(&rt, "subagent-review-sub-wt-1").is_some());
}

#[test]
fn tool_detail_shows_inline_diff_actions_and_failed_command_tail_and_terminal_fill() {
    let mut s = state();
    let long_err = (1..=25)
        .map(|n| format!("line-{n}: compiler error"))
        .collect::<Vec<_>>()
        .join("\n");
    s.agent_timeline.push(AgentTimelineEntry {
        role_tag: "implementer".into(),
        body: "测试失败且存在待审改动。".into(),
        tool_cards: vec![
            AgentToolCard {
                title: "fs_edit src/lib.rs · 待审批".into(),
                detail: "fs_edit src/lib.rs\nseatbelt 待审批\n\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-let old = 1;\n+let new = 2;".into(),
                expanded: false,
            },
            AgentToolCard {
                title: "cargo test -p demo · exit 101".into(),
                detail: format!("cargo test -p demo\nseatbelt exit 101\n\n{long_err}"),
                expanded: false,
            },
        ],
        ..Default::default()
    });

    let mut rt = runtime(s, 1280.);
    // 1. 失败命令未展开时自动露出尾部最多 15 行报错与填入终端按钮
    assert!(rect(&rt, "agent-tool-tail-0-1").is_some());
    assert!(rect(&rt, "agent-tool-0-1-rerun").is_some());
    assert!(rect(&rt, "agent-tool-0-1-copy").is_some());
    click(&mut rt, "agent-tool-0-1-rerun");
    assert_eq!(rt.state.terminal.input.text, "cargo test -p demo");
    assert_eq!(rt.state.drawer_tab, DrawerTab::Terminal);

    // 2. 待审批编辑卡展开后显示彩色内联 Diff 与「去审阅」快捷按钮
    click(&mut rt, "agent-tool-0-0");
    assert!(rect(&rt, "agent-tool-detail-0-0").is_some());
    assert!(rect(&rt, "agent-tool-0-0-review").is_some());
    assert!(rect(&rt, "agent-tool-0-0-copy").is_some());
}

#[test]
fn long_history_paginates_and_grant_wait_is_not_shown_as_exit_126_failure() {
    use serde_json::json;
    let record = json!({
        "tool_name": "proc_exec",
        "arguments": {"program": "bash", "args": ["-lc", "wc -l README.md"]},
        "output": "命令暂停等待授权 [grant_req_id=grantreq-1]: 命令不在白名单内",
        "is_error": true,
        "exit_code": 126
    });
    let card = AgentToolCard::from_record(&record, "fallback", "");
    assert!(card.title.ends_with(" · 等待允许"), "{}", card.title);
    assert!(!card.title.contains("exit 126"), "{}", card.title);
    assert!(!card.detail.contains("grant_req_id"), "{}", card.detail);

    let mut s = state();
    for i in 0..24 {
        s.agent_timeline.push(AgentTimelineEntry {
            role_tag: if i % 2 == 0 { "user" } else { "implementer" }.into(),
            body: format!("message {i}"),
            ..Default::default()
        });
    }
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "timeline-load-earlier").is_some());
    assert!(rect(&rt, "agent-msg-0").is_none());
    assert!(rect(&rt, "agent-msg-23").is_some());

    rt.update(|st, _| {
        st.timeline_visible_limit = st.timeline_visible_limit.saturating_add(16);
    });
    rt.frame(0.016);
    assert!(rect(&rt, "agent-msg-0").is_some());
    assert!(rect(&rt, "timeline-load-earlier").is_none());
}

#[test]
fn loaded_session_merges_same_turn_assistant_steps_and_lease_opens_rich_popover() {
    use serde_json::json;
    let mut s = state();
    s.snapshot.connected = true;
    s.snapshot.sftp_only = false;
    s.apply_loaded_session_json(
        &json!({
            "session_id": "sess-merge",
            "status": "completed",
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "分析代码"}]},
                {"role": "assistant", "content": [{"type": "reasoning", "text": "第一步思考"}]},
                {"role": "tool", "content": [{"type": "tool_result", "tool_call_id": "c1", "content": "ok"}]},
                {"role": "assistant", "content": [{"type": "reasoning", "text": "第二步思考"}]},
                {"role": "tool", "content": [{"type": "tool_result", "tool_call_id": "c2", "content": "ok"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "最终结论。"}]}
            ],
            "tool_records": [
                {"call_id": "c1", "tool_name": "fs_read", "arguments": {"path": "src/a.rs"}, "output": "ok", "is_error": false},
                {"call_id": "c2", "tool_name": "fs_read", "arguments": {"path": "src/b.rs"}, "output": "ok", "is_error": false}
            ]
        })
        .to_string(),
    );
    // 1 条 user + 1 条合并后的 assistant，绝不裂成 3 条空 Harnix
    assert_eq!(s.agent_timeline.len(), 2);
    assert_eq!(s.agent_timeline[1].tool_cards.len(), 2);
    assert_eq!(s.agent_timeline[1].body, "最终结论。");
    assert!(s.agent_timeline[1].reasoning.contains("第一步思考"));
    assert!(s.agent_timeline[1].reasoning.contains("第二步思考"));

    // 单窗口可写态输入区不再展示冗余的「可写 ▾」，低频控制权切换收纳在右上角悬浮窗「环境信息」内
    let mut rt = runtime(s, 1280.);
    assert!(rect(&rt, "composer-lease-pill").is_none());
    assert!(rect(&rt, "composer-readonly-strip").is_none());
    click(&mut rt, "subagent-dock-toggle");
    click(&mut rt, "corner-sec-env");
    assert!(rect(&rt, "corner-env-toggle-access").is_some());
}

#[test]
fn custom_frameless_titlebar_menubar_and_no_redundant_chrome() {
    let mut s = state();
    s.snapshot.connected = true;
    let mut rt = runtime(s, 1280.);

    // 1. 自定义无边框顶栏 + 4 项自定义菜单栏（取代系统菜单栏）
    assert!(rect(&rt, "custom-titlebar").is_some());
    for key in [
        "top-menu-file",
        "top-menu-edit",
        "top-menu-view",
        "top-menu-help",
    ] {
        assert!(rect(&rt, key).is_some(), "缺少自定义菜单项 {key}");
    }

    // 2. 去掉了左上角 Harnix 品牌字样和右上角「抽屉」文字
    let all_texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(
        !all_texts.iter().any(|t| t == "Harnix"),
        "左侧栏顶栏不应再显示冗余 Harnix 文字：{all_texts:?}"
    );
    assert!(
        !all_texts
            .iter()
            .any(|t| t == "抽屉" || t == "展开抽屉" || t == "收起抽屉"),
        "右上角抽屉按钮应为纯图标，不应再显示抽屉文字：{all_texts:?}"
    );

    // 3. 点击「视图」自定义菜单可切换主题与侧边栏，且不留残留菜单
    click(&mut rt, "top-menu-view");
    assert!(rect(&rt, "top-menu-view-panel").is_some());
    assert_eq!(rt.state.theme_kind, ThemeKind::Dark);
    click(&mut rt, "menu-act-toggle-theme");
    assert_eq!(rt.state.theme_kind, ThemeKind::Light);
    assert!(rect(&rt, "top-menu-view-panel").is_none());

    // 4. 点击「帮助」自定义菜单打开快捷键弹窗，并验证 F1 快捷键与 /mode full
    click(&mut rt, "top-menu-help");
    assert!(rect(&rt, "top-menu-help-panel").is_some());
    click(&mut rt, "menu-act-shortcuts");
    assert!(matches!(rt.state.dialog, Some(conversation::Dialog::Help)));
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(rt.state.dialog.is_none());
    rt.key(KeyEvent {
        key: Key::Function(1),
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(matches!(rt.state.dialog, Some(conversation::Dialog::Help)));
    rt.key(KeyEvent {
        key: Key::Function(1),
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(rt.state.dialog.is_none());

    rt.update(|st, _| {
        assert!(st.try_handle_slash_command("/mode full"));
    });
    assert_eq!(rt.state.agent_exec_mode, "full");

    // 5. 待审补丁与待允许命令同时存在时，两者都应渲染，不互相遮蔽；多轮消息显示可点跳转轨道
    rt.update(|st, _| {
        st.agent_active_task_id = "task-both".into();
        st.agent_timeline.push(AgentTimelineEntry {
            role_tag: "user".into(),
            body: "第一轮问题".into(),
            ..Default::default()
        });
        st.agent_timeline.push(AgentTimelineEntry {
            role_tag: "implementer".into(),
            body: "第一轮回答".into(),
            ..Default::default()
        });
        st.agent_timeline.push(AgentTimelineEntry {
            role_tag: "user".into(),
            body: "第二轮问题".into(),
            ..Default::default()
        });
        st.agent_status = Some(AgentStatusResp {
            pending_patches: vec![harnix_protocol::AgentPendingPatch {
                patch_id: "p-coexist".into(),
                task_id: "task-both".into(),
                rel_path: "src/lib.rs".into(),
                summary: "edit".into(),
                unified_diff: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n".into(),
                status: "pending".into(),
                ..Default::default()
            }],
            pending_grants: vec![harnix_protocol::AgentPendingGrant {
                request_id: "g-coexist".into(),
                task_id: "task-both".into(),
                profile: "test_scratch".into(),
                reason: "run shell check".into(),
                command_preview: "bash -lc echo ok".into(),
                approval_token: "tok".into(),
                status: "pending".into(),
            }],
            ..Default::default()
        });
    });
    rt.frame(0.016);
    assert!(rect(&rt, "agent-grant-strip").is_some());
    assert!(rect(&rt, "strip-grant-approve-btn").is_some());
    assert!(rect(&rt, "turn-jump-rail").is_some());
    click(&mut rt, "turn-jump-dot-0");

    // 6. 窄窗下（stage < 700）点顶栏任务面板胶囊直接打开右侧子任务抽屉，不出现无响应死点击
    let mut narrow = runtime(state(), 660.);
    click(&mut narrow, "subagent-dock-toggle");
    assert!(narrow.state.drawer_open);
    assert_eq!(narrow.state.drawer_tab, DrawerTab::Subagents);

    // 7. Escape 关闭右上角悬浮任务窗，且不抢占弹窗的 Escape
    rt.update(|st, _| {
        st.drawer_open = false;
        st.subagent_dock_open = true;
    });
    rt.frame(0.016);
    assert!(rect(&rt, "subagent-corner-dock").is_some());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.subagent_dock_open);
    assert!(rect(&rt, "subagent-corner-dock").is_none());

    // 8. 顶栏可用宽度需扣除 Windows/macOS 系统按钮占位（chrome_insets），防止窄窗下顶栏重叠
    let mut layout = WorkbenchLayout {
        width: 740.,
        height: 800.,
        ..WorkbenchLayout::default()
    };
    layout.chrome_insets.trailing = 138.;
    assert!((layout.titlebar_usable_width() - 602.).abs() < 0.1);

    // 9. 右侧抽屉开启且此前悬浮窗为展开态时，从「视图」菜单点切换悬浮窗应直接收起抽屉并呼出悬浮窗
    rt.update(|st, _| {
        st.subagent_dock_open = true;
        st.drawer_open = true;
    });
    rt.frame(0.016);
    assert!(rect(&rt, "subagent-corner-dock").is_none());
    click(&mut rt, "top-menu-view");
    click(&mut rt, "menu-act-toggle-float");
    assert!(!rt.state.drawer_open);
    assert!(rt.state.subagent_dock_open);
    assert!(rect(&rt, "subagent-corner-dock").is_some());
}

#[test]
fn ide_live_context_captures_selection_dirty_buffer_diagnostics_and_terminal() {
    let mut s = state();
    let file_path = s.workspace_root.join("src/demo.rs");
    std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
    std::fs::write(&file_path, "fn main() {\n    let x = 1;\n}\n").unwrap();
    s.open_file(&file_path);

    // 1. 选中一段代码并制造未保存改动
    if let Some(tab) = s.active_tab_mut() {
        let len = tab.doc.byte_len();
        tab.cursors.set_single(len);
        tab.doc
            .insert_at_cursors(&mut tab.cursors, "// unsaved edit\n");
        tab.cursors.select(0, 11);
    }
    // 2. 注入语言服务诊断与终端输出
    s.lsp_diagnostics.push(harnix_protocol::LspDiagnostic {
        file_path: "src/demo.rs".into(),
        line: 1,
        col_utf16: 4,
        end_line: 1,
        end_col_utf16: 5,
        severity: "error".into(),
        message: "unused variable: `x`".into(),
        source: "rustc".into(),
    });
    s.attach_terminal(false, b"error[E0425]: cannot find value `missing_fn`\r\n");

    let ctx = s.collect_ide_live_context();
    assert!(ctx.contains("src/demo.rs"), "ctx={ctx}");
    assert!(ctx.contains("fn main() {"), "应采集当前选中代码: {ctx}");
    assert!(
        ctx.contains("未保存文件列表：src/demo.rs"),
        "应列出脏文件: {ctx}"
    );
    assert!(
        ctx.contains("unused variable: `x`"),
        "应包含当前诊断: {ctx}"
    );
    assert!(
        ctx.contains("cannot find value `missing_fn`"),
        "应包含终端近期报错: {ctx}"
    );

    // 历史会话回显必须剥离 <ide_live_context>，只展示用户的真实提问
    let fake_session = serde_json::json!({
        "session_id": "sess-ide-clean",
        "messages": [
            {
                "role": "user",
                "content": [{
                    "type": "text",
                    "text": "帮我修一下这个报错\n\n<ide_live_context note=\"x\">\n当前编辑文件：src/demo.rs\n</ide_live_context>"
                }]
            }
        ],
        "tool_records": [],
        "turn_checkpoints": []
    })
    .to_string();
    s.apply_loaded_session_json(&fake_session);
    assert_eq!(s.agent_timeline.len(), 1);
    assert_eq!(s.agent_timeline[0].body, "帮我修一下这个报错");

    // 无项目模式下不应注入工作区上下文
    s.no_project = true;
    assert!(s.collect_ide_live_context().is_empty());
}
