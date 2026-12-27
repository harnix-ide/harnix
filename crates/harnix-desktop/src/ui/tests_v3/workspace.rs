use super::*;
use rune::Mods;
use std::fs;

type Desktop = Runtime<DesktopState>;

pub(super) async fn wait_for(rt: &mut Desktop, condition: impl Fn(&DesktopState) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        rt.update(|s, tx| {
            poll_desktop(s, 0., tx);
        });
        rt.frame(0.016);
        if condition(&rt.state) {
            for _ in 0..32 {
                rt.frame(0.016);
            }
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等待超时，{}，{}，{:?}",
            rt.state.snapshot.status_label,
            rt.state.status_notice,
            rt.state.access.state
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn request_pending(s: &DesktopState) -> bool {
    s.access.state.as_ref().is_some_and(|v| v.ticket != 0)
}

pub(super) fn type_text(rt: &mut Desktop, text: &str) {
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: Mods::NONE,
    });
    rt.frame(0.016);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_control_two_windows_exchange_and_recover_on_disconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let project = tmp.path().join("project");
    fs::create_dir(&project).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&project)
            .status()
            .unwrap()
            .success()
    );
    let path = project.join("same.txt");
    fs::write(&path, "disk").unwrap();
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
    let open = || {
        let mut s = DesktopState::new(
            AppMode::FullWorkspace,
            Some(WorkspaceTree::open(project.clone()).unwrap()),
            Some(DaemonClientHandle::start(runtime_dir.clone(), None)),
            false,
            Instant::now(),
        );
        s.open_file(&path);
        assert!(!s.writer());
        runtime(s, 1280.)
    };
    let mut first = open();
    wait_for(&mut first, DesktopState::writer).await;
    let mut second = open();
    wait_for(&mut second, |s| s.access.state.is_some()).await;
    assert!(!second.state.writer());
    type_text(&mut second, "no");
    assert_eq!(second.state.tabs[0].doc.export_string(), "disk");
    second.state.agent_prompt_input = TextEdit::new("保留草稿");
    second.state.trigger_agent_run();
    assert_eq!(second.state.agent_prompt_input.text, "保留草稿");
    assert!(!second.state.agent_running);
    type_text(&mut first, "one-");
    first.state.save_active(false);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "one-disk",
        "{}",
        first.state.status_notice
    );
    wait_for(&mut second, |s| s.tabs[0].doc.export_string() == "one-disk").await;
    click(&mut second, "composer-lease-request");
    wait_for(&mut first, request_pending).await;
    wait_for(&mut second, request_pending).await;
    let [x, _, width, _] = bounds(&first, "composer-lease-deny");
    let [left, _, card_width, _] = bounds(&first, "composer-card");
    assert!(
        x + width <= left + card_width,
        "交接按钮超出输入栏 {x} {width}"
    );
    click(&mut first, "composer-lease-deny");
    wait_for(&mut first, |s| !request_pending(s)).await;
    wait_for(&mut second, |s| !request_pending(s)).await;
    assert!(!second.state.writer());
    second.update(|s, _| {
        s.show_tab(DrawerTab::Remote);
    });
    for _ in 0..32 {
        second.frame(0.016);
    }
    click(&mut second, "ssh-lease-request");
    wait_for(&mut first, request_pending).await;
    type_text(&mut first, "draft");
    let draft = first.state.tabs[0].doc.export_string();
    assert!(first.state.tabs[0].doc.is_dirty());
    click(&mut first, "composer-lease-accept");
    wait_for(&mut second, DesktopState::writer).await;
    // 旧窗口还没处理推送，本机保存仍要向服务端核对。
    assert!(first.state.writer());
    first.state.save_active(true);
    assert_eq!(fs::read_to_string(&path).unwrap(), "one-disk");
    wait_for(&mut first, |s| !s.writer()).await;
    second.update(|s, _| {
        s.show_tab(DrawerTab::Files);
    });
    second.frame(0.016);
    type_text(&mut second, "two-");
    second.state.save_active(false);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "two-one-disk",
        "{}",
        second.state.status_notice
    );
    wait_for(&mut first, |s| s.conflict_prompt.is_some()).await;
    assert_eq!(first.state.tabs[0].doc.export_string(), draft);
    drop(second);
    wait_for(&mut first, |s| {
        s.access.state.as_ref().is_some_and(|v| v.writer_id == 0)
    })
    .await;
    assert!(!first.state.writer());
    click(&mut first, "composer-lease-request");
    wait_for(&mut first, DesktopState::writer).await;
    // 通过右上角悬浮窗「环境信息 -> 让出为只读」主动释放控制权，未保存的草稿仍在。
    if first.state.drawer_open || !first.state.subagent_dock_open {
        click(&mut first, "subagent-dock-toggle");
    }
    click(&mut first, "corner-sec-env");
    click(&mut first, "corner-env-toggle-access");
    wait_for(&mut first, |s| {
        s.access
            .state
            .as_ref()
            .is_some_and(|state| state.writer_id == 0)
    })
    .await;
    assert_eq!(first.state.tabs[0].doc.export_string(), draft);
    drop(first);
    end_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_control_ssh_refreshes_other_tabs_and_keeps_unsaved_edits() {
    use crate::test_ssh::{LocalSshdFixture, PidKillGuard};
    let Some(ssh) = LocalSshdFixture::start() else {
        eprintln!("跳过双客户端 SSH 联调，缺少本机 sshd 或 harnixd");
        return;
    };
    let project = ssh.dir.join("project");
    fs::create_dir(&project).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&project)
            .status()
            .unwrap()
            .success()
    );
    fs::write(project.join("same.txt"), "disk").unwrap();
    fs::write(project.join("other.txt"), "unrelated").unwrap();
    let open = || {
        let mut s = state();
        s.workspace_start = Some((ssh.dir.join("local"), None));
        s.switch_workspace(Some(RemoteTarget {
            host: ssh.host_alias.clone(),
            remote_workspace: project.display().to_string(),
            ssh_config: Some(ssh.ssh_config.clone()),
            remote_runtime_dir: Some(ssh.dir.join("rt").display().to_string()),
            remote_server_bin: Some(ssh.remote_harnixd.display().to_string()),
            ..Default::default()
        }))
        .unwrap();
        runtime(s, 1280.)
    };
    let mut first = open();
    wait_for(&mut first, DesktopState::writer).await;
    let server = PidKillGuard(first.state.snapshot.server_pid.unwrap());
    let mut second = open();
    wait_for(&mut second, |s| s.access.state.is_some()).await;
    assert_eq!(second.state.snapshot.server_pid, Some(server.0));
    assert!(!second.state.writer());
    for rt in [&mut first, &mut second] {
        rt.state.jump_to_file_location("same.txt", 0, 0, None);
        wait_for(rt, |s| s.tabs.len() == 1).await;
    }
    second.state.jump_to_file_location("other.txt", 0, 0, None);
    wait_for(&mut second, |s| s.tabs.len() == 2).await;
    type_text(&mut first, "changed-");
    first.state.save_active(false);
    wait_for(&mut first, |s| !s.tabs[0].doc.is_dirty()).await;
    wait_for(&mut second, |s| {
        s.tabs[0].doc.export_string() == "changed-disk"
    })
    .await;
    assert_eq!(second.state.active_tab, 1);
    type_text(&mut first, "mine-");
    let draft = first.state.tabs[0].doc.export_string();
    click(&mut second, "composer-lease-request");
    wait_for(&mut first, request_pending).await;
    click(&mut first, "composer-lease-accept");
    wait_for(&mut second, DesktopState::writer).await;
    wait_for(&mut first, |s| !s.writer()).await;
    let old = first.state.access.state.as_ref().unwrap().revision;
    second.update(|s, _| s.active_tab = 0);
    type_text(&mut second, "new-");
    second.state.save_active(false);
    wait_for(&mut second, |s| !s.tabs[0].doc.is_dirty()).await;
    wait_for(&mut first, |s| {
        s.access.state.as_ref().unwrap().revision > old
            && s.status_notice.contains("已保留你的草稿")
    })
    .await;
    assert_eq!(first.state.tabs[0].doc.export_string(), draft);
    assert_eq!(
        fs::read_to_string(project.join("same.txt")).unwrap(),
        "new-changed-disk"
    );
    drop(second);
    drop(first);
    drop(server);
}

#[test]
fn workspace_control_actions_fit_the_composer_in_both_languages() {
    for width in [390., 950., 1280.] {
        for locale in [Locale::ZhCn, Locale::EnUs] {
            for (writer_id, requester_id, action) in
                [(1, 2, "deny"), (2, 0, "request"), (2, 1, "cancel")]
            {
                let mut s = state();
                s.locale = locale;
                s.snapshot.connected = true;
                s.access = access::Access::new(true);
                s.access.state = Some(harnix_protocol::WorkspaceAccess {
                    client_id: 1,
                    writer_id,
                    requester_id,
                    ticket: u64::from(requester_id != 0),
                    requested_root: "/projects/a/very/long/path/to/the/requested/workspace".into(),
                    ..Default::default()
                });
                let mut rt = runtime(s, width);
                let [left, _, w, _] = bounds(&rt, "composer-card");
                let [x, _, bw, _] = bounds(&rt, &format!("composer-lease-{action}"));
                assert!(
                    x >= left && x + bw <= left + w + 1.,
                    "{width} {action} {left} {w} {x} {bw}"
                );
                if writer_id != 1 {
                    click(&mut rt, "starter-0");
                    assert!(rt.state.agent_prompt_input.text.is_empty());
                }
            }
        }
    }
}
