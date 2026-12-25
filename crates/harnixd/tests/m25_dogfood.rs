//! M2.5 内部 dogfood 端到端验收测试：用 Harnix 自己的服务端链路检索、构建、测试、Git 签名提交与分析 Harnix 源码。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    ControlEnvelope, EndpointKind, GitActionReq, GitStatusReq, LspDocSyncReq, LspEnsureReq,
    LspQueryReq, MuxClient, MuxStream, PtyFrame, PtyKillReq, PtyListReq, PtyOpenReq, PtyOpenResp,
    RuntimeInfo, SearchReq, StreamKind, TOKEN_FILENAME, control_envelope, pty_frame, read_frame,
    write_frame,
};
use harnixd::{DaemonConfig, run_daemon_until};

fn unique_test_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    base.join(format!("hx-m25-{label}-{}-{nanos}", std::process::id()))
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn harnix_repo_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .canonicalize()
        .expect("canonical workspace root")
}

async fn spawn_test_daemon(
    runtime_dir: &Path,
) -> (
    MuxClient,
    MuxStream,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let rt_clone = runtime_dir.to_path_buf();
    let server = tokio::spawn(async move {
        run_daemon_until(
            DaemonConfig {
                runtime_dir: rt_clone,
                exit_with_clients: false,
            },
            Some(ready_tx),
            Some(shutdown_rx),
        )
        .await
    });

    let info: RuntimeInfo = ready_rx.await.expect("daemon ready");
    let token = fs::read_to_string(runtime_dir.join(TOKEN_FILENAME))
        .expect("token file")
        .trim()
        .to_string();

    let mux = match info.endpoint_kind {
        EndpointKind::UnixSocket => {
            #[cfg(unix)]
            {
                let stream = tokio::net::UnixStream::connect(&info.endpoint)
                    .await
                    .expect("connect uds");
                MuxClient::connect(stream)
            }
            #[cfg(not(unix))]
            panic!("unix socket unsupported");
        }
        EndpointKind::TcpLoopback => {
            let stream = tokio::net::TcpStream::connect(&info.endpoint)
                .await
                .expect("connect tcp");
            MuxClient::connect(stream)
        }
    };

    let (ctrl, hello) = mux
        .open_control_and_hello("m25-dogfood-client", "0.1.0", &token)
        .await
        .expect("hello succeeds");
    assert!(hello.accepted);
    (mux, ctrl, shutdown_tx, server)
}

async fn rpc(
    ctrl: &mut MuxStream,
    id: &mut u64,
    payload: control_envelope::Payload,
) -> control_envelope::Payload {
    *id += 1;
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        ctrl,
        &ControlEnvelope {
            id: *id,
            payload: Some(payload),
        },
        &mut wbuf,
    )
    .await
    .expect("write rpc");
    let resp: ControlEnvelope = read_frame(ctrl, &mut rbuf)
        .await
        .expect("read rpc")
        .expect("rpc envelope");
    resp.payload.expect("payload")
}

#[tokio::test]
async fn dogfood_search_and_git_on_harnix_repo() {
    let rt_dir = unique_test_dir("search-git-rt");
    let tmp_git = unique_test_dir("signed-git");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(tmp_git.clone());
    let repo_root = harnix_repo_root();
    let repo_str = repo_root.to_string_lossy().into_owned();

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 0u64;

    // 1. 检索 Harnix 自身源码中的核心结构（LineMap 与 DesktopState）
    let s1 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::SearchReq(SearchReq {
            workspace_root: repo_str.clone(),
            query: "pub struct LineMap".into(),
            regex: false,
            case_sensitive: true,
            respect_gitignore: true,
            file_glob: "*.rs".into(),
            max_results: 20,
        }),
    )
    .await
    {
        control_envelope::Payload::SearchResp(r) => r,
        other => panic!("search LineMap: {other:?}"),
    };
    assert!(
        s1.matches
            .iter()
            .any(|m| m.file == "crates/harnix-core/src/lib.rs"),
        "expected match in harnix-core/src/lib.rs, got {:?}",
        s1.matches
    );

    let s2 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::SearchReq(SearchReq {
            workspace_root: repo_str.clone(),
            query: "pub struct DesktopState".into(),
            regex: false,
            case_sensitive: true,
            respect_gitignore: true,
            file_glob: "*.rs".into(),
            max_results: 20,
        }),
    )
    .await
    {
        control_envelope::Payload::SearchResp(r) => r,
        other => panic!("search DesktopState: {other:?}"),
    };
    assert!(
        s2.matches
            .iter()
            .any(|m| m.file == "crates/harnix-desktop/src/ui.rs"),
        "expected match in harnix-desktop/src/ui.rs, got {:?}",
        s2.matches
    );

    // 2. 在真实 Harnix 仓库读取分支、状态与提交历史
    let st = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitStatusReq(GitStatusReq {
            workspace_root: repo_str.clone(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitStatusResp(r) => r,
        other => panic!("git status: {other:?}"),
    };
    assert!(st.is_repo);
    assert!(!st.branch.is_empty());

    let br = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitActionReq(GitActionReq {
            workspace_root: repo_str.clone(),
            action: "branches".into(),
            paths: Vec::new(),
            arg: String::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitActionResp(r) => r,
        other => panic!("git branches: {other:?}"),
    };
    assert!(br.ok && br.branches.iter().any(|b| b == "main"));

    let log_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitActionReq(GitActionReq {
            workspace_root: repo_str,
            action: "log".into(),
            paths: Vec::new(),
            arg: String::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitActionResp(r) => r,
        other => panic!("git log: {other:?}"),
    };
    assert!(log_resp.ok && !log_resp.commits.is_empty());

    // 3. 验证 commit_signed 生成 DCO Signed-off-by 签名提交
    fs::create_dir_all(&tmp_git).expect("tmp git dir");
    assert!(
        Command::new("git")
            .arg("init")
            .current_dir(&tmp_git)
            .status()
            .expect("git init")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.name", "Harnix Dogfood"])
            .current_dir(&tmp_git)
            .status()
            .expect("git name")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.email", "dogfood@harnix.local"])
            .current_dir(&tmp_git)
            .status()
            .expect("git email")
            .success()
    );
    fs::write(tmp_git.join("note.md"), "# M2.5\n").expect("write note");
    let tmp_str = tmp_git.to_string_lossy().into_owned();
    let stg = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitActionReq(GitActionReq {
            workspace_root: tmp_str.clone(),
            action: "stage".into(),
            paths: vec!["note.md".into()],
            arg: String::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitActionResp(r) => r,
        other => panic!("stage signed: {other:?}"),
    };
    assert!(stg.ok, "{}", stg.message);

    let cmt = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitActionReq(GitActionReq {
            workspace_root: tmp_str,
            action: "commit_signed".into(),
            paths: Vec::new(),
            arg: "chore(dogfood): signed commit".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitActionResp(r) => r,
        other => panic!("commit_signed: {other:?}"),
    };
    assert!(cmt.ok, "{}", cmt.message);
    let body = Command::new("git")
        .args(["log", "-1", "--format=%B"])
        .current_dir(&tmp_git)
        .output()
        .expect("git log");
    let body_text = String::from_utf8_lossy(&body.stdout);
    assert!(
        body_text.contains("Signed-off-by: Harnix Dogfood <dogfood@harnix.local>"),
        "missing DCO sign-off: {body_text}"
    );

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn dogfood_pty_builds_and_tests_harnix_core() {
    let rt_dir = unique_test_dir("pty-rt");
    let _c1 = DirCleanup(rt_dir.clone());
    let repo_root = harnix_repo_root();
    let repo_str = repo_root.to_string_lossy().into_owned();

    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 0u64;

    let mut pty_stream = mux
        .open_stream(StreamKind::Pty, 0)
        .await
        .expect("pty stream");
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    let shell = if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
    } else {
        "/bin/sh".to_string()
    };
    write_frame(
        &mut pty_stream,
        &PtyOpenReq {
            session_id: 0,
            workspace_root: repo_str.clone(),
            cols: 120,
            rows: 30,
            shell,
        },
        &mut wbuf,
    )
    .await
    .expect("pty open");
    let open_resp: PtyOpenResp = read_frame(&mut pty_stream, &mut rbuf)
        .await
        .expect("open resp")
        .expect("present");
    assert!(
        open_resp.accepted,
        "PTY open rejected: {}",
        open_resp.error_message
    );
    assert!(!open_resp.allow_osc52);
    let sid = open_resp.session_id;

    // 通过 Harnix 托管 PTY 执行真实 cargo test 验证 harnix-core（拆字拼接避免匹配命令回显）
    let pty_target = unique_test_dir("pty-cargo-target");
    let _c2 = DirCleanup(pty_target.clone());
    let cmd = if cfg!(windows) {
        format!(
            "set \"CARGO_TARGET_DIR={}\" && cargo test --offline -p harnix-core && echo DOGFOOD_CARGO^_OK\r",
            pty_target.display()
        )
    } else {
        format!(
            "CARGO_TARGET_DIR='{}' cargo test --offline -p harnix-core && echo DOGFOOD_CARGO\"\"_OK\n",
            pty_target.display()
        )
    };
    write_frame(
        &mut pty_stream,
        &PtyFrame {
            payload: Some(pty_frame::Payload::Input(cmd.into_bytes())),
        },
        &mut wbuf,
    )
    .await
    .expect("send cargo test");

    let mut out = String::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && !out.contains("DOGFOOD_CARGO_OK") {
        if let Ok(Ok(Some(frame))) = tokio::time::timeout(
            Duration::from_millis(400),
            read_frame::<_, PtyFrame>(&mut pty_stream, &mut rbuf),
        )
        .await
            && let Some(pty_frame::Payload::Output(bytes)) = frame.payload
        {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(
        out.contains("6 passed; 0 failed") && out.contains("DOGFOOD_CARGO_OK"),
        "unexpected pty output: {out}"
    );
    assert!(
        !out.contains("\x1b[6n"),
        "初始化光标查询不应转发给客户端: {out:?}"
    );

    // Detach + 重附着检查 scrollback 保留
    write_frame(
        &mut pty_stream,
        &PtyFrame {
            payload: Some(pty_frame::Payload::Detach(true)),
        },
        &mut wbuf,
    )
    .await
    .expect("detach");
    drop(pty_stream);
    tokio::time::sleep(Duration::from_millis(60)).await;

    let listed = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::PtyListReq(PtyListReq {
            workspace_root: repo_str.clone(),
        }),
    )
    .await
    {
        control_envelope::Payload::PtyListResp(r) => r,
        other => panic!("pty list: {other:?}"),
    };
    assert!(
        listed
            .sessions
            .iter()
            .any(|s| s.session_id == sid && s.alive)
    );

    let mut re = mux
        .open_stream(StreamKind::Pty, sid)
        .await
        .expect("reattach");
    write_frame(
        &mut re,
        &PtyOpenReq {
            session_id: sid,
            workspace_root: repo_str,
            cols: 120,
            rows: 30,
            shell: String::new(),
        },
        &mut wbuf,
    )
    .await
    .expect("reattach req");
    let re_resp: PtyOpenResp = read_frame(&mut re, &mut rbuf)
        .await
        .expect("re resp")
        .expect("present");
    assert!(re_resp.reattached);
    let sb = String::from_utf8_lossy(&re_resp.scrollback);
    assert!(sb.contains("DOGFOOD_CARGO_OK"), "scrollback missing: {sb}");
    assert!(
        !sb.contains("\x1b[6n"),
        "scrollback 不应包含初始化光标查询: {sb:?}"
    );
    drop(re);

    let _ = rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::PtyKillReq(PtyKillReq { session_id: sid }),
    )
    .await;

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn dogfood_real_rust_analyzer_on_copied_harnix_core() {
    let ra_bin = harnixd::lsp::default_rust_analyzer_path();
    let ra_available = Command::new(ra_bin)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !ra_available {
        println!("SKIP dogfood_real_rust_analyzer_on_copied_harnix_core: rust-analyzer not usable");
        return;
    }

    let rt_dir = unique_test_dir("ra-core-rt");
    let iso_dir = unique_test_dir("ra-core-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(iso_dir.clone());
    fs::create_dir_all(iso_dir.join("src")).expect("src dir");

    let repo_root = harnix_repo_root();
    let core_lib = fs::read_to_string(repo_root.join("crates/harnix-core/src/lib.rs"))
        .expect("read real harnix-core/src/lib.rs");

    fs::write(
        iso_dir.join("Cargo.toml"),
        "[package]\nname = \"harnix_core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("Cargo.toml");
    fs::write(iso_dir.join("src/lib.rs"), &core_lib).expect("copy lib.rs");

    // 动态定位 `self.line_range(` 调用位置，验证对真实 Harnix 源码的定义跳转与悬停
    let expected_calls: Vec<_> = core_lib
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            line.find("self.line_range(").map(|col| {
                (
                    idx as u32,
                    line[..col + "self.".len()].encode_utf16().count() as u32,
                )
            })
        })
        .collect();
    let (call_line, call_col) = expected_calls[0];
    let definition = core_lib
        .lines()
        .position(|line| line.contains("fn line_range("))
        .unwrap() as u32;

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 0u64;

    let ensure = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspEnsureReq(LspEnsureReq {
            workspace_root: iso_dir.to_string_lossy().into_owned(),
            language: "rust".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspEnsureResp(r) => r,
        other => panic!("ra ensure: {other:?}"),
    };
    assert!(ensure.running);
    assert!(!ensure.trusted);

    let _ = rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspDocSyncReq(LspDocSyncReq {
            workspace_root: iso_dir.to_string_lossy().into_owned(),
            language: "rust".into(),
            file_path: "src/lib.rs".into(),
            action: "open".into(),
            version: 1,
            text: core_lib,
        }),
    )
    .await;

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut def_ok = false;
    while Instant::now() < deadline {
        let q = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::LspQueryReq(LspQueryReq {
                workspace_root: iso_dir.to_string_lossy().into_owned(),
                language: "rust".into(),
                kind: "definition".into(),
                file_path: "src/lib.rs".into(),
                line: call_line,
                col_utf16: call_col,
                query: String::new(),
            }),
        )
        .await
        {
            control_envelope::Payload::LspQueryResp(r) => r,
            control_envelope::Payload::Error(e) if e.code == "LSP_QUERY_FAILED" => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            other => panic!("def query: {other:?}"),
        };
        if q.indexing == Some(false)
            && q.locations
                .iter()
                .any(|loc| loc.file_path.ends_with("src/lib.rs") && loc.line == definition)
        {
            println!(
                "DOGFOOD_RA_DEF elapsed_ms={} target_line={}",
                q.elapsed_ms,
                q.locations[0].line + 1
            );
            def_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(def_ok, "rust-analyzer did not resolve LineMap::line_range");

    let refs = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspQueryReq(LspQueryReq {
            workspace_root: iso_dir.to_string_lossy().into_owned(),
            language: "rust".into(),
            kind: "references".into(),
            file_path: "src/lib.rs".into(),
            line: call_line,
            col_utf16: call_col,
            query: String::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspQueryResp(r) => r.locations,
        other => panic!("references: {other:?}"),
    };
    for (line, col) in expected_calls {
        assert!(
            refs.iter().any(|loc| loc.file_path.ends_with("src/lib.rs")
                && (loc.line, loc.col_utf16) == (line, col)),
            "缺少第 {} 行的引用 {refs:?}",
            line + 1
        );
    }

    let mut hover_md = String::new();
    while Instant::now() < deadline {
        let hover = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::LspQueryReq(LspQueryReq {
                workspace_root: iso_dir.to_string_lossy().into_owned(),
                language: "rust".into(),
                kind: "hover".into(),
                file_path: "src/lib.rs".into(),
                line: call_line,
                col_utf16: call_col,
                query: String::new(),
            }),
        )
        .await
        {
            control_envelope::Payload::LspQueryResp(r) => r,
            control_envelope::Payload::Error(e) if e.code == "LSP_QUERY_FAILED" => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            other => panic!("hover query: {other:?}"),
        };
        if hover.hover_markdown.contains("line_range") {
            hover_md = hover.hover_markdown;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        hover_md.contains("line_range"),
        "unexpected hover: {hover_md}"
    );

    let mut symbols = Vec::new();
    while Instant::now() < deadline {
        let sym = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::LspQueryReq(LspQueryReq {
                workspace_root: iso_dir.to_string_lossy().into_owned(),
                language: "rust".into(),
                kind: "workspace_symbol".into(),
                file_path: String::new(),
                line: 0,
                col_utf16: 0,
                query: "LineMap".into(),
            }),
        )
        .await
        {
            control_envelope::Payload::LspQueryResp(r) => r,
            control_envelope::Payload::Error(e) if e.code == "LSP_QUERY_FAILED" => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            other => panic!("symbol query: {other:?}"),
        };
        if sym.symbols.iter().any(|s| s.name == "LineMap") {
            symbols = sym.symbols;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        symbols.iter().any(|s| s.name == "LineMap"),
        "LineMap missing from workspace symbols: {symbols:?}"
    );

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}
