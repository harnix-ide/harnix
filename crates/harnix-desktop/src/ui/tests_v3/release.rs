//! 用临时 Git 仓库和回环 SSH 验证第一阶段日常开发流程。
#[path = "../../../../harnixd/tests/support/mock_connection.rs"]
mod mock_connection;
use super::workspace::{type_text, wait_for};
use super::*;
use crate::test_ssh::{LocalSshdFixture, PidKillGuard};
use serde_json::json;
use std::{fs, process::Command};

#[path = "../../../../harnixd/tests/support/mock_llm.rs"]
mod mock_llm;

async fn model() -> String {
    let args = json!({
        "path":"index.html","old_text":"lang=\"en\"","new_text":"lang=\"zh-CN\"",
        "summary":"把中文页面的语言声明改为简体中文"
    });
    let edit = json!({"tool_calls":[{"id":"lang","index":0,"type":"function",
        "function":{"name":"fs_edit","arguments":args.to_string()}}]});
    let reply = json!({"content":"已生成语言声明补丁，请审阅。"});
    let stream = |delta, reason| {
        let step = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".into(),
            format!("data: {step}\n\ndata: [DONE]\n\n"),
        )
    };
    mock_llm::spawn_mock_llm_capture(vec![stream(edit, "tool_calls"), stream(reply, "stop")])
        .await
        .0
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

async fn shell_check(rt: &mut Runtime<DesktopState>) {
    rt.update(|s, _| {
        s.show_tab(DrawerTab::Terminal);
        s.client.as_ref().unwrap().pty_open(PtyOpenReq {
            workspace_root: s.workspace_root_str(),
            shell: "/bin/sh".into(),
            cols: 100,
            rows: 24,
            ..Default::default()
        });
    });
    wait_for(rt, |s| s.pty_attached).await;
    rt.state.send_terminal(false,b"grep -q '^<!doctype html>' index.html && grep -q 'lang=\"zh-CN\"' index.html && echo page-ok\r".to_vec());
    wait_for(rt, |s| {
        s.terminal.grids[0]
            .screen()
            .is_some_and(|g| g.contents().lines().any(|l| l == "page-ok"))
    })
    .await;
    rt.state.send_terminal(false, b"exit\r".to_vec());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_release_edit_review_test_commit_and_deploy_over_ssh() {
    let Some(ssh) = LocalSshdFixture::start() else {
        eprintln!("跳过发布流程联调，缺少本机 sshd 或 harnixd");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let remote = ssh.dir.join("site");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&remote).unwrap();
    git(&root, &["init", "-q"]);
    for (key, value) in [
        ("user.name", "Harnix Test"),
        ("user.email", "test@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", "/dev/null"),
    ] {
        git(&root, &["config", "--local", key, value]);
    }
    let file = root.join("index.html");
    let html = "<html lang=\"en\"><title>首页</title></html>\n";
    fs::write(&file, html).unwrap();
    git(&root, &["add", "index.html"]);
    git(&root, &["commit", "-s", "-qm", "初始页面"]);
    let dir = tmp.path().join("runtime");
    mock_connection::configure_mock(&dir, "custom", &format!("{}/v1", model().await));
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (end_tx, end_rx) = tokio::sync::oneshot::channel();
    let daemon = tokio::spawn(harnixd::run_daemon_until(
        harnixd::DaemonConfig {
            runtime_dir: dir.clone(),
            exit_with_clients: false,
        },
        Some(ready_tx),
        Some(end_rx),
    ));
    ready_rx.await.unwrap();
    let mut s = DesktopState::new(
        AppMode::FullWorkspace,
        Some(WorkspaceTree::open(root.clone()).unwrap()),
        Some(DaemonClientHandle::start(dir.clone(), None)),
        false,
        Instant::now(),
    );
    s.workspace_start = Some((dir, None));
    s.open_file(&file);
    let mut rt = runtime(s, 1280.);
    wait_for(&mut rt, |s| {
        s.writer() && !s.agent_presets.is_empty() && s.agent_status.is_some()
    })
    .await;
    type_text(&mut rt, "<!doctype html>\n");
    rt.state.save_active(false);
    let edited = format!("<!doctype html>\n{html}");
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);

    rt.update(|s, _| {
        s.selected_connection_id = "custom".into();
        s.selected_model = "test".into();
        s.agent_egress_mode = "local_only".into();
        s.agent_exec_mode = "advisor".into();
        s.agent_prompt_input = TextEdit::new("把 index.html 的页面语言改成简体中文。");
    });
    rt.frame(0.016);
    click(&mut rt, "agent-send-btn");
    wait_for(&mut rt, |s| !s.agent_running && s.pending_count() == 1).await;
    let patch = review::session_patches(&rt.state)[0];
    assert_eq!(patch.rel_path, "index.html");
    assert!(patch.unified_diff.contains("zh-CN"));
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);
    click(&mut rt, "strip-review-btn");
    click(&mut rt, "review-approve");
    let expected = edited.replace("lang=\"en\"", "lang=\"zh-CN\"");
    wait_for(&mut rt, |s| {
        s.pending_count() == 0 && s.tabs[0].doc.export_string() == expected
    })
    .await;
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    shell_check(&mut rt).await;

    rt.update(|s, _| {
        s.activate_tab(DrawerTab::Git);
    });
    wait_for(&mut rt, |s| {
        s.git_status
            .as_ref()
            .is_some_and(|g| g.entries.iter().any(|e| e.path == "index.html"))
    })
    .await;
    let idx = rt
        .state
        .git_status
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .position(|e| e.path == "index.html")
        .unwrap();
    click(&mut rt, &format!("git-stage-one-{idx}"));
    wait_for(&mut rt, |s| {
        s.git_status
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .any(|e| e.path == "index.html" && !e.staged.is_empty())
    })
    .await;
    rt.update(|s, _| {
        s.git_signoff = true;
        s.git_commit_input = TextEdit::new("修正首页文档类型和语言");
    });
    rt.frame(0.016);
    click(&mut rt, "git-commit-btn");
    wait_for(&mut rt, |s| {
        s.git_status
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .all(|e| e.path != "index.html")
    })
    .await;
    assert_eq!(git(&root, &["show", "HEAD:index.html"]), expected);
    assert_eq!(
        git(&root, &["diff", "--name-only", "HEAD^", "HEAD"]).trim(),
        "index.html"
    );
    assert!(
        git(&root, &["log", "-1", "--format=%B"])
            .contains("Signed-off-by: Harnix Test <test@example.invalid>")
    );

    rt.update(|s, _| {
        s.switch_workspace(Some(RemoteTarget {
            host: ssh.host_alias.clone(),
            remote_workspace: remote.display().to_string(),
            ssh_config: Some(ssh.ssh_config.clone()),
            remote_runtime_dir: Some(ssh.dir.join("rt").display().to_string()),
            remote_server_bin: Some(ssh.remote_harnixd.display().to_string()),
            ..Default::default()
        }))
        .unwrap();
    });
    wait_for(&mut rt, DesktopState::writer).await;
    let remote_daemon = PidKillGuard(rt.state.snapshot.server_pid.unwrap());
    rt.update(|s, _| {
        s.activate_tab(DrawerTab::Transfer);
        s.transfer_local_input = TextEdit::new(file.to_str().unwrap());
        s.transfer_remote_input = TextEdit::new("index.html");
    });
    for _ in 0..32 {
        rt.frame(0.016);
    }
    click(&mut rt, "xfer-up-btn");
    wait_for(&mut rt, |_| {
        fs::read_to_string(remote.join("index.html")).is_ok_and(|t| t == expected)
    })
    .await;
    shell_check(&mut rt).await;
    drop(rt);
    drop(remote_daemon);
    end_tx.send(()).unwrap();
    daemon.await.unwrap().unwrap();
}
