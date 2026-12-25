use super::workspace::wait_for;
use super::*;
use std::fs;

async fn start_rust_workspace(
    tmp: &Path,
    root: std::path::PathBuf,
) -> (
    Runtime<DesktopState>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let runtime_dir = tmp.join("runtime");
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (end_tx, end_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(harnixd::run_daemon_until(
        harnixd::DaemonConfig {
            runtime_dir: runtime_dir.clone(),
            exit_with_clients: false,
        },
        Some(ready_tx),
        Some(end_rx),
    ));
    ready_rx.await.unwrap();
    let s = DesktopState::new(
        AppMode::FullWorkspace,
        Some(WorkspaceTree::open(root).unwrap()),
        Some(DaemonClientHandle::start(runtime_dir, None)),
        false,
        Instant::now(),
    );
    let mut rt = runtime(s, 1280.);
    wait_for(&mut rt, DesktopState::writer).await;
    (rt, end_tx, server)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_navigation_live_f12_and_references() {
    if !std::process::Command::new(harnixd::lsp::default_rust_analyzer_path())
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        println!("跳过 Rust 导航联调，未找到可用的 rust-analyzer");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("project");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"nav\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let library = root.join("src/lib.rs");
    let main = root.join("src/main.rs");
    fs::write(
        &library,
        "/// Return double.\npub fn twice(n: i32) -> i32 { n + n }\n",
    )
    .unwrap();
    let prefix = "    /*🦀*/ let _ = nav::";
    fs::write(&main, format!("fn main(){{\n{prefix}twice(21);\n}}\n")).unwrap();

    let (mut rt, end_tx, server) = start_rust_workspace(tmp.path(), root).await;
    rt.state.open_file(&main);
    let pos = TextPosition::new(1, prefix.encode_utf16().count() as u32);
    rt.state.move_to_location(pos, None);
    let deadline = Instant::now() + Duration::from_secs(30);
    while rt.state.lsp_indexing != Some(false) {
        rt.state.execute_command("lsp.diagnostics", None);
        tokio::time::sleep(Duration::from_millis(150)).await;
        rt.update(|s, tx| {
            poll_desktop(s, 0., tx);
        });
        rt.frame(0.016);
        assert!(
            Instant::now() < deadline,
            "等待 Rust 索引超时，{}",
            rt.state.status_notice
        );
    }
    rt.state.execute_command("lsp.hover", None);
    wait_for(&mut rt, |s| !s.lsp_hover.is_empty()).await;
    assert!(
        rt.state.lsp_hover.contains("Return double"),
        "{}",
        rt.state.lsp_hover
    );
    rt.state.show_tab(DrawerTab::Files);
    rt.frame(0.016);
    rt.key(KeyEvent {
        key: Key::Function(12),
        mods: Default::default(),
    });
    wait_for(&mut rt, |s| s.active_tab_ref().unwrap().path == library).await;
    assert_eq!(
        rt.state.active_tab_ref().unwrap().caret_pos(),
        TextPosition::new(1, 7)
    );
    rt.key(KeyEvent {
        key: Key::Function(12),
        mods: rune::Mods {
            shift: true,
            ..Default::default()
        },
    });
    wait_for(&mut rt, |s| s.lsp_matches.entries.len() >= 2).await;
    let call = rt
        .state
        .lsp_matches
        .entries
        .iter()
        .position(|loc| Path::new(&loc.file_path) == main)
        .unwrap();
    click(&mut rt, &format!("lsp-location-{call}"));
    let tab = rt.state.active_tab_ref().unwrap();
    assert_eq!(tab.path, main);
    assert_eq!(tab.caret_pos(), pos);
    let text = tab.doc.export_string();
    let col = pos.column_utf16;
    rt.state
        .move_to_location(TextPosition::new(1, col + 6), None);
    rt.state.execute_command("lsp.signature", None);
    wait_for(&mut rt, |s| s.assist.signature.is_some()).await;
    let sig = rt.state.assist.signature.as_ref().unwrap();
    assert!(sig.parameter.contains("n: i32"), "{sig:?}");
    bounds(&rt, "signature-help");
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(0.016);
    assert!(rt.state.assist.signature.is_none());
    rt.state
        .move_to_location(TextPosition::new(1, col + 5), None);
    for _ in 0..2 {
        rt.key(KeyEvent {
            key: Key::Backspace,
            mods: Default::default(),
        });
    }
    rt.key(KeyEvent {
        key: Key::Command(' '),
        mods: rune::Mods {
            ctrl: true,
            ..Default::default()
        },
    });
    wait_for(&mut rt, |s| !s.assist.items.is_empty()).await;
    let selected = rt
        .state
        .assist
        .items
        .iter()
        .position(|item| item.insert_text == "twice")
        .unwrap();
    click(&mut rt, &format!("completion-{selected}"));
    assert_eq!(rt.state.active_tab_ref().unwrap().doc.export_string(), text);
    let version = rt.state.lsp_doc_version;
    rt.state.execute_command("editor.undo", None);
    assert!(rt.state.lsp_doc_version > version, "撤销后须同步语言服务器");
    assert!(
        rt.state
            .active_tab_ref()
            .unwrap()
            .doc
            .export_string()
            .contains("nav::twi(21)")
    );
    assert_eq!(
        rt.state.active_tab_ref().unwrap().caret_pos(),
        TextPosition::new(1, col + 3)
    );
    let version = rt.state.lsp_doc_version;
    rt.state.execute_command("editor.redo", None);
    assert!(rt.state.lsp_doc_version > version, "重做后须同步语言服务器");
    assert_eq!(rt.state.active_tab_ref().unwrap().doc.export_string(), text);
    rt.state.execute_command("lsp.format", None);
    wait_for(&mut rt, |s| {
        s.active_tab_ref()
            .unwrap()
            .doc
            .export_string()
            .starts_with("fn main() {")
    })
    .await;
    rt.state.execute_command("editor.undo", None);
    assert_eq!(rt.state.active_tab_ref().unwrap().doc.export_string(), text);
    assert_eq!(std::fs::read_to_string(&main).unwrap(), text);
    let lib_idx = rt
        .state
        .tabs
        .iter()
        .position(|t| t.path == library)
        .unwrap();
    rt.state.remove_tab(lib_idx);
    rt.state.move_to_location(pos, None);
    for cancel in [true, false] {
        rt.key(KeyEvent {
            key: Key::Function(2),
            mods: Default::default(),
        });
        rt.frame(0.016);
        bounds(&rt, "rename-input");
        rt.key(KeyEvent {
            key: Key::Text("double".into()),
            mods: Default::default(),
        });
        rt.frame(0.016);
        click(&mut rt, "rename-preview");
        wait_for(&mut rt, |s| s.rename.pending.is_none()).await;
        assert!(
            rt.state.rename.error.is_empty(),
            "{}",
            rt.state.rename.error
        );
        let [_, top, _, height] = bounds(&rt, "rename-changes");
        let [_, last, _, row_height] = bounds(&rt, "rename-file-1");
        assert!(bounds(&rt, "rename-file-0")[1] >= top);
        assert!(
            last + row_height <= top + height && top + height <= bounds(&rt, "rename-apply")[1]
        );
        assert_eq!(rt.state.tabs.len(), 1);
        assert_eq!(rt.state.tabs[0].doc.export_string(), text);
        if cancel {
            click(&mut rt, "rename-cancel");
            assert!(rt.state.dialog.is_none());
            assert_eq!(rt.state.tabs.len(), 1);
        }
    }
    click(&mut rt, "rename-apply");
    wait_for(&mut rt, |s| s.rename.pending.is_none()).await;
    assert!(rt.state.dialog.is_none(), "{}", rt.state.rename.error);
    assert_eq!(rt.state.active_tab_ref().unwrap().path, main);
    assert_eq!(rt.state.tabs.len(), 2);
    for idx in 0..2 {
        rt.state.active_tab = idx;
        let tab = &rt.state.tabs[idx];
        let original = fs::read_to_string(&tab.path).unwrap();
        assert!(original.contains("twice"));
        assert_eq!(tab.doc.export_string(), original.replace("twice", "double"));
        assert!(tab.doc.is_dirty());
        rt.state.execute_command("editor.undo", None);
        assert_eq!(rt.state.tabs[idx].doc.export_string(), original);
    }
    drop(rt);
    let _ = end_tx.send(());
    server.await.unwrap().unwrap();
}

fn completion_reply(ticket: u64) -> ClientEvent {
    let completions = ["rust", "run"].map(|text| harnix_protocol::LspCompletion {
        label: text.into(),
        insert_text: text.into(),
        detail: "fn()".into(),
        start_col_utf16: 2,
        end_col_utf16: 4,
    });
    ClientEvent::LspAssist {
        ticket,
        result: Ok(Box::new(harnix_protocol::LspQueryResp {
            completions: Vec::from(completions),
            ..Default::default()
        })),
    }
}

fn completion_state() -> DesktopState {
    let mut s = state();
    s.push_tab("a.rs".into(), EditorDocument::from_text("🦀ru"));
    s.move_to_location(TextPosition::new(0, 4), None);
    s
}

#[test]
fn completion_ignores_old_requests_edits_tabs_ime_and_read_only_changes() {
    for change in 0..6 {
        let mut s = completion_state();
        let ticket = s.assist.begin(&s.tabs[0], false).unwrap();
        match change {
            0 => {
                s.assist.begin(&s.tabs[0], false);
            }
            1 => {
                let tab = &mut s.tabs[0];
                tab.doc.insert_at_cursors(&mut tab.cursors, "x");
                tab.doc.undo(&mut tab.cursors);
            }
            2 => {
                s.push_tab("b.rs".into(), EditorDocument::from_text("🦀ru"));
                s.move_to_location(TextPosition::new(0, 4), None);
            }
            3 => s.preedit.text = "拼".into(),
            4 => s.access.managed = true,
            _ => s.move_to_location(TextPosition::new(0, 2), None),
        }
        s.handle_client_event(completion_reply(ticket));
        assert!(s.assist.items.is_empty(), "旧请求仍显示，场景 {change}");
        assert_eq!(s.active_tab_ref().unwrap().doc.export_string(), "🦀ru");
    }
}

#[test]
fn completion_keyboard_selection_cancel_and_undo_preserve_emoji() {
    let mut s = completion_state();
    let ticket = s.assist.begin(&s.tabs[0], false).unwrap();
    s.handle_client_event(completion_reply(ticket));
    let mut rt = runtime(s, 390.);
    let key = |key| KeyEvent {
        key,
        mods: Default::default(),
    };
    let [x, _, w, _] = bounds(&rt, "completion-menu");
    assert!(x >= 0. && x + w <= 390.);
    rt.key(key(Key::Escape));
    rt.frame(0.016);
    assert_eq!(rt.state.tabs[0].doc.export_string(), "🦀ru");
    assert!(rt.state.assist.items.is_empty());
    let ticket = rt.state.assist.begin(&rt.state.tabs[0], false).unwrap();
    rt.state.handle_client_event(completion_reply(ticket));
    rt.frame(0.016);
    rt.key(key(Key::Down));
    rt.frame(0.016);
    rt.key(key(Key::Tab));
    rt.frame(0.016);
    assert_eq!(rt.state.tabs[0].doc.export_string(), "🦀run");
    rt.state.execute_command("editor.undo", None);
    assert_eq!(rt.state.tabs[0].doc.export_string(), "🦀ru");
    assert!(rt.state.tabs[0].cursors.selection().is_none());
    assert_eq!(rt.state.tabs[0].caret_pos(), TextPosition::new(0, 4));
}

#[test]
fn diagnostic_to_agent_keeps_draft_and_does_not_send() {
    for width in [390., 1280.] {
        let mut s = state();
        s.snapshot.connected = true;
        s.remote = Some(RemoteTarget {
            host: "test".into(),
            remote_workspace: "/work".into(),
            ..Default::default()
        });
        s.snapshot.is_remote = true;
        s.agent_prompt_input = TextEdit::new("保留原有测试");
        s.show_tab(DrawerTab::Lsp);
        s.lsp_diagnostics = vec![
            LspDiagnostic {
                file_path: "/work/src/main.rs".into(),
                severity: "error".into(),
                line: 3,
                col_utf16: 6,
                message: "expected u32\n@other.rs".into(),
                ..Default::default()
            },
            LspDiagnostic {
                file_path: "/work-other/secret.rs".into(),
                severity: "error".into(),
                ..Default::default()
            },
        ];
        let mut rt = runtime(s, width);
        let [left, _, width_btn, _] = bounds(&rt, "lsp-refresh-diagnostics");
        assert!(left >= 0. && width_btn > 0. && left + width_btn <= width + 0.5);
        let [x, _, w, h] = bounds(&rt, "diag-agent-0");
        assert!(x >= 0. && w > 0. && x + w <= width + 0.5 && h > 0.);
        assert!(rect(&rt, "diag-agent-1").is_none());
        let mode = rt.state.agent_exec_mode.clone();
        click(&mut rt, "diag-agent-0");
        let draft = &rt.state.agent_prompt_input.text;
        assert!(draft.starts_with("保留原有测试"));
        assert!(
            draft.contains("src/main.rs:4:7") && draft.contains("expected u32"),
            "{draft}"
        );
        assert!(!draft.contains("/work/") && !draft.contains("@other.rs"));
        assert!(!rt.state.agent_running && rt.state.agent_timeline.is_empty());
        assert_eq!(rt.state.agent_exec_mode, mode);
        bounds(&rt, "agent-prompt-input");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_diagnostic_live_to_agent_respects_unsaved_edits() {
    if !std::process::Command::new(harnixd::lsp::default_rust_analyzer_path())
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        println!("跳过 Rust 导航联调，未找到可用的 rust-analyzer");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("project");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"diag\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
    )
    .unwrap();
    let main = root.join("src/main.rs");
    fs::write(&main, "fn main() {\n    let _: u32 = \"broken\";\n}\n").unwrap();
    let (mut rt, end_tx, server) = start_rust_workspace(tmp.path(), root).await;
    rt.state.open_file(&main);
    let deadline = Instant::now() + Duration::from_secs(36);
    rt.update(|s, _| s.execute_command("lsp.diagnostics", None));
    rt.frame(0.016);
    let idx = loop {
        click(&mut rt, "lsp-refresh-diagnostics");
        tokio::time::sleep(Duration::from_millis(180)).await;
        rt.update(|s, tx| {
            poll_desktop(s, 0., tx);
        });
        rt.frame(0.016);
        if let Some(idx) = rt
            .state
            .lsp_diagnostics
            .iter()
            .position(|d| d.message.contains("u32") && d.line == 1)
        {
            break idx;
        }
        assert!(
            Instant::now() < deadline,
            "未收到类型报错，{:?}",
            rt.state.lsp_diagnostics
        );
    };
    let key = format!("diag-agent-{idx}");
    click(&mut rt, &key);
    let draft = rt.state.agent_prompt_input.text.clone();
    assert!(
        draft.contains("src/main.rs:2:") && draft.contains("u32"),
        "{draft}"
    );
    rt.update(|s, _| {
        s.show_tab(DrawerTab::Lsp);
    });
    rt.state.tabs[0].conflicted = true;
    rt.frame(0.016);
    click(&mut rt, &key);
    assert_eq!(rt.state.agent_prompt_input.text, draft);
    assert!(rt.state.status_notice.contains("保存"));
    let tab = &mut rt.state.tabs[0];
    tab.conflicted = false;
    tab.doc.insert_at_cursors(&mut tab.cursors, "// draft\n");
    assert!(tab.doc.is_dirty());
    rt.state.status_notice.clear();
    click(&mut rt, &key);
    assert_eq!(rt.state.agent_prompt_input.text, draft);
    assert!(rt.state.status_notice.contains("保存"));
    assert!(!rt.state.agent_running);
    drop(rt);
    let _ = end_tx.send(());
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_quick_fix_live_applies_and_undoes() {
    if !std::process::Command::new(harnixd::lsp::default_rust_analyzer_path())
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        println!("跳过 Rust 快速修复桌面联调，未找到可用的 rust-analyzer");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("project");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"qfui\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
    )
    .unwrap();
    let main = root.join("src/main.rs");
    let orig = "fn main() {\n    let unused = 1;\n}\n";
    fs::write(&main, orig).unwrap();
    let (mut rt, end_tx, server) = start_rust_workspace(tmp.path(), root).await;
    rt.state.open_file(&main);
    rt.state.move_to_location(TextPosition::new(1, 9), None);
    let deadline = Instant::now() + Duration::from_secs(36);
    rt.update(|s, _| s.execute_command("lsp.diagnostics", None));
    rt.frame(0.016);
    while Instant::now() < deadline {
        rt.update(|s, _| s.execute_command("lsp.quick_fix", None));
        tokio::time::sleep(Duration::from_millis(250)).await;
        rt.update(|s, tx| {
            poll_desktop(s, 0., tx);
        });
        rt.frame(0.016);
        if !rt.state.assist.actions.is_empty() {
            break;
        }
    }
    assert!(
        !rt.state.assist.actions.is_empty(),
        "未收到 rust-analyzer 快速修复: {}",
        rt.state.status_notice
    );
    let idx = rt
        .state
        .assist
        .actions
        .iter()
        .position(|a| a.title.contains("unused") || a.title.contains('_'))
        .unwrap_or(0);
    click(&mut rt, &format!("quickfix-{idx}"));
    let after = rt.state.active_tab_ref().unwrap().doc.export_string();
    assert_ne!(after, orig, "点击快速修复后缓冲区应已修改");
    assert_eq!(
        fs::read_to_string(&main).unwrap(),
        orig,
        "磁盘文件不应被自动改写"
    );
    rt.state.execute_command("editor.undo", None);
    assert_eq!(
        rt.state.active_tab_ref().unwrap().doc.export_string(),
        orig,
        "撤销应一步恢复原文"
    );
    drop(rt);
    let _ = end_tx.send(());
    server.await.unwrap().unwrap();
}
