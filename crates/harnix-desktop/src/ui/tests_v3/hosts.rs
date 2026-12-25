use super::*;

#[test]
fn ssh_hosts_open_picker_and_switch_on_narrow_screens() {
    for width in [390., 1280.] {
        let mut s = state();
        s.show_tab(DrawerTab::Remote);
        let mut rt = runtime(s, width);
        click(&mut rt, "ssh-host-picker");
        click(&mut rt, "ssh-add");
        for key in [
            "ssh-alias",
            "ssh-address",
            "ssh-user",
            "ssh-port",
            "ssh-jump",
            "ssh-workspace",
            "ssh-config",
            "ssh-save",
        ] {
            let [x, y, w, h] = bounds(&rt, key);
            assert!(
                x >= 0. && x + w <= width + 1. && y >= 0. && y + h <= 800. && h >= 20.,
                "{key} {x} {y} {w} {h}"
            );
        }
        click(&mut rt, "ssh-cancel");
        click(&mut rt, "ssh-local");
        assert!(!rt.state.snapshot.is_remote);
        assert!(rt.state.dialog.is_none());
    }
}

#[cfg(unix)]
#[test]
fn ssh_hosts_keep_shells_and_route_writes_to_the_original_workspace() {
    use crate::test_ssh::{LocalSshdFixture, PidKillGuard};
    use std::fs;
    fn wait(s: &mut DesktopState, ready: impl Fn(&DesktopState) -> bool) {
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            poll_connection(s, None);
            for other in &mut s.hosts.parked {
                poll_connection(other, None);
            }
            if ready(s) {
                return;
            }
            assert!(
                Instant::now() < until,
                "等待超时 {} {} {:?}",
                s.snapshot.status_label,
                s.status_notice,
                s.terminal.grids[0].screen().map(vt100::Screen::contents)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn shell(s: &mut DesktopState, target: &RemoteTarget) -> PidKillGuard {
        s.switch_workspace(Some(target.clone())).unwrap();
        wait(s, |s| s.snapshot.connected);
        let guard = PidKillGuard(s.snapshot.server_pid.unwrap());
        s.client.as_ref().unwrap().pty_open(PtyOpenReq {
            workspace_root: s.workspace_root_str(),
            cols: 100,
            rows: 28,
            shell: "/bin/sh".into(),
            ..Default::default()
        });
        wait(s, |s| s.writer() && s.pty_attached);
        guard
    }
    fn has(s: &DesktopState, pane: usize, needle: &str) -> bool {
        s.terminal.grids[pane]
            .screen()
            .is_some_and(|g| g.contents().lines().any(|line| line == needle))
    }
    let Some(server) = LocalSshdFixture::start() else {
        eprintln!("跳过 SSH 联调，缺少可用的本机 sshd 或 harnixd");
        return;
    };
    let second = LocalSshdFixture::start().expect("启动第二台回环 SSH 服务");
    let target = |server: &LocalSshdFixture, host: &str, dir: &str| {
        let path = server.dir.join(dir);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("same.txt"), dir).unwrap();
        RemoteTarget {
            host: host.to_owned(),
            remote_workspace: path.display().to_string(),
            ssh_config: Some(server.ssh_config.clone()),
            remote_runtime_dir: Some(server.dir.join(format!("rt-{dir}")).display().to_string()),
            remote_server_bin: Some(server.remote_harnixd.display().to_string()),
            ..Default::default()
        }
    };
    let a = target(&server, &server.host_alias, "a");
    let b = target(&second, &second.jump_alias, "b");
    let rejected = RemoteTarget {
        ssh_config: Some(server.bad_ssh_config.clone()),
        ..a.clone()
    };
    assert!(crate::sftp::sftp_list_dir(&rejected, &a.remote_workspace).is_err());
    let mut s = state();
    s.workspace_start = Some((server.dir.join("local"), None));
    let first_daemon = shell(&mut s, &a);
    let id = s.pty_session_id;
    s.send_terminal(false, b"export LABEL=one; echo $LABEL\r".to_vec());
    wait(&mut s, |s| has(s, 0, "one"));
    s.toggle_split();
    wait(&mut s, |s| s.terminal.split.is_some());
    let split = s.terminal.split;
    s.send_terminal(true, b"export LABEL=other; echo $LABEL\r".to_vec());
    wait(&mut s, |s| has(s, 1, "other"));
    s.pty_cmd_input = TextEdit::new("touch should-not-run");
    s.terminal.input = TextEdit::new("touch split-should-not-run");
    use crate::remote::TransferAction;
    let payload = server.dir.join("payload");
    fs::write(&payload, vec![0x37; 256 * 1024]).unwrap();
    let upload = s.client.as_ref().unwrap().request_transfer_upload(
        payload,
        s.workspace_root_str(),
        "queued".into(),
    );
    upload.action.send(TransferAction::Pause).unwrap();
    wait(&mut s, |_| upload.progress.borrow().1 != 0);
    s.jump_to_file_location("same.txt", 0, 0, None);
    wait(&mut s, |s| s.tabs.len() == 1);
    let tab = &mut s.tabs[0];
    tab.doc.insert_at_cursors(&mut tab.cursors, "edited-");
    s.save_active(false);
    s.send_terminal(false, b"echo background-$LABEL\r".to_vec());
    let second_daemon = shell(&mut s, &b);
    assert_ne!(first_daemon.0, second_daemon.0);
    assert!(s.tabs.is_empty());
    assert!(s.pty_cmd_input.text.is_empty());
    s.send_terminal(false, b"export LABEL=two; echo $LABEL\r".to_vec());
    wait(&mut s, |s| has(s, 0, "two"));
    s.pty_cmd_input = TextEdit::new("draft B");
    assert!(!has(&s, 0, "background-one"));
    s.switch_workspace(Some(a.clone())).unwrap();
    wait(&mut s, |s| {
        !s.tabs[0].doc.is_dirty() && has(s, 0, "background-one")
    });
    assert_eq!(
        fs::read_to_string(server.dir.join("a/same.txt")).unwrap(),
        "edited-a"
    );
    assert_eq!(
        fs::read_to_string(second.dir.join("b/same.txt")).unwrap(),
        "b"
    );
    assert_eq!(s.pty_session_id, id);
    assert_eq!(s.terminal.split, split);
    s.disconnect_remote();
    wait(&mut s, |s| !s.snapshot.connected);
    s.client.as_ref().unwrap().reconnect();
    wait(&mut s, |s| {
        s.writer() && s.pty_attached && s.terminal.split == split
    });
    assert_eq!(s.pty_session_id, id);
    assert_eq!(s.pty_cmd_input.text, "touch should-not-run");
    assert_eq!(s.terminal.input.text, "touch split-should-not-run");
    s.send_terminal(false, b"echo again-$LABEL\r".to_vec());
    s.send_terminal(true, b"echo split-$LABEL\r".to_vec());
    wait(&mut s, |s| {
        has(s, 0, "again-one") && has(s, 1, "split-other")
    });
    s.client.as_ref().unwrap().interrupt_tunnel();
    wait(&mut s, |s| !s.pty_attached);
    wait(&mut s, |s| {
        s.writer() && s.pty_attached && s.terminal.split == split
    });
    s.send_terminal(false, b"echo automatic-$LABEL\r".to_vec());
    wait(&mut s, |s| has(s, 0, "automatic-one"));
    assert_eq!(s.pty_cmd_input.text, "touch should-not-run");
    assert_eq!(s.terminal.input.text, "touch split-should-not-run");
    assert!(!server.dir.join("a/queued").exists());
    upload.action.send(TransferAction::Run).unwrap();
    wait(&mut s, |s| !s.transfer_history.is_empty());
    assert_eq!(
        fs::metadata(server.dir.join("a/queued"))
            .unwrap_or_else(|_| panic!("{:?}", s.transfer_history))
            .len(),
        256 * 1024
    );
    assert!(!second.dir.join("b/queued").exists());
    assert!(!server.dir.join("a/should-not-run").exists());
    assert!(!server.dir.join("a/split-should-not-run").exists());
    s.switch_workspace(Some(b)).unwrap();
    assert!(has(&s, 0, "two"));
    assert_eq!(s.pty_cmd_input.text, "draft B");
    assert!(s.transfer_history.is_empty());
    eprintln!("已通过两条本机 SSH 隧道验证终端、分屏和文件写回");
}

#[test]
fn ssh_hosts_edit_search_persist_and_keep_the_old_destination() {
    use rune::Mods;
    fn type_text(rt: &mut Runtime<DesktopState>, text: &str) {
        rt.key(KeyEvent {
            key: Key::Text(text.into()),
            mods: Mods::NONE,
        });
        rt.frame(0.016);
    }
    let dir = tempfile::tempdir().unwrap();
    let mut s = state();
    s.enable_hosts(dir.path());
    s.pty_cmd_input = TextEdit::new("never save me");
    s.connection_editor = Some(ConnectionEditor {
        connection_id: None,
        kind: "openai".into(),
        kind_locked: false,
        name: TextEdit::new("草稿"),
        base_url: TextEdit::new("https://draft.example/v1"),
        api_key: TextEdit::new("my-secret").secure(),
        clear_key_confirm: false,
        delete_confirm: false,
        error: String::new(),
    });
    let mut rt = runtime(s, 1280.);
    click(&mut rt, "composer-host-pill");
    click(&mut rt, "ssh-add");
    click(&mut rt, "ssh-save");
    assert!(rect(&rt, "ssh-error").is_some());
    for (field, text) in [
        ("ssh-alias", "Dev"),
        ("ssh-address", "dev.local"),
        ("ssh-user", "alice"),
        ("ssh-jump", "bob@bastion:2222"),
    ] {
        click(&mut rt, field);
        type_text(&mut rt, text);
    }
    click(&mut rt, "ssh-save");
    let json = std::fs::read_to_string(dir.path().join("ssh-hosts.json")).unwrap();
    assert!(!json.contains("never save me") && !json.contains("my-secret"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            dir.path()
                .join("ssh-hosts.json")
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
    let mut s = state();
    s.enable_hosts(dir.path());
    let mut rt = runtime(s, 390.);
    rt.update(|s, tx| s.open_hosts(Some(tx)));
    rt.frame(0.016);
    click(&mut rt, "ssh-search");
    type_text(&mut rt, "ALICE");
    assert!(rect(&rt, "ssh-connect-0").is_some());
    type_text(&mut rt, "-other");
    assert!(rect(&rt, "ssh-connect-0").is_none());
    click(&mut rt, "ssh-close");
    rt.update(|s, tx| s.open_hosts(Some(tx)));
    rt.frame(0.016);
    click(&mut rt, "ssh-connect-0");
    let a = rt.state.remote.clone().unwrap();
    assert_eq!(a.host, "alice@dev.local");
    assert_eq!(
        a.extra_ssh_args,
        ["-o", "Port=22", "-o", "ProxyJump=bob@bastion:2222"]
    );
    assert_eq!(rt.state.workspace_root_str(), ".");
    rt.state.pty_cmd_input = TextEdit::new("draft-one");
    click(&mut rt, "ssh-host-picker");
    click(&mut rt, "ssh-edit-0");
    click(&mut rt, "ssh-port");
    type_text(&mut rt, "2");
    click(&mut rt, "ssh-save");
    assert_eq!(rt.state.remote.as_ref(), Some(&a));
    click(&mut rt, "ssh-connect-0");
    assert_ne!(rt.state.remote.as_ref(), Some(&a));
    assert!(rt.state.pty_cmd_input.text.is_empty());
    click(&mut rt, "ssh-host-picker");
    click(&mut rt, "ssh-connect-1");
    assert_eq!(rt.state.remote.as_ref(), Some(&a));
    assert_eq!(rt.state.pty_cmd_input.text, "draft-one");
}

#[test]
fn ssh_hosts_same_address_isolates_scroll_drafts_and_quit_prompt() {
    let mut s = state();
    let a = RemoteTarget {
        host: "build".into(),
        remote_workspace: "/src/a".into(),
        ..Default::default()
    };
    let b = RemoteTarget {
        remote_workspace: "/src/b".into(),
        ..a.clone()
    };
    s.switch_workspace(Some(a.clone())).unwrap();
    s.snapshot.connected = true;
    s.handle_client_event(ClientEvent::PtyOpened(PtyOpenResp {
        session_id: 1,
        scrollback: "line\r\n".repeat(100).into_bytes(),
        ..Default::default()
    }));
    s.terminal.grids[0].scroll(220.);
    s.pty_cmd_input = TextEdit::new("draft-a");
    s.transfer_remote_input = TextEdit::new("out-a");
    s.transfer_history.push("finished-a".into());
    s.agent_prompt_input = TextEdit::new("ask-a");
    s.handle_client_event(ClientEvent::FsRead {
        rel_path: "same.txt".into(),
        resp: harnix_protocol::FsReadResp {
            content: b"file-a".to_vec(),
            ..Default::default()
        },
    });
    let tab = &mut s.tabs[0];
    tab.doc.insert_at_cursors(&mut tab.cursors, "unsaved-");
    s.switch_workspace(Some(b.clone())).unwrap();
    assert!(s.pty_cmd_input.text.is_empty());
    assert!(s.agent_prompt_input.text.is_empty());
    assert!(s.transfer_history.is_empty());
    assert!(s.tabs.is_empty());
    s.handle_client_event(ClientEvent::PtyOpened(PtyOpenResp {
        session_id: 1,
        scrollback: b"only b".to_vec(),
        ..Default::default()
    }));
    let mut rt = runtime(s, 1280.);
    rt.update(|s, tx| {
        assert!(matches!(
            files::request_quit(s, tx),
            rune::QuitResponse::Defer
        ));
    });
    rt.frame(0.016);
    click(&mut rt, "dirty-cancel");
    assert_eq!(rt.state.remote, Some(b));
    assert_eq!(
        rt.state.terminal.grids[0].screen().unwrap().contents(),
        "only b"
    );
    rt.state.switch_workspace(Some(a)).unwrap();
    assert_eq!(
        rt.state.terminal.grids[0].screen().unwrap().scrollback(),
        10
    );
    assert_eq!(rt.state.pty_cmd_input.text, "draft-a");
    assert_eq!(rt.state.transfer_remote_input.text, "out-a");
    assert_eq!(rt.state.transfer_history, ["finished-a"]);
    assert_eq!(rt.state.agent_prompt_input.text, "ask-a");
    assert_eq!(rt.state.tabs[0].doc.export_string(), "unsaved-file-a");
}
