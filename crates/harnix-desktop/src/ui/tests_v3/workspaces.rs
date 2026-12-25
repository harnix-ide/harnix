use super::*;
use rune::Mods;
use std::fs;

fn desktop_at(root: &Path, state_dir: &Path, width: f32) -> Runtime<DesktopState> {
    let mut s = state();
    let root = root.canonicalize().unwrap();
    s.workspace_root = root.clone();
    s.local_root_hint = root.clone();
    s.workspace_tree = Some(WorkspaceTree::open(root).unwrap());
    s.enable_recovery(state_dir);
    s.enable_hosts(state_dir);
    runtime(s, width)
}

fn escape(rt: &mut Runtime<DesktopState>) {
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.016);
}

fn seed_hosts(dir: &Path, rows: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("ssh-hosts.json"), rows).unwrap();
}

fn assert_inside(rt: &Runtime<DesktopState>, key: &str, width: f32) {
    let [x, y, w, h] = bounds(rt, key);
    assert!(
        x >= -1. && y >= -1. && x + w <= width + 1. && y + h <= 801.,
        "{key} 超出窗口: {x} {y} {w} {h} (width={width})"
    );
}

#[test]
fn composer_workspace_button_opens_anchored_switcher_not_file_drawer() {
    for width in [1280., 390.] {
        let root = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let mut rt = desktop_at(root.path(), state_dir.path(), width);
        assert!(!rt.state.drawer_open);
        click(&mut rt, "composer-project");
        assert_eq!(rt.state.picker_menu, PickerMenu::Workspace);
        assert!(!rt.state.drawer_open, "点击工作区按钮不应打开右侧文件抽屉");
        assert_inside(&rt, "workspace-menu-panel", width);
        assert!(rect(&rt, "workspace-current").is_some());
        assert!(rect(&rt, "workspace-new-project").is_some());
        assert!(rect(&rt, "workspace-no-project").is_some());
        escape(&mut rt);
        assert_eq!(rt.state.picker_menu, PickerMenu::None);
    }
}

#[test]
fn workspace_menu_with_many_entries_stays_inside_window() {
    for width in [1280., 390.] {
        let root = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let recents = tempfile::tempdir().unwrap();
        let mut projects = Vec::new();
        for index in 0..8 {
            let path = recents.path().join(format!("project-{index}"));
            fs::create_dir_all(&path).unwrap();
            projects.push(path.canonicalize().unwrap());
        }
        let recent_json = serde_json::json!({ "projects": projects, "lite": null });
        fs::write(
            state_dir.path().join("recent.json"),
            serde_json::to_vec(&recent_json).unwrap(),
        )
        .unwrap();
        seed_hosts(
            state_dir.path(),
            r#"[{"alias":"build-a","address":"127.0.0.1","user":"dev","port":22,"jump":"","workspace":"/srv/a","config":""},{"alias":"build-b","address":"127.0.0.1","user":"dev","port":22,"jump":"","workspace":"/srv/b","config":""},{"alias":"build-c","address":"127.0.0.1","user":"dev","port":22,"jump":"","workspace":"/srv/c","config":""}]"#,
        );
        let mut rt = desktop_at(root.path(), state_dir.path(), width);
        click(&mut rt, "composer-project");
        assert_eq!(rt.state.picker_menu, PickerMenu::Workspace);
        assert_inside(&rt, "workspace-menu-panel", width);
    }
}

#[test]
fn switching_local_workspaces_parks_and_restores_each_workspace() {
    let old = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let old_root = old.path().canonicalize().unwrap();
    let new_root = new.path().canonicalize().unwrap();
    fs::write(old.path().join("a.rs"), "disk").unwrap();
    fs::write(new.path().join("b.rs"), "fresh").unwrap();

    let mut rt = desktop_at(&old_root, state_dir.path(), 1280.);
    rt.state.open_file(&old_root.join("a.rs"));
    rt.update(|s, _| {
        let tab = &mut s.tabs[0];
        tab.doc.insert_at_cursors(&mut tab.cursors, "draft-");
        s.agent_active_session_id = "sess-old".into();
        s.agent_prompt_input = TextEdit::new("old prompt");
    });
    rt.frame(0.016);
    assert!(rt.state.tabs[0].doc.is_dirty());

    click(&mut rt, "composer-project");
    click(&mut rt, "workspace-new-project");
    assert!(rt.state.new_project.is_some());
    assert_eq!(rt.state.picker_menu, PickerMenu::None);
    click(&mut rt, "new-project-choose-folder");
    rt.resolve_file_dialog(Some(new_root.clone())).unwrap();
    rt.frame(0.);
    assert!(rect(&rt, "new-project-folder-path").is_some());
    click(&mut rt, "new-project-open");

    assert_eq!(rt.state.workspace_root, new_root);
    assert!(rt.state.tabs.is_empty(), "首次打开的新工作区应显示空会话");
    assert!(rt.state.agent_active_session_id.is_empty());
    assert!(rt.state.agent_prompt_input.text.is_empty());
    assert!(rt.state.new_project.is_none());
    assert!(
        !rt.state.drawer_open,
        "新工作区不应自动打开原工作区的文件抽屉"
    );
    let parked_old = rt
        .state
        .hosts
        .parked
        .iter()
        .find(|s| s.workspace_root == old_root)
        .expect("原工作区应保留在后台");
    assert_eq!(parked_old.tabs.len(), 1);
    assert_eq!(parked_old.tabs[0].doc.export_string(), "draft-disk");
    assert_eq!(parked_old.agent_active_session_id, "sess-old");
    assert_eq!(parked_old.agent_prompt_input.text, "old prompt");

    click(&mut rt, "composer-project");
    assert!(rect(&rt, "workspace-current").is_some());
    assert!(rect(&rt, "workspace-recent-0").is_some());
    click(&mut rt, "workspace-recent-0");
    assert_eq!(rt.state.workspace_root, old_root);
    assert_eq!(rt.state.tabs.len(), 1);
    assert_eq!(rt.state.tabs[0].doc.export_string(), "draft-disk");
    assert_eq!(rt.state.agent_active_session_id, "sess-old");
    assert_eq!(rt.state.agent_prompt_input.text, "old prompt");
    assert!(
        rt.state
            .hosts
            .parked
            .iter()
            .any(|s| s.workspace_root == new_root)
    );
    assert_eq!(rt.state.hosts.parked.len(), 1, "切回应恢复而非重复创建");
}

#[test]
fn remote_workspaces_switch_and_deduplicate_in_background() {
    let local = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    seed_hosts(
        state_dir.path(),
        r#"[{"alias":"build-a","address":"127.0.0.1","user":"dev","port":22,"jump":"","workspace":"/srv/a","config":""},{"alias":"build-b","address":"127.0.0.1","user":"dev","port":22,"jump":"","workspace":"/srv/b","config":""}]"#,
    );
    let mut rt = desktop_at(local.path(), state_dir.path(), 1280.);
    rt.state.agent_prompt_input = TextEdit::new("local prompt");
    click(&mut rt, "composer-project");
    assert!(rect(&rt, "workspace-remote-0").is_some());
    assert!(rect(&rt, "workspace-remote-1").is_some());
    click(&mut rt, "workspace-remote-0");
    let remote = rt.state.remote.clone().expect("应切到远程工作区");
    assert_eq!(remote.host, "dev@127.0.0.1");
    assert_eq!(remote.remote_workspace, "/srv/a");
    assert!(rt.state.snapshot.is_remote);
    assert!(
        rt.state
            .hosts
            .parked
            .iter()
            .any(|s| s.agent_prompt_input.text == "local prompt")
    );
    rt.update(|s, _| s.agent_prompt_input = TextEdit::new("remote-a"));
    rt.frame(0.016);

    click(&mut rt, "composer-project");
    assert!(rect(&rt, "workspace-current").is_some());
    assert!(
        rect(&rt, "workspace-remote-0").is_none(),
        "当前远程主机不应在远程列表里重复出现"
    );
    assert!(rect(&rt, "workspace-remote-1").is_some());
    click(&mut rt, "workspace-remote-1");
    assert_eq!(rt.state.remote.as_ref().unwrap().remote_workspace, "/srv/b");
    assert_eq!(rt.state.agent_prompt_input.text, "");
    assert_eq!(rt.state.hosts.parked.len(), 2);

    click(&mut rt, "composer-project");
    click(&mut rt, "workspace-remote-0");
    assert_eq!(rt.state.remote.as_ref().unwrap().remote_workspace, "/srv/a");
    assert_eq!(rt.state.agent_prompt_input.text, "remote-a");
    assert_eq!(rt.state.hosts.parked.len(), 2, "同一远程工作区不应重复保留");
    assert_eq!(
        rt.state
            .hosts
            .parked
            .iter()
            .filter(|s| s.remote.as_ref().map(|r| r.remote_workspace.as_str()) == Some("/srv/a"))
            .count(),
        0
    );
}

#[test]
fn new_project_modal_validates_folder_and_opens_host_manager() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let mut rt = desktop_at(&root, state_dir.path(), 1280.);

    click(&mut rt, "composer-project");
    click(&mut rt, "workspace-new-project");
    assert!(rt.state.new_project.is_some());
    assert_inside(&rt, "new-project-card", 1280.);

    click(&mut rt, "new-project-tab-remote");
    assert!(rect(&rt, "new-project-host-0").is_none());
    assert!(rect(&rt, "new-project-error").is_none());
    click(&mut rt, "new-project-add-host");
    rt.frame(0.);
    assert!(rt.state.dialog.is_some(), "应进入已有主机管理");
    assert!(rect(&rt, "ssh-manager").is_some() || rect(&rt, "ssh-add").is_some());
    escape(&mut rt);
    assert!(rt.state.dialog.is_none());
    assert!(
        rt.state.new_project.is_some(),
        "关闭主机管理后应回到新建项目弹窗"
    );
    click(&mut rt, "new-project-skip");
    assert!(rt.state.new_project.is_none());
    assert_eq!(rt.state.workspace_root, root);

    click(&mut rt, "composer-project");
    click(&mut rt, "workspace-new-project");
    let missing = root.join("missing-folder");
    rt.update(|s, _| {
        s.new_project.as_mut().unwrap().local_path = Some(missing.clone());
    });
    rt.frame(0.);
    click(&mut rt, "new-project-open");
    assert!(rt.state.new_project.is_some());
    let error = rt
        .state
        .new_project
        .as_ref()
        .and_then(|d| d.error.as_deref())
        .expect("目录不可用时应在弹窗内提示");
    assert!(
        error.contains("无法打开目录") || error.contains("不是可用文件夹"),
        "{error}"
    );
    assert_inside(&rt, "new-project-error", 1280.);
    assert_eq!(rt.state.workspace_root, root);
    click(&mut rt, "new-project-skip");
    assert!(rt.state.new_project.is_none());
}

#[test]
fn new_project_modal_fits_narrow_window() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let mut rt = desktop_at(root.path(), state_dir.path(), 390.);
    rt.update(|s, _| s.open_new_project());
    rt.frame(0.);
    assert_inside(&rt, "new-project-card", 390.);
    assert_inside(&rt, "new-project-choose-folder", 390.);
    assert_inside(&rt, "new-project-skip", 390.);
    assert_inside(&rt, "new-project-open", 390.);
    click(&mut rt, "new-project-tab-remote");
    assert_inside(&rt, "new-project-card", 390.);
    assert_inside(&rt, "new-project-add-host", 390.);
    assert_inside(&rt, "new-project-skip", 390.);
}

#[test]
fn new_project_modal_lists_and_opens_saved_remote_host() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    seed_hosts(
        state_dir.path(),
        r#"[{"alias":"build-a","address":"127.0.0.1","user":"dev","port":22,"jump":"","workspace":"/srv/a","config":""}]"#,
    );
    let mut rt = desktop_at(root.path(), state_dir.path(), 1280.);
    rt.update(|s, _| s.open_new_project());
    rt.frame(0.);
    click(&mut rt, "new-project-tab-remote");
    assert!(rect(&rt, "new-project-host-0").is_some());
    click(&mut rt, "new-project-host-0");
    assert!(rt.state.new_project.is_none());
    let remote = rt.state.remote.clone().expect("应打开远程工作区");
    assert_eq!(remote.remote_workspace, "/srv/a");
}

#[test]
fn no_project_isolates_workspace_tools_and_can_switch_back() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let state_dir = state_dir.path().canonicalize().unwrap();
    fs::write(root.join("a.rs"), "disk").unwrap();

    let mut rt = desktop_at(&root, &state_dir, 1280.);
    rt.state.open_file(&root.join("a.rs"));
    rt.update(|s, _| s.agent_active_session_id = "sess-old".into());
    rt.frame(0.016);
    click(&mut rt, "composer-project");
    click(&mut rt, "workspace-no-project");
    assert!(rt.state.no_project);
    assert_eq!(rt.state.project(), "无项目");
    assert!(rt.state.workspace_root.starts_with(&state_dir));
    assert!(rt.state.workspace_root.ends_with("no-project-workspace"));
    assert!(rt.state.workspace_tree.is_none());
    assert!(rt.state.tabs.is_empty());
    assert!(rt.state.agent_active_session_id.is_empty());
    assert!(!rt.state.drawer_open);
    assert!(
        rt.state
            .hosts
            .parked
            .iter()
            .any(|s| s.workspace_root == root)
    );

    click(&mut rt, "composer-project");
    assert!(rect(&rt, "workspace-current").is_none());
    assert!(rect(&rt, "workspace-no-project").is_some());
    escape(&mut rt);

    for tab in [
        DrawerTab::Files,
        DrawerTab::Git,
        DrawerTab::Lsp,
        DrawerTab::Remote,
        DrawerTab::Terminal,
        DrawerTab::Transfer,
    ] {
        rt.update(|s, _| {
            s.drawer_open = false;
            s.status_notice.clear();
            s.activate_tab(tab);
        });
        rt.frame(0.);
        assert!(!rt.state.drawer_open, "{tab:?} 在无项目下不应打开");
        assert!(rt.state.status_notice.contains("无项目"));
    }
    rt.update(|s, _| {
        s.drawer_open = false;
        s.status_notice.clear();
        assert!(s.activate_tab(DrawerTab::Review));
    });
    rt.frame(0.);
    assert!(rt.state.drawer_open, "无项目下 Review 应可用于处理待审补丁");
    assert_eq!(rt.state.drawer_tab, DrawerTab::Review);
    rt.update(|s, _| {
        s.drawer_open = false;
        s.mobile_panel = false;
    });
    rt.state.open_file(&root.join("a.rs"));
    assert!(rt.state.tabs.is_empty());
    assert!(rt.state.status_notice.contains("无项目"));

    rt.update(|s, tx| {
        s.status_notice.clear();
        s.open_picker(PickerMenu::QuickActions, Some(tx));
    });
    rt.frame(0.);
    click(&mut rt, "quick-action-mentions");
    assert!(rt.state.agent_prompt_input.text.is_empty());
    assert_eq!(rt.state.picker_menu, PickerMenu::QuickActions);
    escape(&mut rt);

    click(&mut rt, "agent-prompt-input");
    rt.key(KeyEvent {
        key: Key::Text("hello".into()),
        mods: Mods::default(),
    });
    rt.frame(0.016);
    assert_eq!(rt.state.agent_prompt_input.text, "hello");
    assert!(rt.state.whole_workspace());

    click(&mut rt, "composer-project");
    click(&mut rt, "workspace-recent-0");
    assert_eq!(rt.state.workspace_root, root);
    assert!(!rt.state.no_project);
    assert_eq!(rt.state.tabs.len(), 1);
    assert_eq!(rt.state.agent_active_session_id, "sess-old");
}

#[test]
fn unavailable_local_target_keeps_create_project_modal_and_current_workspace() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let mut rt = desktop_at(&root, state_dir.path(), 1280.);
    rt.update(|s, _| s.open_new_project());
    rt.frame(0.);

    let missing = root.join("vanished-before-open");
    let error = rt
        .state
        .switch_workspace_to(crate::ui::workspaces::WorkspaceKey::Local(missing))
        .expect_err("目录实际打不开时应返回错误");
    assert!(error.contains("无法打开目录"), "{error}");
    assert!(
        rt.state.new_project.is_some(),
        "打开失败时不能先关掉创建项目弹窗"
    );
    assert_eq!(rt.state.workspace_root, root);
    assert!(rt.state.hosts.parked.is_empty());
}

#[test]
fn no_project_commands_do_not_reach_hidden_processes_and_diff_opens_review() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let state_dir = state_dir.path().canonicalize().unwrap();
    let mut rt = desktop_at(&root, &state_dir, 1280.);
    click(&mut rt, "composer-project");
    click(&mut rt, "workspace-no-project");
    assert!(rt.state.no_project);

    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    rt.update(|s, _| {
        s.snapshot.connected = true;
        s.snapshot.sftp_only = false;
        s.client = Some(client);
    });
    for cmd in [
        "terminal.toggle",
        "git.panel",
        "remote.port_forward",
        "search.workspace_symbol",
        "lsp.completion",
        "lsp.goto_definition",
        "lsp.hover",
        "lsp.references",
        "lsp.diagnostics",
    ] {
        rt.update(|s, tx| {
            s.drawer_open = false;
            s.status_notice.clear();
            s.execute_command(cmd, Some(tx));
        });
        rt.frame(0.);
        assert!(!rt.state.drawer_open, "{cmd} 在无项目下不应打开抽屉");
        assert!(
            rt.state.status_notice.contains("无项目"),
            "{cmd} 应提示无项目: {}",
            rt.state.status_notice
        );
        assert!(!rx.has_pty_command(), "{cmd} 不应发 PTY 请求");
        assert!(!rx.has_lsp_command(), "{cmd} 不应发 LSP 请求");
        assert!(!rx.has_git_command(), "{cmd} 不应发 Git 请求");
        assert!(!rx.has_port_forward_command(), "{cmd} 不应发端口转发请求");
    }

    rt.update(|s, _| {
        s.drawer_open = false;
        s.settings_section = SettingsSection::Server;
        s.open_settings(SettingsSection::Server);
        s.status_notice.clear();
    });
    rt.frame(0.);
    click(&mut rt, "settings-goto-ssh-btn");
    rt.frame(0.);
    assert!(!rt.state.drawer_open, "无项目下从设置不应展开远程抽屉");
    assert!(
        rt.state.dialog.is_some(),
        "无项目下“管理远程主机”应打开主机管理弹窗"
    );
    assert!(!rt.state.settings_open, "打开主机管理后应关闭设置弹窗");
    assert!(!rx.has_port_forward_command());

    rt.update(|s, _| {
        s.drawer_open = false;
        s.status_notice.clear();
        assert!(s.try_handle_slash_command("/commit"));
    });
    assert!(!rt.state.drawer_open);
    assert!(rt.state.status_notice.contains("无项目"));
    assert!(!rx.has_git_command(), "/commit 不应生成 Git 草案");

    rt.update(|s, _| {
        assert!(s.try_handle_slash_command("/diff"));
    });
    rt.frame(0.);
    assert!(rt.state.drawer_open);
    assert_eq!(rt.state.drawer_tab, DrawerTab::Review);
    assert_eq!(rt.state.status_notice, "已打开待审补丁与 Diff 视图");
}

#[test]
fn create_project_modal_ignores_dropped_folder_and_image() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let other_root = other.path().canonicalize().unwrap();
    let image = other_root.join("shot.png");
    fs::write(&image, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x01").unwrap();

    let mut rt = desktop_at(&root, state_dir.path(), 1280.);
    rt.update(|s, _| s.open_new_project());
    rt.frame(0.);
    rt.drop_files(vec![other_root.clone()], None);
    rt.frame(0.);
    assert!(
        rt.state.new_project.is_some(),
        "拖入文件夹不应绕过创建项目弹窗"
    );
    assert_eq!(rt.state.workspace_root, root);
    assert!(rt.state.hosts.parked.is_empty());

    rt.drop_files(vec![image], None);
    rt.frame(0.);
    assert!(rt.state.new_project.is_some());
    assert!(rt.state.agent_attached_images.is_empty());
}

#[test]
fn new_workspace_starts_daemon_client_for_local_remote_and_no_project() {
    let current = tempfile::tempdir().unwrap();
    let next = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let state_dir = state_dir.path().canonicalize().unwrap();
    let current_root = current.path().canonicalize().unwrap();
    let next_root = next.path().canonicalize().unwrap();
    let runtime_dir = state_dir.join("runtime");
    let missing_bin = state_dir.join("missing-harnixd.exe");

    let mut rt = desktop_at(&current_root, &state_dir, 1280.);
    rt.update(|s, _| {
        s.workspace_start = Some((runtime_dir.clone(), Some(missing_bin.clone())));
    });
    rt.state.open_local_project(next_root).unwrap();
    assert!(
        rt.state.client.is_some(),
        "新本地工作区应启动 daemon 客户端"
    );
    assert_eq!(
        rt.state.workspace_start,
        Some((runtime_dir, Some(missing_bin))),
        "新工作区应继承 workspace_start"
    );

    rt.state
        .switch_workspace_to(crate::ui::workspaces::WorkspaceKey::Remote(
            RemoteTarget::default(),
        ))
        .unwrap();
    assert!(rt.state.remote.is_some());
    assert!(
        rt.state.client.is_some(),
        "新远程工作区应启动远程 daemon 客户端"
    );
    for _ in 0..100 {
        if rt.state.snapshot.is_remote {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        rt.frame(0.016);
    }
    assert!(
        rt.state.snapshot.is_remote,
        "远程工作区应通过 start_remote 启动: {}",
        rt.state.snapshot.status_label
    );

    rt.state.enter_no_project().unwrap();
    assert!(rt.state.client.is_some(), "无项目应启动本机 daemon 客户端");
}

#[test]
fn no_project_can_send_new_session_and_keeps_unsent_draft_across_switch() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let state_dir = state_dir.path().canonicalize().unwrap();
    let mut rt = desktop_at(&root, &state_dir, 1280.);
    rt.state.enter_no_project().unwrap();
    let no_root = rt.state.workspace_root_str();

    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    rt.update(|s, _| {
        s.snapshot.connected = true;
        s.snapshot.sftp_only = false;
        s.agent_connections = vec![test_conn(
            "deepseek",
            "deepseek",
            "DeepSeek 主力",
            &["deepseek-chat"],
        )];
        s.client = Some(client);
        s.agent_prompt_input = TextEdit::new("无项目消息");
        s.trigger_agent_run();
    });
    let first = rx.next_session_turn().expect("无项目应能发送消息");
    assert_eq!(first.workspace_root, no_root);
    assert_eq!(first.prompt, "无项目消息");

    rt.update(|s, _| {
        s.agent_active_session_id = "sess-old".into();
        assert!(s.try_handle_slash_command("/new"));
        s.agent_prompt_input = TextEdit::new("第二轮");
        s.trigger_agent_run();
    });
    let second = rx.next_session_turn().expect("新建会话后应能继续发送");
    assert_eq!(second.session_id, "");
    assert_eq!(second.prompt, "第二轮");

    rt.update(|s, _| {
        s.start_new_session();
        s.agent_prompt_input = TextEdit::new("未发送草稿");
    });
    rt.frame(0.016);
    rt.state.open_local_project(root.clone()).unwrap();
    assert!(!rt.state.no_project);
    rt.state.enter_no_project().unwrap();
    assert!(rt.state.no_project);
    assert_eq!(rt.state.agent_prompt_input.text, "未发送草稿");
}

#[test]
fn no_project_reloads_saved_session_history_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let state_dir = state_dir.path().canonicalize().unwrap();

    let mut first = desktop_at(&root, &state_dir, 1280.);
    first.state.enter_no_project().unwrap();
    let saved_root = first.state.workspace_root_str();
    drop(first);

    let mut rt = desktop_at(&root, &state_dir, 1280.);
    rt.state.enter_no_project().unwrap();
    assert_eq!(rt.state.workspace_root_str(), saved_root);
    let no_root = rt.state.workspace_root_str();
    let (client, mut rx) = crate::client::DaemonClientHandle::test_connected_client_pair();
    rt.update(|s, _| {
        s.snapshot.connected = true;
        s.snapshot.sftp_only = false;
        s.client = Some(client);
        s.trigger_agent_refresh();
    });
    let list = rx.next_session_list().expect("进入无项目后应请求历史会话");
    assert_eq!(list.workspace_root, no_root);

    rt.update(|s, _| {
        s.handle_client_event(ClientEvent::AgentSessionList(
            harnix_protocol::AgentSessionListResp {
                sessions: vec![harnix_protocol::AgentSessionSummaryProto {
                    session_id: "sess-old".into(),
                    title: "无项目旧会话".into(),
                    mode: "advisor".into(),
                    role: "implementer".into(),
                    provider: "deepseek".into(),
                    model: "deepseek-chat".into(),
                    status: "completed".into(),
                    message_count: 2,
                    updated_ms: 1_700_000_000_000,
                }],
            },
        ));
    });
    rt.frame(0.016);
    assert!(rect(&rt, "session-sess-old").is_some());
    click(&mut rt, "session-sess-old");
    let (generation, get) = rx.next_session_get().expect("点击历史会话应请求内容");
    assert_eq!(get.workspace_root, no_root);
    assert_eq!(get.session_id, "sess-old");
    rt.update(|s, _| {
        s.handle_client_event(ClientEvent::AgentSessionLoaded(
            generation,
            harnix_protocol::AgentSessionGetResp {
                ok: true,
                session_json: r#"{"session_id":"sess-old","messages":[{"role":"user","content":[{"type":"text","text":"旧问题"}]},{"role":"assistant","content":[{"type":"text","text":"旧回答"}]}]}"#.into(),
                message: String::new(),
            },
        ));
    });
    rt.frame(0.016);
    assert_eq!(rt.state.agent_active_session_id, "sess-old");
    assert!(
        rt.state
            .agent_timeline
            .iter()
            .any(|entry| entry.body.contains("旧问题"))
    );
}

#[test]
fn quit_prompt_includes_dirty_tabs_from_parked_local_workspace() {
    let old = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let old_root = old.path().canonicalize().unwrap();
    let new_root = new.path().canonicalize().unwrap();
    fs::write(old.path().join("a.rs"), "disk").unwrap();
    let mut rt = desktop_at(&old_root, state_dir.path(), 1280.);
    rt.state.open_file(&old_root.join("a.rs"));
    rt.update(|s, _| {
        let tab = &mut s.tabs[0];
        tab.doc.insert_at_cursors(&mut tab.cursors, "draft-");
    });
    rt.frame(0.016);
    rt.state.open_local_project(new_root.clone()).unwrap();
    rt.frame(0.016);
    assert_eq!(rt.state.workspace_root, new_root);
    rt.update(|s, tx| {
        assert!(matches!(
            files::request_quit(s, tx),
            rune::QuitResponse::Defer
        ));
    });
    rt.frame(0.);
    assert!(rect(&rt, "dirty-save").is_some());
    click(&mut rt, "dirty-save");
    assert_eq!(
        fs::read_to_string(old.path().join("a.rs")).unwrap(),
        "draft-disk"
    );
}

#[test]
fn recent_projects_deduplicate_canonical_paths() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let canonical = root.path().canonicalize().unwrap();
    let dotted = root.path().join(".");
    assert!(
        recovery::touch_recent(state_dir.path(), Some(&dotted)).is_empty(),
        "当前项目不应出现在最近项目返回值里"
    );
    assert_eq!(
        recovery::recent_projects(state_dir.path()),
        vec![canonical.clone()],
        "recent.json 应保存规范化路径并去重"
    );

    let other = tempfile::tempdir().unwrap();
    let mut s = state();
    s.workspace_root = canonical.clone();
    s.local_root_hint = canonical.clone();
    s.files.recent = vec![
        canonical.clone(),
        dotted,
        other.path().to_path_buf(),
        other.path().join("."),
    ];
    let mut rt = runtime(s, 1280.);
    click(&mut rt, "composer-project");
    assert!(rect(&rt, "workspace-current").is_some());
    assert!(
        rect(&rt, "workspace-recent-0").is_some(),
        "其他最近项目应显示一行"
    );
    assert!(
        rect(&rt, "workspace-recent-1").is_none(),
        "等价路径不应重复显示，当前项目也不应重复出现在最近列表"
    );
}

#[test]
fn workspace_switch_keeps_running_task_and_parked_wake_state() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let second_root = second.path().canonicalize().unwrap();
    let first_root = first.path().canonicalize().unwrap();
    let mut rt = desktop_at(&first_root, state_dir.path(), 1280.);
    rt.update(|s, _| {
        s.agent_running = true;
        s.agent_active_session_id = "sess-bg".into();
        s.pty_attached = true;
    });
    let result = rt
        .state
        .switch_workspace_to(crate::ui::workspaces::WorkspaceKey::Local(
            second_root.clone(),
        ));
    assert!(result.is_ok(), "运行中的任务应能留在后台：{result:?}");
    assert_eq!(rt.state.workspace_root, second_root);
    assert!(!rt.state.agent_running);
    assert!(
        rt.state
            .hosts
            .parked
            .iter()
            .any(|s| s.agent_running && s.agent_active_session_id == "sess-bg" && s.pty_attached),
        "切走的工作区应保留运行中的任务和终端状态"
    );
    assert!(
        rt.state
            .hosts
            .parked
            .iter()
            .any(crate::ui::desktop_needs_poll_wake),
        "后台工作区有活跃任务或终端时应继续安排轮询唤醒"
    );
    rt.state
        .switch_workspace_to(crate::ui::workspaces::WorkspaceKey::Local(first_root))
        .unwrap();
    assert!(rt.state.agent_running);
    assert_eq!(rt.state.agent_active_session_id, "sess-bg");
}

#[test]
fn choose_host_failure_keeps_remote_state_and_reports_error_in_picker() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let mut rt = desktop_at(root.path(), state_dir.path(), 1280.);
    let target = RemoteTarget {
        host: "build".into(),
        remote_workspace: "/src/a".into(),
        ..Default::default()
    };
    rt.update(|s, _| {
        s.remote = Some(target.clone());
        s.snapshot.is_remote = true;
        s.snapshot.connected = true;
        s.local_root_hint = root.path().join("已删除的本地目录");
        s.ssh_details = true;
        s.terminal.page = 1;
        s.status_notice.clear();
        s.hosts.error.clear();
    });
    rt.update(|s, tx| s.choose_host(None, tx));
    assert_eq!(rt.state.remote, Some(target));
    assert!(rt.state.ssh_details, "切换失败不应重置 SSH 详情状态");
    assert_eq!(rt.state.terminal.page, 1, "切换失败不应重置终端页");
    assert!(
        !rt.state.hosts.error.is_empty(),
        "切换失败应显示在主机选择器里"
    );
    assert!(
        rt.state.status_notice.is_empty(),
        "失败原因不应只写到状态栏"
    );
}

#[test]
fn remote_reconnect_only_applies_to_idle_disconnected_remote() {
    let mut snapshot = ConnectionSnapshot::default();
    assert!(!crate::ui::workspaces::should_reconnect_remote(&snapshot));
    snapshot.is_remote = true;
    snapshot.connecting = true;
    assert!(
        !crate::ui::workspaces::should_reconnect_remote(&snapshot),
        "首次连接中的远程工作区不应再排一次重连"
    );
    snapshot.connecting = false;
    snapshot.reconnecting = true;
    assert!(!crate::ui::workspaces::should_reconnect_remote(&snapshot));
    snapshot.reconnecting = false;
    snapshot.connected = true;
    assert!(!crate::ui::workspaces::should_reconnect_remote(&snapshot));
    snapshot.connected = false;
    assert!(
        crate::ui::workspaces::should_reconnect_remote(&snapshot),
        "已断开的远程工作区恢复时才应重连"
    );
    let mut fresh = state();
    fresh.set_initial_remote(RemoteTarget {
        host: "build".into(),
        remote_workspace: "/src".into(),
        ..Default::default()
    });
    assert!(fresh.snapshot.connecting);
    assert!(
        !crate::ui::workspaces::should_reconnect_remote(&fresh.snapshot),
        "刚创建的远程工作区应由客户端首次连接处理，不应排队重连"
    );
}
