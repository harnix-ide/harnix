use super::*;
use rune::Mods;
use std::fs;
type Desktop = Runtime<DesktopState>;

fn editor(body: &str) -> Desktop {
    let mut s = state();
    s.push_tab("sample.rs".into(), EditorDocument::from_text(body));
    runtime(s, 1280.)
}
fn press(rt: &mut Desktop, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1. / 60.);
}
fn command(rt: &mut Desktop, ch: char, shift: bool) {
    press(
        rt,
        Key::Command(ch),
        Mods {
            cmd: true,
            shift,
            ..Default::default()
        },
    );
}
fn buffer(rt: &Desktop) -> String {
    rt.state.active_tab_ref().unwrap().doc.export_string()
}

#[test]
fn shift_selection_replacement_undo_restores_unicode_and_cursor() {
    let mut rt = editor("甲😀z\ntext");
    let shift = Mods {
        shift: true,
        ..Default::default()
    };
    press(&mut rt, Key::Right, shift);
    press(&mut rt, Key::Right, shift);
    press(&mut rt, Key::Text("好".into()), Mods::default());
    assert_eq!(buffer(&rt), "好z\ntext");
    command(&mut rt, 'z', false);
    assert_eq!(buffer(&rt), "甲😀z\ntext");
    assert_eq!(rt.state.tabs[0].cursors.primary(), 7);
    assert!(!rt.state.tabs[0].doc.is_dirty());
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(buffer(&rt), "z\ntext");
}

#[test]
fn clipboard_cut_paste_and_undo_are_atomic() {
    let mut rt = editor("甲😀\n乙");
    let board = rune::clipboard::memory();
    rt.use_clipboard(&board);
    command(&mut rt, 'a', false);
    command(&mut rt, 'x', false);
    rt.frame(0.);
    assert_eq!(
        board.text().as_deref().map(String::as_str),
        Some("甲😀\n乙")
    );
    assert_eq!(buffer(&rt), "");
    command(&mut rt, 'v', false);
    rt.frame(0.);
    assert_eq!(buffer(&rt), "甲😀\n乙");
    command(&mut rt, 'z', false);
    assert_eq!(buffer(&rt), "");
    command(&mut rt, 'z', false);
    assert_eq!(buffer(&rt), "甲😀\n乙");
}

#[test]
fn dragging_between_rows_and_double_click_copy_the_selected_text() {
    let mut rt = editor("let count = 0;\nnext\nlast");
    let board = rune::clipboard::memory();
    rt.use_clipboard(&board);
    let [x, y, _, h] = bounds(&rt, "editor-line-0");
    rt.pointer_down(x + 1., y + h * 0.5);
    rt.pointer_move(x + 1., y + h * 2.5);
    rt.pointer_up(x + 1., y + h * 2.5);
    rt.frame(0.);
    command(&mut rt, 'c', false);
    assert_eq!(
        board.text().as_deref().map(String::as_str),
        Some("let count = 0;\nnext\n")
    );
    for _ in 0..2 {
        rt.pointer_down(x + 47., y + 9.);
        rt.pointer_up(x + 47., y + 9.);
        rt.frame(0.03);
    }
    command(&mut rt, 'c', false);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("count"));
}

#[test]
fn goto_line_uses_one_based_numbers() {
    let mut rt = editor("a\nb\nc");
    command(&mut rt, 'g', false);
    press(&mut rt, Key::Text("3".into()), Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.tabs[0].cursors.primary(), 4);
    assert_eq!(buffer(&rt), "a\nb\nc");
}

struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        let path = tempfile::tempdir().unwrap().keep();
        Self(path.canonicalize().unwrap())
    }
    fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, "disk").unwrap();
        path
    }
    fn desktop(&self) -> Desktop {
        let mut s = DesktopState::new(
            AppMode::FullWorkspace,
            Some(WorkspaceTree::open(self.0.clone()).unwrap()),
            None,
            false,
            Instant::now(),
        );
        s.open_file(&self.file("a.rs"));
        runtime(s, 1280.)
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn dirty_close_can_be_cancelled_or_saved() {
    let p = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("edit".into()), Mods::default());
    command(&mut rt, 'w', false);
    assert_eq!(rt.state.tabs.len(), 1);
    click(&mut rt, "dirty-cancel");
    assert_eq!(buffer(&rt), "editdisk");
    command(&mut rt, 'w', false);
    click(&mut rt, "dirty-save");
    assert_eq!(fs::read_to_string(p.0.join("a.rs")).unwrap(), "editdisk");
    assert!(rt.state.tabs.is_empty());
}

#[test]
fn save_all_and_save_as_keep_the_original_file() {
    let p = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("a".into()), Mods::default());
    rt.state.open_file(&p.file("b.rs"));
    press(&mut rt, Key::Text("b".into()), Mods::default());
    rt.update(|s, tx| s.execute_command("file.save_all", Some(tx)));
    assert_eq!(fs::read_to_string(p.0.join("a.rs")).unwrap(), "adisk");
    assert_eq!(fs::read_to_string(p.0.join("b.rs")).unwrap(), "bdisk");
    press(&mut rt, Key::Text("!".into()), Mods::default());
    command(&mut rt, 's', true);
    let dest = p.0.join("copy.rs");
    rt.resolve_file_dialog(Some(dest.clone())).unwrap();
    rt.frame(0.);
    assert_eq!(fs::read_to_string(&dest).unwrap(), "b!disk");
    assert_eq!(rt.state.active_tab_ref().unwrap().path, dest);
    assert_eq!(fs::read_to_string(p.0.join("b.rs")).unwrap(), "bdisk");
}

#[test]
fn external_edit_warns_before_manual_save_and_keeps_our_text() {
    let p = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("x".into()), Mods::default());
    fs::write(p.0.join("a.rs"), "other").unwrap();
    rt.update(|s, _| s.poll_external_clean_reload());
    assert!(rt.state.conflict_prompt.is_some());
    assert_eq!(buffer(&rt), "xdisk");
}

#[test]
fn failed_save_during_close_keeps_both_versions() {
    let p = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("local".into()), Mods::default());
    let path = p.0.join("a.rs");
    fs::write(&path, "elsewhere").unwrap();
    command(&mut rt, 'w', false);
    click(&mut rt, "dirty-save");
    assert_eq!(fs::read_to_string(&path).unwrap(), "elsewhere");
    assert_eq!(buffer(&rt), "localdisk");
    assert!(rt.state.tabs[0].doc.is_dirty());
    click(&mut rt, "conflict-diff-btn");
    assert!(rt.state.conflict_prompt.as_ref().unwrap().preview.is_some());
    click(&mut rt, "conflict-reload-btn");
    assert_eq!(buffer(&rt), "elsewhere");
}

#[test]
fn editing_an_undo_branch_does_not_match_the_last_save() {
    let p = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("one".into()), Mods::default());
    command(&mut rt, 's', false);
    command(&mut rt, 'z', false);
    press(&mut rt, Key::Text("two".into()), Mods::default());
    assert!(rt.state.tabs[0].doc.is_dirty());
    assert_eq!(fs::read_to_string(p.0.join("a.rs")).unwrap(), "onedisk");
}

#[test]
fn deleting_the_file_outside_the_editor_requires_confirmation() {
    let p = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("local".into()), Mods::default());
    fs::remove_file(p.0.join("a.rs")).unwrap();
    command(&mut rt, 's', false);
    assert!(!p.0.join("a.rs").exists());
    assert!(rt.state.conflict_prompt.is_some());
}

fn run(rt: &mut Desktop, id: &str) {
    rt.update(|s, tx| s.execute_command(id, Some(tx)));
    rt.frame(0.016);
}
fn path_action(rt: &mut Desktop, id: &str, path: &str) {
    run(rt, id);
    assert!(rect(rt, "project-path").is_some());
    press(rt, Key::Text(path.into()), Mods::default());
    press(rt, Key::Enter, Mods::default());
}

#[test]
fn local_project_operations_keep_dirty_tab_and_save_in_new_location() {
    let p = Project::new();
    let mut rt = p.desktop();
    path_action(&mut rt, "file.new_dir", "src");
    assert!(p.0.join("src").is_dir());
    path_action(&mut rt, "file.new", "src/test.rs");
    assert_eq!(buffer(&rt), "");
    press(&mut rt, Key::Text("work".into()), Mods::default());
    path_action(&mut rt, "file.move", "main.rs");
    let moved = p.0.join("main.rs");
    assert_eq!(rt.state.active_tab_ref().unwrap().path, moved);
    assert!(!p.0.join("src/test.rs").exists());
    run(&mut rt, "file.delete");
    assert!(moved.is_file());
    assert_eq!(buffer(&rt), "work");
    press(&mut rt, Key::Escape, Mods::default());
    command(&mut rt, 's', false);
    assert_eq!(fs::read_to_string(&moved).unwrap(), "work");
    run(&mut rt, "file.delete");
    click(&mut rt, "confirm-delete");
    assert!(!moved.exists());
    assert_eq!(rt.state.tabs.len(), 1);
    assert!(
        rt.state
            .workspace_tree
            .as_ref()
            .unwrap()
            .visible_rows()
            .iter()
            .all(|r| r.path != moved)
    );
}

#[test]
fn project_rejects_overwriting_other_files_or_leaving_root() {
    let p = Project::new();
    let mut rt = p.desktop();
    let other = p.file("other.rs");
    fs::write(&other, "keep").unwrap();
    path_action(&mut rt, "file.move", "other.rs");
    assert_eq!(fs::read_to_string(&other).unwrap(), "keep");
    assert!(p.0.join("a.rs").exists());
    press(&mut rt, Key::Escape, Mods::default());
    let outside = Project::new();
    let path = outside.0.join("test.rs");
    path_action(&mut rt, "file.new", path.to_str().unwrap());
    assert!(!path.exists());
}

#[test]
fn open_folder_switches_workspace_and_preserves_dirty_tabs_in_background() {
    let p = Project::new();
    let other = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("edit".into()), Mods::default());
    run(&mut rt, "file.open_folder");
    rt.resolve_file_dialog(Some(other.0.clone())).unwrap();
    rt.frame(0.);
    assert_eq!(rt.state.workspace_root, other.0);
    assert!(rt.state.tabs.is_empty());
    let parked = rt
        .state
        .hosts
        .parked
        .iter()
        .find(|s| s.workspace_root == p.0)
        .expect("原工作区应保留在后台");
    assert_eq!(parked.tabs.len(), 1);
    assert_eq!(parked.tabs[0].doc.export_string(), "editdisk");
    assert!(parked.tabs[0].doc.is_dirty());
    assert_eq!(fs::read_to_string(p.0.join("a.rs")).unwrap(), "disk");
    rt.drop_files(vec![other.file("one.rs"), other.file("two.rs")], None);
    rt.frame(0.);
    assert_eq!(rt.state.tabs.len(), 2);
    rt.state.open_local_project(p.0.clone()).unwrap();
    assert_eq!(rt.state.workspace_root, p.0);
    assert_eq!(buffer(&rt), "editdisk");
}

#[test]
fn quit_and_close_guard_both_lite_and_full_windows() {
    for mode in [AppMode::LiteSingleFile, AppMode::FullWorkspace] {
        let p = Project::new();
        let mut rt = p.desktop();
        rt.state.mode = mode;
        press(&mut rt, Key::Text("x".into()), Mods::default());
        rt.update(|s, tx| {
            assert!(matches!(
                files::request_close(s, tx),
                rune::CloseResponse::Defer
            ))
        });
        rt.frame(0.);
        click(&mut rt, "dirty-cancel");
        rt.update(|s, tx| {
            assert!(matches!(
                files::request_quit(s, tx),
                rune::QuitResponse::Defer
            ))
        });
        rt.frame(0.);
        click(&mut rt, "dirty-save");
        assert_eq!(fs::read_to_string(p.0.join("a.rs")).unwrap(), "xdisk");
    }
}

fn reopen(root: &Path, dir: &Path) -> Desktop {
    let mut s = DesktopState::new(
        AppMode::FullWorkspace,
        Some(WorkspaceTree::open(root.into()).unwrap()),
        None,
        false,
        Instant::now(),
    );
    s.enable_recovery(dir);
    runtime(s, 1280.)
}

#[test]
fn killed_process_restores_draft_layout_cursor_session_and_flags_external_change() {
    const CHILD: &str = "HARNIX_RECOVERY_CHILD";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = PathBuf::from(root);
        let mut rt = reopen(&root, &root.join("state"));
        rt.state.open_file(&root.join("a.rs"));
        rt.state.open_file(&root.join("b.rs"));
        rt.state.active_tab = 0;
        rt.state.left_rail_width = 221.;
        rt.state.agent_active_session_id = "sess-1".into();
        rt.state.connection_editor = Some(ConnectionEditor {
            connection_id: None,
            kind: "openai".into(),
            kind_locked: false,
            name: TextEdit::new("草稿连接"),
            base_url: TextEdit::new("https://draft.example/v1"),
            api_key: TextEdit::new("do-not-store").secure(),
            clear_key_confirm: false,
            delete_confirm: false,
            error: String::new(),
        });
        rt.state.pty_cmd_input = TextEdit::new("do-not-run");
        press(&mut rt, Key::Text("草稿".into()), Mods::default());
        rt.update(|s, tx| {
            poll_desktop(s, 0., tx);
        });
        fs::write(root.join("ready"), "").unwrap();
        std::thread::sleep(Duration::from_secs(25));
        return;
    }
    let p = Project::new();
    let a = p.file("a.rs");
    p.file("b.rs");
    let mut child=std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact","ui::tests_v3::daily::killed_process_restores_draft_layout_cursor_session_and_flags_external_change"])
        .env(CHILD,&p.0).spawn().unwrap();
    for _ in 0..500 {
        if p.0.join("ready").exists() || child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(p.0.join("ready").exists());
    assert_eq!(fs::read_to_string(&a).unwrap(), "disk");
    fs::write(&a, "external").unwrap();
    let dir = p.0.join("state");
    let mut rt = reopen(&p.0, &dir);
    assert_eq!(rt.state.tabs.len(), 2);
    assert_eq!(rt.state.active_tab, 0);
    assert_eq!(buffer(&rt), "草稿disk");
    assert_eq!(rt.state.tabs[0].cursors.primary(), 6);
    assert_eq!(rt.state.left_rail_width, 221.);
    assert_eq!(rt.state.agent_active_session_id, "sess-1");
    assert!(rt.state.pty_cmd_input.text.is_empty());
    assert!(rt.state.conflict_prompt.is_some());
    command(&mut rt, 's', false);
    assert_eq!(fs::read_to_string(a).unwrap(), "external");
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        // 锁文件由当前进程持有，Windows 上不能当普通文本读取，里面也不存状态。
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
        {
            continue;
        }
        let contents = fs::read_to_string(&path).unwrap();
        assert!(!contents.contains("do-not-store") && !contents.contains("do-not-run"));
    }
}

#[test]
fn lite_recovery_never_connects_or_restores_a_discarded_draft() {
    let p = Project::new();
    let path = p.file("a.rs");
    let open = || {
        let mut s = DesktopState::new(AppMode::LiteSingleFile, None, None, false, Instant::now());
        s.open_file(&path);
        s.enable_recovery(&p.0.join("state"));
        runtime(s, 1280.)
    };
    let mut rt = open();
    press(&mut rt, Key::Text("local".into()), Mods::default());
    rt.update(|s, tx| {
        poll_desktop(s, 0., tx);
    });
    drop(rt);
    let mut rt = open();
    assert_eq!(buffer(&rt), "localdisk");
    assert!(rt.state.client.is_none());
    assert!(rt.state.tabs[0].doc.is_dirty());
    rt.update(|s, tx| {
        files::request_quit(s, tx);
    });
    rt.frame(0.);
    click(&mut rt, "dirty-discard");
    drop(rt);
    assert_eq!(buffer(&open()), "disk");
}

#[test]
fn recent_project_restores_closed_workspace_without_replaying_commands() {
    let p = Project::new();
    let other = Project::new();
    let dir = Project::new();
    let mut rt = reopen(&p.0, &dir.0);
    rt.state.open_file(&p.file("a.rs"));
    rt.state.pty_cmd_input = TextEdit::new("draft");
    rt.drop_files(vec![other.0.clone()], None);
    rt.frame(0.);
    assert_eq!(rt.state.workspace_root, other.0);
    drop(rt);
    let mut rt = reopen(&other.0, &dir.0);
    rt.update(|s, _| {
        s.show_tab(DrawerTab::Files);
    });
    rt.frame(0.);
    click(&mut rt, "file-menu");
    click(&mut rt, "recent-0");
    assert_eq!(rt.state.workspace_root, p.0);
    assert_eq!(buffer(&rt), "disk");
    assert!(rt.state.pty_cmd_input.text.is_empty());
}

#[test]
fn scrolling_survives_a_clean_restart() {
    let p = Project::new();
    let dir = Project::new();
    let path = p.file("scroll.rs");
    fs::write(&path, "// many lines\n".repeat(250)).unwrap();
    let mut rt = reopen(&p.0, &dir.0);
    rt.state.open_file(&path);
    rt.frame(0.);
    rt.update(|s, tx| {
        poll_desktop(s, 0., tx);
    });
    rt.frame(0.);
    rt.update(|_, tx| tx.scroll_to_y("editor-viewport", 540.));
    rt.frame(0.016);
    assert_eq!(rt.scroll_offset_f64("editor-viewport").unwrap().1, 540.);
    rt.update(|s, tx| {
        files::request_close(s, tx);
    });
    drop(rt);
    let mut rt = reopen(&p.0, &dir.0);
    rt.update(|s, tx| {
        poll_desktop(s, 0., tx);
    });
    rt.frame(0.016);
    assert_eq!(rt.scroll_offset_f64("editor-viewport").unwrap().1, 540.);
}

#[test]
fn external_reload_does_not_reset_unmodified_text_or_undo_history() {
    let p = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("x".into()), Mods::default());
    command(&mut rt, 's', false);
    rt.update(|s, _| s.poll_external_clean_reload());
    command(&mut rt, 'z', false);
    assert_eq!(buffer(&rt), "disk");
    command(&mut rt, 'z', true);
    fs::write(p.0.join("a.rs"), "changed by another app").unwrap();
    rt.update(|s, tx| {
        poll_desktop(s, 0., tx);
    });
    assert_eq!(buffer(&rt), "changed by another app");
    assert!(!rt.state.tabs[0].doc.is_dirty());
}

#[test]
fn lite_recovery_finds_a_missing_file_without_recreating_it() {
    let p = Project::new();
    let path = p.file("deleted.rs");
    let dir = Project::new();
    let mut s = DesktopState::new(AppMode::LiteSingleFile, None, None, false, Instant::now());
    s.open_file(&path);
    s.enable_recovery(&dir.0);
    let mut rt = runtime(s, 1280.);
    press(&mut rt, Key::Text("unsaved".into()), Mods::default());
    rt.update(|s, tx| {
        poll_desktop(s, 0., tx);
    });
    drop(rt);
    fs::remove_file(&path).unwrap();
    let (mode, missing) = last_location(&dir.0).unwrap();
    let mut s = DesktopState::new(mode, None, None, false, Instant::now());
    s.open_file(&missing);
    s.enable_recovery(&dir.0);
    assert_eq!(
        s.active_tab_ref().unwrap().doc.export_string(),
        "unsaveddisk"
    );
    assert!(s.conflict_prompt.is_some());
    assert!(!path.exists());
}

#[test]
fn native_file_picker_reuses_the_tab_and_reveals_the_editor() {
    let p = Project::new();
    let mut rt = p.desktop();
    rt.state.activate_tab(DrawerTab::Search);
    command(&mut rt, 'o', false);
    rt.resolve_file_dialog_files(Some(vec![p.0.join("a.rs")]))
        .unwrap();
    rt.frame(0.);
    assert!(rt.state.editor_visible());
    assert_eq!(rt.state.tabs.len(), 1);
}

#[test]
fn moving_a_directory_preserves_every_child_and_refuses_nonempty_deletion() {
    let p = Project::new();
    let mut rt = p.desktop();
    path_action(&mut rt, "file.new_dir", "src");
    path_action(&mut rt, "file.new", "src/a.rs");
    press(&mut rt, Key::Text("unsaved".into()), Mods::default());
    rt.state.open_file(&p.file("src/b.rs"));
    rt.state.files.directory = Some(p.0.join("src"));
    path_action(&mut rt, "file.move", "lib");
    assert_eq!(rt.state.tabs[1].path, p.0.join("lib/a.rs"));
    assert_eq!(rt.state.tabs[2].path, p.0.join("lib/b.rs"));
    run(&mut rt, "file.save_all");
    assert_eq!(fs::read_to_string(p.0.join("lib/a.rs")).unwrap(), "unsaved");
    run(&mut rt, "file.delete");
    click(&mut rt, "confirm-delete");
    assert!(p.0.join("lib/b.rs").is_file());
    assert!(rect(&rt, "confirm-delete").is_some());
}

#[test]
fn saving_after_a_checkpoint_clears_stale_draft_before_next_tick() {
    let p = Project::new();
    let dir = Project::new();
    let mut rt = reopen(&p.0, &dir.0);
    rt.state.open_file(&p.file("a.rs"));
    press(&mut rt, Key::Text("new".into()), Mods::default());
    rt.update(|s, tx| {
        poll_desktop(s, 0., tx);
    });
    command(&mut rt, 's', false);
    drop(rt);
    let rt = reopen(&p.0, &dir.0);
    assert_eq!(buffer(&rt), "newdisk");
    assert!(rt.state.conflict_prompt.is_none());
    assert!(!rt.state.tabs[0].doc.is_dirty());
}

#[cfg(unix)]
#[test]
fn a_replaced_symlink_cannot_redirect_a_save() {
    let p = Project::new();
    let mut rt = p.desktop();
    let other = p.file("outside.rs");
    let path = p.0.join("a.rs");
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    press(&mut rt, Key::Text("local".into()), Mods::default());
    command(&mut rt, 's', false);
    assert_eq!(fs::read_to_string(other).unwrap(), "disk");
    assert_eq!(buffer(&rt), "localdisk");
    assert!(rt.state.tabs[0].doc.is_dirty());
}

#[test]
fn editor_shows_the_first_changed_lines_in_a_large_conflict() {
    let p = Project::new();
    let mut rt = p.desktop();
    press(&mut rt, Key::Text("local".into()), Mods::default());
    fs::write(
        p.0.join("a.rs"),
        format!("changed\n{}", "abc\n".repeat(270_000)),
    )
    .unwrap();
    rt.update(|s, _| s.poll_external_clean_reload());
    rt.frame(0.);
    click(&mut rt, "conflict-diff-btn");
    let (_, diff) = rt
        .state
        .conflict_prompt
        .as_ref()
        .unwrap()
        .preview
        .as_ref()
        .unwrap();
    assert!(diff.contains("-changed") && diff.contains("+localdisk"));
    assert!(diff.len() < 64 * 1024);
}

#[test]
fn recovery_keeps_each_windows_draft_after_control_changes() {
    let p = Project::new();
    let dir = Project::new();
    let path = p.file("shared.txt");
    let mut first = reopen(&p.0, &dir.0);
    first.state.open_file(&path);
    press(&mut first, Key::Text("first-".into()), Mods::default());
    first.state.checkpoint(false);
    let mut second = reopen(&p.0, &dir.0);
    assert!(
        second.state.recovery.is_some(),
        "{}",
        second.state.status_notice
    );
    second.state.open_file(&path);
    assert_eq!(buffer(&second), "disk");
    press(&mut second, Key::Text("second-".into()), Mods::default());
    second.state.checkpoint(false);
    drop(second);
    let second = reopen(&p.0, &dir.0);
    assert_eq!(buffer(&second), "second-disk");
    assert_eq!(buffer(&first), "first-disk");
    first.state.finish_recovery();
    drop(first);
    drop(second);
    // 首个窗口已正常关闭，重启优先恢复另一个窗口意外退出前的草稿。
    let restored = reopen(&p.0, &dir.0);
    assert_eq!(buffer(&restored), "second-disk");
    assert_eq!(fs::read_to_string(path).unwrap(), "disk");
}
