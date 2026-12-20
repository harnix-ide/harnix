use super::*;
use rune::Mods;

type Desktop = Runtime<DesktopState>;

fn contents(s: &DesktopState, pane: usize) -> String {
    s.terminal.grids[pane]
        .screen()
        .map_or_else(String::new, vt100::Screen::contents)
}

async fn wait_for(rt: &mut Desktop, condition: impl Fn(&DesktopState) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        rt.update(|s, tx| {
            poll_desktop(s, 0., tx);
        });
        rt.frame(0.016);
        if condition(&rt.state) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等待终端超时，{}，主屏 {:?}，分屏 {:?}",
            rt.state.status_notice,
            contents(&rt.state, 0),
            contents(&rt.state, 1)
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn press(rt: &mut Desktop, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::NONE,
    });
    rt.frame(0.016);
}

fn line(rt: &mut Desktop, cmd: &str) {
    press(rt, Key::Text(cmd.into()));
    press(rt, Key::Enter);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_live_input_split_resize_and_interrupt() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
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
    let mut s = state();
    s.initial_sync_sent = true;
    s.workspace_root = tmp.path().to_path_buf();
    s.client = Some(DaemonClientHandle::start(runtime_dir, None));
    s.show_tab(DrawerTab::Terminal);
    let mut rt = runtime(s, 1280.);
    wait_for(&mut rt, |s| s.snapshot.connected).await;
    let req = PtyOpenReq {
        workspace_root: rt.state.workspace_root_str(),
        shell: "/bin/sh".into(),
        cols: 100,
        rows: 24,
        ..Default::default()
    };
    rt.state.client.as_ref().unwrap().pty_open(req.clone());
    wait_for(&mut rt, |s| s.pty_attached).await;
    click(&mut rt, "pty-screen");
    assert!(rect(&rt, "pty-ime-caret").is_some());
    press(&mut rt, Key::Text("echo primary".into()));
    wait_for(&mut rt, |s| contents(s, 0).contains("echo primary")).await;
    press(&mut rt, Key::Enter);
    wait_for(&mut rt, |s| contents(s, 0).lines().any(|l| l == "primary")).await;
    let before = rt.state.terminal.grids[0].dimensions();
    rt.state.client.as_ref().unwrap().pty_split(Some(req));
    wait_for(&mut rt, |s| s.terminal.split.is_some()).await;
    click(&mut rt, "pty-screen-split");
    line(&mut rt, "echo secondary");
    wait_for(&mut rt, |s| {
        contents(s, 1).lines().any(|l| l == "secondary")
    })
    .await;
    assert!(!contents(&rt.state, 0).contains("secondary"));
    assert!(rt.state.terminal.grids[0].dimensions().1 < before.1);
    rt.set_viewport((1520., 980.), 1.);
    rt.frame(0.016);
    rt.frame(0.016);
    for (pane, key) in terminal::KEYS.iter().enumerate() {
        click(&mut rt, key);
        let (cols, rows) = rt.state.terminal.grids[pane].dimensions();
        line(&mut rt, "stty size");
        wait_for(&mut rt, |s| {
            contents(s, pane).contains(&format!("{rows} {cols}"))
        })
        .await;
    }
    line(&mut rt, "echo running; cat");
    wait_for(&mut rt, |s| contents(s, 1).lines().any(|l| l == "running")).await;
    rt.key(KeyEvent {
        key: Key::Text("c".into()),
        mods: Mods {
            ctrl: true,
            ..Mods::NONE
        },
    });
    line(&mut rt, "echo resumed");
    wait_for(&mut rt, |s| contents(s, 1).lines().any(|l| l == "resumed")).await;
    if Path::new("/bin/bash").is_file() {
        std::fs::write(tmp.path().join("hx-completion.txt"), "ok").unwrap();
        line(
            &mut rt,
            "HISTFILE=/dev/null PS1='hx> ' exec /bin/bash --norc --noprofile",
        );
        wait_for(&mut rt, |s| contents(s, 1).ends_with("hx> ")).await;
        press(&mut rt, Key::Text("echo hx-comp".into()));
        press(&mut rt, Key::Tab);
        wait_for(&mut rt, |s| {
            contents(s, 1).contains("echo hx-completion.txt")
        })
        .await;
        press(&mut rt, Key::Enter);
        wait_for(&mut rt, |s| {
            contents(s, 1).lines().any(|l| l == "hx-completion.txt")
        })
        .await;
        press(&mut rt, Key::Up);
        wait_for(&mut rt, |s| {
            contents(s, 1).matches("echo hx-completion.txt").count() >= 2
        })
        .await;
        press(&mut rt, Key::Enter);
    }
    if Path::new("/usr/bin/vim").is_file() {
        click(&mut rt, "pty-screen");
        line(&mut rt, "/usr/bin/vim -Nu NONE -i NONE -n -X note.txt");
        wait_for(&mut rt, |s| {
            s.terminal.grids[0].screen().unwrap().alternate_screen()
        })
        .await;
        press(&mut rt, Key::Text("iHarnix".into()));
        wait_for(&mut rt, |s| contents(s, 0).contains("Harnix")).await;
        press(&mut rt, Key::Escape);
        line(&mut rt, ":wq");
        wait_for(&mut rt, |s| {
            !s.terminal.grids[0].screen().unwrap().alternate_screen()
        })
        .await;
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("note.txt")).unwrap(),
            "Harnix\n"
        );
    }
    drop(rt);
    end_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}
