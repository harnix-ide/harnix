//! M2 端到端集成测试：校验 ripgrep (NFR-P11)、Git 全流程与冲突 Diff、PTY 保活与 OSC 52 过滤、LSP 隔离/D65/崩溃重启及真实 rust-analyzer (NFR-P6)。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    ConfigInspectReq, ControlEnvelope, EndpointKind, GitActionReq, GitDiffReq, GitStatusReq,
    LspDocSyncReq, LspEnsureReq, LspQueryReq, MuxClient, MuxStream, PtyFrame, PtyKillReq,
    PtyListReq, PtyOpenReq, PtyOpenResp, RuntimeInfo, SearchReq, StreamKind, TOKEN_FILENAME,
    control_envelope, pty_frame, read_frame, write_frame,
};
use harnixd::{DaemonConfig, run_daemon_until};

fn toml_path(path: &Path) -> String {
    format!(
        "\"{}\"",
        path.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    )
}

fn unique_test_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    base.join(format!("hx-m2-{label}-{}-{nanos}", std::process::id()))
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
    let (mux, ctrl) = connect_test_client(runtime_dir, &info).await;
    (mux, ctrl, shutdown_tx, server)
}

async fn connect_test_client(runtime_dir: &Path, info: &RuntimeInfo) -> (MuxClient, MuxStream) {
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
        .open_control_and_hello("m2-test-client", "0.1.0", &token)
        .await
        .expect("hello succeeds");
    assert!(hello.accepted);
    (mux, ctrl)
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

fn percentile_ms(samples: &mut [f64], pct: f64) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    let idx = (((samples.len() as f64) * pct).ceil() as usize)
        .saturating_sub(1)
        .min(samples.len().saturating_sub(1));
    samples[idx]
}

#[tokio::test]
async fn ripgrep_search_and_nfr_p11_100k_lines() {
    let rt_dir = unique_test_dir("rg-rt");
    let ws_dir = unique_test_dir("rg-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_dir.clone());
    fs::create_dir_all(&ws_dir).expect("ws dir");

    // 创建包含 .gitignore 与多字节 UTF-16 列测试文件
    fs::write(ws_dir.join(".gitignore"), "ignored_dir/\n").expect("gitignore");
    fs::create_dir_all(ws_dir.join("ignored_dir")).expect("ignored dir");
    fs::write(
        ws_dir.join("ignored_dir/secret.rs"),
        "fn target_needle() {}\n",
    )
    .expect("ignored file");
    fs::write(
        ws_dir.join("utf16.rs"),
        "fn demo() {\n    // 你好 target_needle\n}\n",
    )
    .expect("utf16 file");

    // 构造 10 个文件共 10 万行（每文件 1 万行）以实测 NFR-P11
    for f in 0..10 {
        let mut content = String::with_capacity(320_000);
        for ln in 0..10_000 {
            if f == 7 && ln == 4321 {
                content.push_str("let needle_hit_100k = 42;\n");
            } else {
                content.push_str("let filler_symbol_line = 12345;\n");
            }
        }
        fs::write(ws_dir.join(format!("chunk_{f}.rs")), content).expect("write 100k chunk");
    }

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 0u64;

    // 1. 验证 .gitignore 生效 + UTF-16 列号准确
    let resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::SearchReq(SearchReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            query: "target_needle".into(),
            regex: false,
            case_sensitive: true,
            respect_gitignore: true,
            file_glob: "*.rs".into(),
            max_results: 50,
        }),
    )
    .await
    {
        control_envelope::Payload::SearchResp(r) => r,
        other => panic!("unexpected search reply: {other:?}"),
    };
    assert_eq!(resp.matches.len(), 1);
    assert_eq!(resp.matches[0].file, "utf16.rs");
    assert_eq!(resp.matches[0].line, 1);
    // "    // 你好 " 为 10 个 UTF-16 码元
    assert_eq!(resp.matches[0].col_utf16, 10);

    // 2. 连测 10 次 10 万行全文检索，验收 NFR-P11 (P95 < 1000ms)
    let mut samples = Vec::with_capacity(10);
    for _ in 0..10 {
        let t0 = Instant::now();
        let r = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::SearchReq(SearchReq {
                workspace_root: ws_dir.to_string_lossy().into_owned(),
                query: "needle_hit_[0-9]+k".into(),
                regex: true,
                case_sensitive: true,
                respect_gitignore: true,
                file_glob: String::new(),
                max_results: 50,
            }),
        )
        .await
        {
            control_envelope::Payload::SearchResp(r) => r,
            other => panic!("unexpected 100k search reply: {other:?}"),
        };
        assert_eq!(r.matches.len(), 1);
        assert_eq!(r.matches[0].file, "chunk_7.rs");
        assert_eq!(r.matches[0].line, 4321);
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    let p50 = percentile_ms(&mut samples.clone(), 0.50);
    let p95 = percentile_ms(&mut samples, 0.95);
    println!("NFR_P11_RIPGREP_100K p50_ms={p50:.2} p95_ms={p95:.2}");
    assert!(p95 < 1000.0, "NFR-P11 P95 exceeded 1000ms: {p95:.2}ms");

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn git_full_cycle_and_conflict_diff_engine() {
    let rt_dir = unique_test_dir("git-rt");
    let ws_dir = unique_test_dir("git-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_dir.clone());
    fs::create_dir_all(&ws_dir).expect("ws");

    assert!(
        Command::new("git")
            .arg("init")
            .current_dir(&ws_dir)
            .status()
            .expect("git init")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.name", "Harnix Test"])
            .current_dir(&ws_dir)
            .status()
            .expect("git cfg")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.email", "test@harnix.local"])
            .current_dir(&ws_dir)
            .status()
            .expect("git email")
            .success()
    );

    fs::write(ws_dir.join("main.rs"), "fn main() {}\n").expect("write");

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 0u64;

    // status -> untracked
    let st = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitStatusReq(GitStatusReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitStatusResp(r) => r,
        other => panic!("unexpected status: {other:?}"),
    };
    assert!(st.is_repo);
    assert!(st.entries.iter().any(|e| e.path == "main.rs"));

    // stage + commit
    let stage_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitActionReq(GitActionReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            action: "stage".into(),
            paths: vec!["main.rs".into()],
            arg: String::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitActionResp(r) => r,
        other => panic!("stage reply: {other:?}"),
    };
    assert!(stage_resp.ok, "{}", stage_resp.message);

    let commit_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitActionReq(GitActionReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            action: "commit".into(),
            paths: Vec::new(),
            arg: "initial commit".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitActionResp(r) => r,
        other => panic!("commit reply: {other:?}"),
    };
    assert!(commit_resp.ok, "{}", commit_resp.message);

    // 写入含冲突标记的修改，验证结构化 Diff 引擎与冲突检测 (FR-D3)
    fs::write(
        ws_dir.join("main.rs"),
        "<<<<<<< HEAD\nfn main() { println!(\"a\"); }\n=======\nfn main() { println!(\"b\"); }\n>>>>>>> feat\n",
    )
    .expect("conflict write");

    let diff_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitDiffReq(GitDiffReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            path: "main.rs".into(),
            staged: false,
        }),
    )
    .await
    {
        control_envelope::Payload::GitDiffResp(r) => r,
        other => panic!("diff reply: {other:?}"),
    };
    assert_eq!(diff_resp.files.len(), 1);
    assert!(diff_resp.files[0].has_conflicts);
    assert!(
        diff_resp.files[0].hunks[0]
            .lines
            .iter()
            .any(|l| l.kind == "conflict")
    );

    // stash push / pop + log + branch_create
    let stash_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitActionReq(GitActionReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            action: "stash_push".into(),
            paths: Vec::new(),
            arg: "wip".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitActionResp(r) => r,
        other => panic!("stash: {other:?}"),
    };
    assert!(stash_resp.ok, "{}", stash_resp.message);

    let log_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::GitActionReq(GitActionReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            action: "log".into(),
            paths: Vec::new(),
            arg: String::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::GitActionResp(r) => r,
        other => panic!("log: {other:?}"),
    };
    assert_eq!(log_resp.commits.len(), 1);
    assert_eq!(log_resp.commits[0].summary, "initial commit");

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn pty_persists_across_detach_and_filters_osc52() {
    let rt_dir = unique_test_dir("pty-rt");
    let ws_dir = unique_test_dir("pty-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_dir.clone());
    fs::create_dir_all(&ws_dir).expect("ws");

    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 0u64;

    // 默认 allow_osc52 = false
    let mut pty_stream = mux
        .open_stream(StreamKind::Pty, 0)
        .await
        .expect("pty stream");
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    let shell = if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
    } else {
        "/bin/sh".into()
    };
    write_frame(
        &mut pty_stream,
        &PtyOpenReq {
            session_id: 0,
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            cols: 80,
            rows: 24,
            shell,
        },
        &mut wbuf,
    )
    .await
    .expect("pty open req");
    let open_resp: PtyOpenResp = read_frame(&mut pty_stream, &mut rbuf)
        .await
        .expect("read open")
        .expect("open resp");
    assert!(
        open_resp.accepted,
        "PTY 打开失败: {:?}",
        open_resp.error_message
    );
    assert!(!open_resp.allow_osc52);
    let sid = open_resp.session_id;

    // 发送包含 OSC 52 剪切板外带转义的命令（拆字拼接避免 PTY 行回显干扰检测）
    let cmd = if cfg!(windows) {
        let ps = "[Console]::Write('SAFE_ONE'); [Console]::Write([char]27 + ']52;c;' + 'c2VjcmV0' + '_exfil' + [char]7); [Console]::Write('SAFE_TWO')";
        format!("powershell -NoProfile -Command \"{ps}\"\r\n")
    } else {
        "printf 'SAFE_ONE%b%s%bSAFE_TWO\\n' '\\033]52;c;' \"c2VjcmV0\"'_exfil' '\\007'\n"
            .to_string()
    };
    write_frame(
        &mut pty_stream,
        &PtyFrame {
            payload: Some(pty_frame::Payload::Input(cmd.as_bytes().to_vec())),
        },
        &mut wbuf,
    )
    .await
    .expect("send input");

    let mut collected = String::new();
    let deadline = Instant::now() + Duration::from_secs(if cfg!(windows) { 12 } else { 4 });
    while Instant::now() < deadline && !collected.contains("SAFE_ONESAFE_TWO") {
        if let Ok(Ok(Some(frame))) = tokio::time::timeout(
            Duration::from_millis(300),
            read_frame::<_, PtyFrame>(&mut pty_stream, &mut rbuf),
        )
        .await
            && let Some(pty_frame::Payload::Output(bytes)) = frame.payload
        {
            collected.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(collected.contains("SAFE_ONESAFE_TWO"), "got: {collected}");
    assert!(
        !collected.contains("\x1b[6n"),
        "初始化光标查询不应转发给客户端: {collected:?}"
    );
    assert!(
        !collected.contains("c2VjcmV0_exfil") && !collected.contains("\x1b]52;"),
        "OSC 52 leaked: {collected:?}"
    );

    // 主动断开 PTY 流（仅 detach，不杀进程）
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
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 控制面确认 PTY 仍存活
    let list_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::PtyListReq(PtyListReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
        }),
    )
    .await
    {
        control_envelope::Payload::PtyListResp(r) => r,
        other => panic!("pty list: {other:?}"),
    };
    assert_eq!(list_resp.sessions.len(), 1);
    assert_eq!(list_resp.sessions[0].session_id, sid);
    assert!(list_resp.sessions[0].alive);

    // 以同一 session_id 重附着，校验 scrollback 回放与后续交互
    let mut re_stream = mux
        .open_stream(StreamKind::Pty, sid)
        .await
        .expect("reattach");
    write_frame(
        &mut re_stream,
        &PtyOpenReq {
            session_id: sid,
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            cols: 80,
            rows: 24,
            shell: String::new(),
        },
        &mut wbuf,
    )
    .await
    .expect("reattach req");
    let re_resp: PtyOpenResp = read_frame(&mut re_stream, &mut rbuf)
        .await
        .expect("read re")
        .expect("re resp");
    assert!(re_resp.accepted);
    assert!(re_resp.reattached);
    let sb = String::from_utf8_lossy(&re_resp.scrollback);
    assert!(
        sb.contains("SAFE_ONE") && sb.contains("SAFE_TWO"),
        "scrollback: {sb}"
    );
    assert!(
        !sb.contains("\x1b[6n"),
        "scrollback 不应包含初始化光标查询: {sb:?}"
    );

    let echo_cmd = if cfg!(windows) {
        "echo REATTACH_OK\r\n"
    } else {
        "echo REATTACH_OK\n"
    };
    write_frame(
        &mut re_stream,
        &PtyFrame {
            payload: Some(pty_frame::Payload::Input(echo_cmd.as_bytes().to_vec())),
        },
        &mut wbuf,
    )
    .await
    .expect("echo after reattach");
    let mut after = String::new();
    let dl2 = Instant::now() + Duration::from_secs(3);
    while Instant::now() < dl2 && !after.contains("REATTACH_OK") {
        if let Ok(Ok(Some(frame))) = tokio::time::timeout(
            Duration::from_millis(300),
            read_frame::<_, PtyFrame>(&mut re_stream, &mut rbuf),
        )
        .await
            && let Some(pty_frame::Payload::Output(bytes)) = frame.payload
        {
            after.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(after.contains("REATTACH_OK"), "after: {after}");
    drop(re_stream);

    // 显式 kill 清理
    let kill_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::PtyKillReq(PtyKillReq { session_id: sid }),
    )
    .await
    {
        control_envelope::Payload::PtyKillResp(r) => r,
        other => panic!("pty kill: {other:?}"),
    };
    assert!(kill_resp.killed);

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn lsp_workspace_isolation_d65_trust_and_crash_restart() {
    let rt_dir = unique_test_dir("lsp-rt");
    let ws_a = unique_test_dir("lsp-wsa");
    let ws_b = unique_test_dir("lsp-wsb");
    let bin_dir = unique_test_dir("lsp-bin");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_a.clone());
    let _c3 = DirCleanup(ws_b.clone());
    let _c4 = DirCleanup(bin_dir.clone());
    fs::create_dir_all(ws_a.join(".harnix")).expect("wsa");
    fs::create_dir_all(ws_b.join(".harnix")).expect("wsb");
    fs::create_dir_all(&bin_dir).expect("bin");

    let mock_py = bin_dir.join("mock_lsp.py");
    fs::write(
        &mock_py,
        r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

def read_msg():
    cl = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode("utf-8").strip()
        if s == "":
            break
        if s.lower().startswith("content-length:"):
            cl = int(s.split(":", 1)[1].strip())
    if cl is None:
        return None
    body = sys.stdin.buffer.read(cl)
    return json.loads(body.decode("utf-8"))

def send_msg(obj):
    data = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode("utf-8") + data)
    sys.stdout.buffer.flush()

last_doc_uri = ""
while True:
    msg = read_msg()
    if msg is None:
        break
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "initialize":
        root = Path.cwd()
        (root / ".harnix").mkdir(exist_ok=True)
        (root / ".harnix" / "last_init.json").write_text(json.dumps({
            "pid": os.getpid(),
            "init": params.get("initializationOptions", {}),
            "status": params.get("capabilities", {}).get("experimental", {}).get("serverStatusNotification"),
            "has_secret": "HARNIX_TOKEN" in os.environ
        }))
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"definitionProvider": True}}})
    elif method == "textDocument/didOpen":
        td = params.get("textDocument") or {}
        last_doc_uri = td.get("uri", "")
        send_msg({"jsonrpc": "2.0", "method": "experimental/serverStatus", "params": {"quiescent": False}})
        send_msg({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": last_doc_uri,
                "diagnostics": [{
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}},
                    "severity": 2,
                    "message": "mock warning",
                    "source": "mock"
                }]
            }
        })
    elif method in ("textDocument/definition", "textDocument/references"):
        uri = (params.get("textDocument") or {}).get("uri", last_doc_uri)
        if method == "textDocument/references":
            send_msg({"jsonrpc": "2.0", "method": "experimental/serverStatus", "params": {"quiescent": True}})
        send_msg({"jsonrpc": "2.0", "id": mid, "result": [{"uri": uri, "range": {"start": {"line": 3, "character": 5}, "end": {"line": 3, "character": 9}}}]})
    elif method == "textDocument/hover":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"contents": {"kind": "markdown", "value": "mock hover doc"}}})
    elif method == "textDocument/completion":
        span = {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 4}}
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"items": [
            {"label":"run()", "detail":"fn run()", "textEdit":{"replace":span, "insert":span, "newText":"run"}},
            {"label":"rust", "insertText":"rust"},
            {"label":"run_snippet", "insertText":"$1", "insertTextFormat":2},
            {"label":"run_import", "additionalTextEdits":[{"newText":"use unintended;"}]},
            {"label":"run_invalid", "textEdit":{"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":4}},"newText":"bad"}},
            {"label":"other"}
        ]}})
    elif method == "textDocument/signatureHelp":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"activeSignature":1, "activeParameter":0, "signatures":[
            {"label":"skip()"},
            {"label":"f(🦀, 名称)", "activeParameter":1, "parameters":[{"label":"🦀"}, {"label":[6,8], "documentation":{"kind":"plaintext","value":"要显示的名称"}}]}
        ]}})
    elif method == "textDocument/formatting":
        assert params["options"]["tabSize"] == 3
        assert params["options"]["insertSpaces"]
        send_msg({"jsonrpc":"2.0", "id":mid, "result":[{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":2}},"newText":"   "}]})
    elif method == "textDocument/rename":
        uri = (params.get("textDocument") or {}).get("uri", last_doc_uri)
        if params.get("newName") == "outside":
            uri = (Path.cwd().parent / "other.rs").as_uri()
        if params.get("newName") == "stale":
            send_msg({"jsonrpc":"2.0", "id":mid,"result":{"documentChanges":[
                {"textDocument":{"uri":uri,"version":999}, "edits":[]}]}})
            continue
        if params.get("newName") == "moveFile":
            send_msg({"jsonrpc":"2.0", "id":mid,"result":{"documentChanges":[
                {"kind":"rename","oldUri":uri,"newUri":uri+"2"}]}})
            continue
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"changes": {uri: [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}}, "newText": params.get("newName", "x")}]}}})
    elif method == "textDocument/codeAction":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": [{"title": "Apply mock fix"}]})
    elif method == "workspace/symbol":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": [{"name": "mock_fn", "kind": 12, "containerName": "lib", "location": {"uri": last_doc_uri, "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 7}}}}]})
    elif method == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": None})
"#,
    )
    .expect("write mock lsp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&mock_py, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let mock_script = if cfg!(windows) {
        let cmd = bin_dir.join("mock_lsp.cmd");
        fs::write(&cmd, "@echo off\r\npython \"%~dp0mock_lsp.py\" %*\r\n")
            .expect("write mock lsp wrapper");
        cmd
    } else {
        mock_py
    };

    // ws_a 默认未信任（D65）；ws_b 显式信任且开放构建脚本/宏
    fs::write(
        ws_a.join(".harnix/config.toml"),
        format!(
            "[editor]\ntab_size = 3\n[lsp]\nrust_analyzer_path = {}\n",
            toml_path(&mock_script)
        ),
    )
    .expect("cfg a");
    fs::write(
        ws_b.join(".harnix/workspace.toml"),
        format!(
            "[lsp]\nrust_analyzer_path = {}\n[workspace]\ntrusted = true\nallow_build_scripts = true\nallow_proc_macros = true\n",
            toml_path(&mock_script)
        ),
    )
    .expect("cfg b");
    fs::write(ws_a.join("lib.rs"), "fn a() {}\n").expect("lib a");
    fs::write(ws_b.join("lib.rs"), "fn b() {}\n").expect("lib b");

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 0u64;

    // 工作区 A & B 各自启动独立 LSP 进程
    let ensure_a = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspEnsureReq(LspEnsureReq {
            workspace_root: ws_a.to_string_lossy().into_owned(),
            language: "rust".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspEnsureResp(r) => r,
        other => panic!("ensure a: {other:?}"),
    };
    let ensure_b = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspEnsureReq(LspEnsureReq {
            workspace_root: ws_b.to_string_lossy().into_owned(),
            language: "rust".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspEnsureResp(r) => r,
        other => panic!("ensure b: {other:?}"),
    };

    assert_ne!(ensure_a.pid, ensure_b.pid);
    assert!(!ensure_a.trusted);
    assert!(!ensure_a.build_scripts_enabled);
    assert!(!ensure_a.proc_macros_enabled);
    assert!(ensure_b.trusted);
    assert!(ensure_b.build_scripts_enabled);
    assert!(ensure_b.proc_macros_enabled);

    // 校验 D65 下发给 mock_lsp 的真实 initializationOptions 与环境变量清洗
    let init_a: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(ws_a.join(".harnix/last_init.json")).expect("init_a"),
    )
    .expect("json a");
    assert_eq!(init_a["init"]["cargo"]["buildScripts"]["enable"], false);
    assert_eq!(init_a["init"]["procMacro"]["enable"], false);
    assert_eq!(init_a["has_secret"], false);
    assert_eq!(init_a["status"], true);

    // 同步文档并测试所有 LSP 查询能力
    let sync_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspDocSyncReq(LspDocSyncReq {
            workspace_root: ws_a.to_string_lossy().into_owned(),
            language: "rust".into(),
            file_path: "lib.rs".into(),
            action: "open".into(),
            version: 1,
            text: "fn a() {}\n".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspDocSyncResp(r) => r,
        other => panic!("sync: {other:?}"),
    };
    assert!(sync_resp.ok);

    for (kind, query) in [
        ("definition", ""),
        ("hover", "indexing"),
        ("references", ""),
        ("hover", ""),
        ("completion", "ru"),
        ("signature", ""),
        ("formatting", ""),
        ("rename", "renamed_a"),
        ("code_action", ""),
        ("workspace_symbol", "mock"),
    ] {
        let q = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::LspQueryReq(LspQueryReq {
                workspace_root: ws_a.to_string_lossy().into_owned(),
                language: "rust".into(),
                kind: kind.into(),
                file_path: "lib.rs".into(),
                line: 0,
                col_utf16: 3,
                query: query.into(),
            }),
        )
        .await
        {
            control_envelope::Payload::LspQueryResp(r) => r,
            other => panic!("query {kind}: {other:?}"),
        };
        match kind {
            "definition" => {
                assert_eq!(q.indexing, Some(true), "索引期间也能命中定义");
                assert_eq!(q.locations[0].line, 3);
            }
            "references" => assert_eq!(q.locations[0].line, 3),
            "hover" if query == "indexing" => {
                assert_eq!(q.indexing, Some(true));
                assert!(q.hover_markdown.is_empty());
            }
            "hover" => {
                assert_eq!(q.indexing, Some(false), "索引已经完成");
                assert_eq!(q.hover_markdown, "mock hover doc");
            }
            "completion" => {
                assert_eq!(q.completions.len(), 2, "{:?}", q.completions);
                let first = &q.completions[0];
                assert_eq!(first.insert_text, "run");
                assert_eq!((first.start_col_utf16, first.end_col_utf16), (1, 4));
                assert_eq!(q.completions[1].end_col_utf16, 3);
            }
            "signature" => {
                let info = q.signature.unwrap();
                assert_eq!(info.parameter, "名称");
                assert_eq!(info.documentation, "要显示的名称");
            }
            "formatting" => {
                assert_eq!(q.edits.len(), 1);
                assert_eq!(q.edits[0].new_text, "   ");
                assert_eq!(q.edits[0].file_path, "lib.rs");
            }
            "rename" => assert_eq!(q.edits[0].new_text, "renamed_a"),
            "code_action" => assert_eq!(q.action_titles[0], "Apply mock fix"),
            "workspace_symbol" => assert_eq!(q.symbols[0].name, "mock_fn"),
            _ => {}
        }
    }

    fs::write(ws_a.join("lib.rs"), "fn a() {}\n").unwrap();
    for name in ["renamed", "outside", "stale", "moveFile"] {
        let result = rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::LspQueryReq(LspQueryReq {
                workspace_root: ws_a.to_string_lossy().into_owned(),
                language: "rust".into(),
                kind: "rename_preview".into(),
                file_path: "lib.rs".into(),
                line: 0,
                col_utf16: 3,
                query: name.into(),
            }),
        )
        .await;
        if name == "renamed" {
            let control_envelope::Payload::LspQueryResp(resp) = result else {
                panic!("预览失败 {result:?}")
            };
            assert_eq!(resp.edits[0].file_path, "lib.rs");
        } else {
            assert!(
                matches!(result, control_envelope::Payload::Error(_)),
                "{name}: {result:?}"
            );
        }
        assert_eq!(
            fs::read_to_string(ws_a.join("lib.rs")).unwrap(),
            "fn a() {}\n"
        );
    }

    // 强杀 ws_a 的 LSP 进程，验证崩溃自动重启并重放已打开文档 (FR-C9)
    let pid = ensure_a.pid.to_string();
    let killed = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .output()
    } else {
        Command::new("kill").args(["-9", &pid]).output()
    }
    .expect("kill");
    assert!(
        killed.status.success(),
        "kill failed: {}",
        String::from_utf8_lossy(&killed.stderr)
    );
    tokio::time::sleep(Duration::from_millis(if cfg!(windows) { 200 } else { 80 })).await;

    let ensure_a2 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspEnsureReq(LspEnsureReq {
            workspace_root: ws_a.to_string_lossy().into_owned(),
            language: "rust".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspEnsureResp(r) => r,
        other => panic!("ensure after crash: {other:?}"),
    };
    assert!(ensure_a2.running);
    assert_ne!(ensure_a2.pid, ensure_a.pid);
    assert_eq!(ensure_a2.restarted_count, 1);

    // 验证配置接口也能持久化开关工作区信任
    let cfg_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::ConfigInspectReq(ConfigInspectReq {
            workspace_root: ws_a.to_string_lossy().into_owned(),
            set_trust: true,
            trusted: true,
            allow_build_scripts: true,
            allow_proc_macros: false,
        }),
    )
    .await
    {
        control_envelope::Payload::ConfigInspectResp(r) => r,
        other => panic!("cfg inspect: {other:?}"),
    };
    assert!(cfg_resp.trusted);
    assert!(cfg_resp.allow_build_scripts);
    assert!(!cfg_resp.allow_proc_macros);

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

fn host_go_mod_version() -> &'static str {
    let minor = Command::new("go")
        .arg("version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| {
            let rest = text.split("go1.").nth(1)?;
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u32>().ok()
        })
        .unwrap_or(20);
    if minor >= 22 { "1.22" } else { "1.20" }
}

#[tokio::test]
async fn lsp_real_gopls_cross_file_navigation() {
    if ![("go", "version"), ("gopls", "version")]
        .iter()
        .all(|(bin, arg)| {
            Command::new(bin)
                .arg(arg)
                .output()
                .is_ok_and(|out| out.status.success())
        })
    {
        println!("跳过 Go 跨文件导航，未找到可用的 go 和 gopls");
        return;
    }

    let ws = unique_test_dir("gopls");
    let _cleanup = DirCleanup(ws.clone());
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(ws.join(".harnix")).unwrap();
    fs::write(
        ws.join(".harnix/config.toml"),
        "[lsp]\nrequest_timeout_ms = 15000\n",
    )
    .unwrap();
    fs::write(
        ws.join("go.mod"),
        format!(
            "module example.org/navigation\n\ngo {}\n",
            host_go_mod_version()
        ),
    )
    .unwrap();
    let service = harnixd::lsp::LspManager::new();
    let workspace_root = ws.to_string_lossy().into_owned();
    let library = "package main\n\n// Twice doubles n.\nfunc Twice(n int) int { return n + n }\n";
    let main = "package main\n\nfunc main(){\n\t/*🦀*/ _ = Twice(21)\n\t_ = Twice(3)\n}\n";
    let files = [("math.go", library), ("main.go", main)];
    for (name, text) in files {
        fs::write(ws.join(name), text).unwrap();
    }
    for (name, text) in files {
        service
            .doc_sync(&LspDocSyncReq {
                workspace_root: workspace_root.clone(),
                language: "go".into(),
                action: "open".into(),
                file_path: name.into(),
                version: 1,
                text: text.into(),
            })
            .await
            .unwrap();
    }
    let column = "\t/*🦀*/ _ = ".encode_utf16().count() as u32;
    let query = |kind: &str| LspQueryReq {
        workspace_root: workspace_root.clone(),
        language: "go".into(),
        kind: kind.into(),
        file_path: "main.go".into(),
        line: 3,
        col_utf16: column,
        query: String::new(),
    };
    let definition = service.query(&query("definition")).await.unwrap();
    let refs = service.query(&query("references")).await.unwrap();
    let hover = service.query(&query("hover")).await.unwrap();
    let signature = service
        .query(&LspQueryReq {
            col_utf16: column + 6,
            ..query("signature")
        })
        .await
        .unwrap()
        .signature
        .unwrap();
    let completions = service
        .query(&LspQueryReq {
            col_utf16: column + 3,
            query: "Twi".into(),
            ..query("completion")
        })
        .await
        .unwrap()
        .completions;
    let format = service.query(&query("formatting")).await.unwrap();
    service
        .doc_sync(&LspDocSyncReq {
            workspace_root: workspace_root.clone(),
            language: "go".into(),
            action: "close".into(),
            file_path: "math.go".into(),
            version: 2,
            text: String::new(),
        })
        .await
        .unwrap();
    let rename = service
        .query(&LspQueryReq {
            query: "Double".into(),
            ..query("rename_preview")
        })
        .await
        .unwrap();
    // 部分版本的 gopls 还会更新导出函数的说明注释。
    let changes: Vec<_> = rename
        .edits
        .iter()
        .map(|e| (e.file_path.as_str(), e.start_line, e.start_col_utf16))
        .collect();
    let mut expected = vec![("main.go", 3, column), ("main.go", 4, 5), ("math.go", 3, 5)];
    if changes.contains(&("math.go", 2, 3)) {
        expected.insert(2, ("math.go", 2, 3));
    }
    assert_eq!(changes, expected);
    assert_eq!(rename.rename_files.len(), 2);
    assert_eq!(
        rename.rename_files[1].disk.as_ref().unwrap().content,
        library.as_bytes()
    );
    assert!(
        rename.rename_files[0]
            .disk
            .as_ref()
            .unwrap()
            .content
            .is_empty()
    );
    assert!(rename.edits.iter().all(|e| e.new_text == "Double"));
    assert_eq!(fs::read_to_string(ws.join("math.go")).unwrap(), library);
    service.shutdown_all().await;
    assert!(
        format.edits.iter().any(|e| e.file_path == "main.go"),
        "{format:?}"
    );
    assert!(signature.parameter.contains("n int"), "{signature:?}");
    assert!(
        completions.iter().any(|c| c.insert_text == "Twice"
            && c.start_col_utf16 == column
            && c.end_col_utf16 == column + 5),
        "{completions:?}"
    );
    let has = |locations: &[harnix_protocol::LspLocation], file: &str, line, col| {
        locations.iter().any(|loc| {
            Path::new(&loc.file_path).ends_with(file) && (loc.line, loc.col_utf16) == (line, col)
        })
    };
    assert!(
        has(&definition.locations, "math.go", 3, 5),
        "{definition:?}"
    );
    for (file, line, col) in [("math.go", 3, 5), ("main.go", 3, column), ("main.go", 4, 5)] {
        assert!(has(&refs.locations, file, line, col), "{refs:?}");
    }
    assert!(
        hover.hover_markdown.contains("Twice doubles n"),
        "{hover:?}"
    );
}

#[tokio::test]
async fn lsp_real_rust_analyzer_nfr_p6_cached_goto() {
    let ra_bin = harnixd::lsp::default_rust_analyzer_path();
    let ra_available = Command::new(ra_bin)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !ra_available {
        println!("SKIP lsp_real_rust_analyzer_nfr_p6_cached_goto: rust-analyzer not usable");
        return;
    }

    let rt_dir = unique_test_dir("ra-rt");
    let ws_dir = unique_test_dir("ra-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_dir.clone());
    fs::create_dir_all(ws_dir.join("src")).expect("src dir");

    fs::write(
        ws_dir.join("Cargo.toml"),
        "[package]\nname = \"hx_ra_probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("Cargo.toml");
    let lib_rs = "pub fn target_helper(x: i32) -> i32 { x + 1 }\n";
    let main_rs = "fn main() {\n    let _v = hx_ra_probe::target_helper(41);\n}\n";
    fs::write(ws_dir.join("src/lib.rs"), lib_rs).expect("lib.rs");
    fs::write(ws_dir.join("src/main.rs"), main_rs).expect("main.rs");

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 0u64;

    let ensure = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspEnsureReq(LspEnsureReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            language: "rust".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspEnsureResp(r) => r,
        other => panic!("ra ensure: {other:?}"),
    };
    assert!(ensure.running);
    // D65：默认未信任工作区不跑 build scripts / proc macros
    assert!(!ensure.trusted);
    assert!(!ensure.build_scripts_enabled);

    for (rel, content) in [("src/lib.rs", lib_rs), ("src/main.rs", main_rs)] {
        let _ = rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::LspDocSyncReq(LspDocSyncReq {
                workspace_root: ws_dir.to_string_lossy().into_owned(),
                language: "rust".into(),
                file_path: rel.into(),
                action: "open".into(),
                version: 1,
                text: content.into(),
            }),
        )
        .await;
    }

    // 首次命中时索引可能还在更新。等索引完成后再开始测缓存。
    let prime_deadline = Instant::now() + Duration::from_secs(20);
    let mut warmed = false;
    while Instant::now() < prime_deadline {
        let q = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::LspQueryReq(LspQueryReq {
                workspace_root: ws_dir.to_string_lossy().into_owned(),
                language: "rust".into(),
                kind: "definition".into(),
                file_path: "src/main.rs".into(),
                line: 1,
                col_utf16: 29,
                query: String::new(),
            }),
        )
        .await
        {
            control_envelope::Payload::LspQueryResp(r) => r,
            other => panic!("ra prime query: {other:?}"),
        };
        if q.indexing == Some(false)
            && q.locations
                .iter()
                .any(|l| l.file_path.ends_with("src/lib.rs") && l.line == 0)
        {
            warmed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    assert!(
        warmed,
        "rust-analyzer failed to resolve definition within 20s"
    );

    // 缓存命中后连测 10 次定义跳转，验收 NFR-P6 (P95 < 300ms)
    let mut samples = Vec::with_capacity(10);
    for _ in 0..10 {
        let t0 = Instant::now();
        let q = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::LspQueryReq(LspQueryReq {
                workspace_root: ws_dir.to_string_lossy().into_owned(),
                language: "rust".into(),
                kind: "definition".into(),
                file_path: "src/main.rs".into(),
                line: 1,
                col_utf16: 29,
                query: String::new(),
            }),
        )
        .await
        {
            control_envelope::Payload::LspQueryResp(r) => r,
            other => panic!("ra query: {other:?}"),
        };
        assert!(
            q.locations
                .iter()
                .any(|l| l.file_path.ends_with("src/lib.rs") && l.line == 0)
        );
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    let p50 = percentile_ms(&mut samples.clone(), 0.50);
    let p95 = percentile_ms(&mut samples, 0.95);
    println!("NFR_P6_RUST_ANALYZER_CACHED p50_ms={p50:.2} p95_ms={p95:.2}");
    assert!(p95 < 300.0, "NFR-P6 P95 exceeded 300ms: {p95:.2}ms");

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn workspace_access_second_connection_cannot_write_in_the_first_project() {
    use harnix_protocol::{FsWriteReq, control_envelope::Payload as P, read_runtime_info};
    let dir = unique_test_dir("lease");
    let _clean = DirCleanup(dir.clone());
    let runtime = dir.join("rt");
    let project = dir.join("project");
    fs::create_dir_all(&project).unwrap();
    let (_mux, mut first, end, server) = spawn_test_daemon(&runtime).await;
    let info = read_runtime_info(&runtime.join(harnix_protocol::RUNTIME_INFO_FILENAME)).unwrap();
    let (_mux2, mut second) = connect_test_client(&runtime, &info).await;
    let mut counter = 0;
    let write = |text: &str| {
        P::FsWriteReq(FsWriteReq {
            workspace_root: project.display().to_string(),
            rel_path: "same.txt".into(),
            content: text.as_bytes().to_vec(),
            force: true,
            ..Default::default()
        })
    };
    assert!(matches!(rpc(&mut first,&mut counter,write("first")).await,P::FsWriteResp(r) if r.ok));
    assert!(
        matches!(rpc(&mut second,&mut counter,write("second")).await,P::Error(e) if e.code=="WORKSPACE_READ_ONLY")
    );
    assert_eq!(
        fs::read_to_string(project.join("same.txt")).unwrap(),
        "first"
    );
    let _ = end.send(());
    server.await.unwrap().unwrap();
}

async fn workspace(
    mux: &MuxClient,
    root: &Path,
    action: &str,
    ticket: u64,
) -> (MuxStream, harnix_protocol::WorkspaceAccess) {
    let mut stream = mux.open_stream(StreamKind::Workspace, 0).await.unwrap();
    write_frame(
        &mut stream,
        &harnix_protocol::WorkspaceRequest {
            workspace_root: root.display().to_string(),
            action: action.into(),
            ticket,
            ..Default::default()
        },
        &mut Vec::new(),
    )
    .await
    .unwrap();
    let state = next_access(&mut stream).await;
    (stream, state)
}

async fn next_access(stream: &mut MuxStream) -> harnix_protocol::WorkspaceAccess {
    tokio::time::timeout(Duration::from_secs(5), read_frame(stream, &mut Vec::new()))
        .await
        .expect("未收到工作区状态")
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn workspace_access_grants_only_current_request_and_refuses_stale_writes() {
    use harnix_protocol::{
        AgentGrantDecisionReq, AgentPatchBatchDecisionReq, AgentPatchDecisionReq,
        AgentPatchRebaseReq, AgentSessionTurnReq, FileTransferChunk, FileTransferDone,
        FileTransferInitReq, FileTransferInitResp, FsWriteReq, control_envelope::Payload as P,
        read_runtime_info,
    };
    let dir = unique_test_dir("handover");
    let _clean = DirCleanup(dir.clone());
    let runtime = dir.join("rt");
    let project = dir.join("project");
    let other = dir.join("other");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&other).unwrap();
    #[cfg(unix)]
    let alias = dir.join("alias");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&project, &alias).unwrap();
    #[cfg(not(unix))]
    let alias = project.join(".");
    let (a, mut first, end, server) = spawn_test_daemon(&runtime).await;
    let info = read_runtime_info(&runtime.join(harnix_protocol::RUNTIME_INFO_FILENAME)).unwrap();
    let (b, mut second) = connect_test_client(&runtime, &info).await;
    let (mut watch_a, owner) = workspace(&a, &project, "watch", 0).await;
    let (mut watch_b, observer) = workspace(&b, &alias, "watch", 0).await;
    assert_eq!(owner.writer_id, owner.client_id);
    assert_eq!(observer.writer_id, owner.client_id);
    assert_eq!(owner.canonical_root, observer.canonical_root);
    assert_ne!(owner.client_id, observer.client_id);
    let first_ticket = workspace(&b, &alias, "request", 0).await.1.ticket;
    assert_ne!(first_ticket, 0);
    assert_eq!(next_access(&mut watch_a).await.ticket, first_ticket);
    assert_eq!(next_access(&mut watch_b).await.ticket, first_ticket);
    assert!(
        workspace(&b, &alias, "accept", first_ticket)
            .await
            .1
            .error
            .contains("无权")
    );
    assert!(
        workspace(&b, &alias, "cancel", first_ticket)
            .await
            .1
            .error
            .is_empty()
    );
    assert_eq!(next_access(&mut watch_a).await.ticket, 0);
    assert_eq!(next_access(&mut watch_b).await.ticket, 0);
    let ticket = workspace(&b, &project, "request", 0).await.1.ticket;
    assert_ne!(ticket, first_ticket);
    assert_eq!(next_access(&mut watch_a).await.ticket, ticket);
    assert_eq!(next_access(&mut watch_b).await.ticket, ticket);
    assert!(
        workspace(&a, &project, "accept", first_ticket)
            .await
            .1
            .error
            .contains("失效")
    );
    let (mut saving, state) = workspace(&a, &project, "local_write", 0).await;
    assert!(state.error.is_empty());
    assert!(
        workspace(&a, &project, "accept", ticket)
            .await
            .1
            .error
            .contains("写入")
    );
    write_frame(
        &mut saving,
        &harnix_protocol::WorkspaceRequest::default(),
        &mut Vec::new(),
    )
    .await
    .unwrap();
    assert_eq!(next_access(&mut watch_a).await.revision, 1);
    assert_eq!(next_access(&mut watch_b).await.revision, 1);
    let root = project.display().to_string();
    let mut upload = a.open_stream(StreamKind::FileTransfer, 0).await.unwrap();
    write_frame(
        &mut upload,
        &FileTransferInitReq {
            direction: "upload".into(),
            workspace_root: root.clone(),
            rel_path: "old.txt".into(),
            total_bytes: 3,
            transfer_id: "paused".into(),
            ..Default::default()
        },
        &mut Vec::new(),
    )
    .await
    .unwrap();
    let init: FileTransferInitResp = read_frame(&mut upload, &mut Vec::new())
        .await
        .unwrap()
        .unwrap();
    assert!(init.accepted);
    let state = workspace(&a, &project, "accept", ticket).await.1;
    assert!(state.error.is_empty());
    assert_eq!(
        next_access(&mut watch_a).await.writer_id,
        observer.client_id
    );
    assert_eq!(
        next_access(&mut watch_b).await.writer_id,
        observer.client_id
    );
    write_frame(
        &mut upload,
        &FileTransferChunk {
            data: b"old".to_vec(),
            eof: true,
            ..Default::default()
        },
        &mut Vec::new(),
    )
    .await
    .unwrap();
    let done: FileTransferDone = read_frame(&mut upload, &mut Vec::new())
        .await
        .unwrap()
        .unwrap();
    assert!(!done.ok && done.message.contains("只读"));
    assert!(!project.join("old.txt").exists());
    let write = |path: &Path| {
        P::FsWriteReq(FsWriteReq {
            workspace_root: path.display().to_string(),
            rel_path: "written".into(),
            content: b"ok".to_vec(),
            force: true,
            ..Default::default()
        })
    };
    let mut counter = 0;
    for req in [
        write(&alias),
        P::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: root.clone(),
            ..Default::default()
        }),
        P::AgentPatchDecisionReq(AgentPatchDecisionReq {
            workspace_root: root.clone(),
            ..Default::default()
        }),
        P::AgentPatchBatchDecisionReq(AgentPatchBatchDecisionReq {
            workspace_root: root.clone(),
            ..Default::default()
        }),
        P::AgentPatchRebaseReq(AgentPatchRebaseReq {
            workspace_root: root.clone(),
            ..Default::default()
        }),
        P::AgentGrantDecisionReq(AgentGrantDecisionReq {
            workspace_root: root.clone(),
            ..Default::default()
        }),
        P::ConfigInspectReq(ConfigInspectReq {
            workspace_root: root.clone(),
            set_trust: true,
            ..Default::default()
        }),
        P::GitActionReq(GitActionReq {
            workspace_root: root.clone(),
            action: "commit".into(),
            ..Default::default()
        }),
    ] {
        assert!(
            matches!(rpc(&mut first,&mut counter,req).await,P::Error(e) if e.code=="WORKSPACE_READ_ONLY")
        );
    }
    assert!(!project.join("written").exists());
    assert!(
        matches!(rpc(&mut second,&mut counter,write(&project)).await,P::FsWriteResp(r) if r.ok)
    );
    assert!(matches!(rpc(&mut first,&mut counter,write(&other)).await,P::FsWriteResp(r) if r.ok));
    assert_eq!(fs::read(other.join("written")).unwrap(), b"ok");
    let _ = end.send(());
    server.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_access_switches_an_attached_terminal_without_reopening_it() {
    use harnix_protocol::{control_envelope::Payload as P, read_runtime_info};
    async fn attach(mux: &MuxClient, root: &Path, session_id: u64) -> (MuxStream, PtyOpenResp) {
        let mut stream = mux.open_stream(StreamKind::Pty, 0).await.unwrap();
        write_frame(
            &mut stream,
            &PtyOpenReq {
                workspace_root: root.display().to_string(),
                session_id,
                cols: 80,
                rows: 24,
                shell: "/bin/sh".into(),
            },
            &mut Vec::new(),
        )
        .await
        .unwrap();
        let resp = read_frame(&mut stream, &mut Vec::new())
            .await
            .unwrap()
            .unwrap();
        (stream, resp)
    }
    async fn send(stream: &mut MuxStream, cmd: &str) {
        write_frame(
            stream,
            &PtyFrame {
                payload: Some(pty_frame::Payload::Input(cmd.as_bytes().to_vec())),
            },
            &mut Vec::new(),
        )
        .await
        .unwrap();
    }
    async fn output(stream: &mut MuxStream, expected: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut seen = String::new();
            while !seen.lines().any(|line| line == expected) {
                let frame: PtyFrame = read_frame(stream, &mut Vec::new()).await.unwrap().unwrap();
                if let Some(pty_frame::Payload::Output(data)) = frame.payload {
                    seen.push_str(&String::from_utf8_lossy(&data));
                }
            }
        })
        .await
        .expect("未收到终端输出");
    }
    let dir = unique_test_dir("switch");
    let _clean = DirCleanup(dir.clone());
    let runtime = dir.join("rt");
    let project = dir.join("project");
    fs::create_dir_all(&project).unwrap();
    let (a, mut first, end, server) = spawn_test_daemon(&runtime).await;
    let info = read_runtime_info(&runtime.join(harnix_protocol::RUNTIME_INFO_FILENAME)).unwrap();
    let (b, mut second) = connect_test_client(&runtime, &info).await;
    let (_wa, owner) = workspace(&a, &project, "watch", 0).await;
    let (_wb, observer) = workspace(&b, &project, "watch", 0).await;
    assert_eq!(owner.writer_id, observer.writer_id);
    assert!(!attach(&b, &project, 0).await.1.accepted);
    let (mut old, shell) = attach(&a, &project, 0).await;
    assert!(shell.accepted);
    let sid = shell.session_id;
    let (mut new, other) = attach(&b, &project, sid).await;
    assert!(other.reattached);
    send(&mut old, "export HX_TEST=retained; echo original\n").await;
    output(&mut new, "original").await;
    let ticket = workspace(&b, &project, "request", 0).await.1.ticket;
    assert_eq!(
        workspace(&a, &project, "accept", ticket).await.1.writer_id,
        observer.client_id
    );
    send(&mut old, "touch forbidden\n").await;
    let kill = || P::PtyKillReq(PtyKillReq { session_id: sid });
    let mut counter = 0;
    assert!(
        matches!(rpc(&mut first,&mut counter,kill()).await,P::Error(e) if e.code=="WORKSPACE_READ_ONLY")
    );
    send(&mut new, "echo new-$HX_TEST\n").await;
    output(&mut old, "new-retained").await;
    assert!(!project.join("forbidden").exists());
    assert!(matches!(
        rpc(&mut second, &mut counter, kill()).await,
        P::PtyKillResp(_)
    ));
    let _ = end.send(());
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn lsp_real_rust_analyzer_quick_fix() {
    use harnix_protocol::control_envelope::Payload as P;
    if !std::process::Command::new(harnixd::lsp::default_rust_analyzer_path())
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        println!("跳过 Rust 快速修复实测，未找到可用的 rust-analyzer");
        return;
    }
    let dir = unique_test_dir("ra-quickfix");
    let _clean = DirCleanup(dir.clone());
    let rt = dir.join("rt");
    let ws = dir.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname = \"qf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let main = ws.join("src/main.rs");
    let src = "fn main() {\n    let unused = 1;\n}\n";
    fs::write(&main, src).unwrap();

    let (_mux, mut client, end, server) = spawn_test_daemon(&rt).await;
    let mut seq = 0;
    let ws_str = ws.display().to_string();
    let main_str = main.display().to_string();
    assert!(matches!(
        rpc(
            &mut client,
            &mut seq,
            P::LspDocSyncReq(LspDocSyncReq {
                workspace_root: ws_str.clone(),
                language: "rust".into(),
                file_path: main_str.clone(),
                action: "open".into(),
                version: 1,
                text: src.into(),
            })
        )
        .await,
        P::LspDocSyncResp(r) if r.ok
    ));

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut found_action = None;
    while tokio::time::Instant::now() < deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "rust".into(),
                kind: "code_action".into(),
                file_path: main_str.clone(),
                line: 1,
                col_utf16: 9,
                query: String::new(),
            }),
        )
        .await
            && let Some(act) = resp.code_actions.into_iter().find(|a| {
                !a.edits.is_empty() && (a.title.contains("unused") || a.title.contains("_"))
            })
        {
            found_action = Some(act);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let act = found_action.expect("rust-analyzer 应返回带真实编辑的快速修复");
    assert!(
        act.edits.iter().all(|e| e.file_path == main_str),
        "edits={:?}",
        act.edits
    );
    let _ = end.send(());
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn lsp_real_gopls_quick_fix() {
    use harnix_protocol::control_envelope::Payload as P;
    if ![("go", "version"), ("gopls", "version")]
        .iter()
        .all(|(bin, arg)| {
            Command::new(bin)
                .arg(arg)
                .output()
                .is_ok_and(|out| out.status.success())
        })
    {
        println!("跳过 Go 快速修复实测，未找到可用的 go 和 gopls");
        return;
    }

    let dir = unique_test_dir("gopls-quickfix");
    let _clean = DirCleanup(dir.clone());
    let rt = dir.join("rt");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("go.mod"),
        format!(
            "module example.org/quickfix\n\ngo {}\n",
            host_go_mod_version()
        ),
    )
    .unwrap();
    let main = ws.join("main.go");
    let src = "package main\n\nimport \"fmt\"\n\nfunc main() {\n\t_ = 1\n}\n";
    fs::write(&main, src).unwrap();

    let (_mux, mut client, end, server) = spawn_test_daemon(&rt).await;
    let mut seq = 0;
    let ws_str = ws.display().to_string();
    let main_str = main.display().to_string();
    assert!(matches!(
        rpc(
            &mut client,
            &mut seq,
            P::LspDocSyncReq(LspDocSyncReq {
                workspace_root: ws_str.clone(),
                language: "go".into(),
                file_path: main_str.clone(),
                action: "open".into(),
                version: 1,
                text: src.into(),
            })
        )
        .await,
        P::LspDocSyncResp(r) if r.ok
    ));

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut saw_diag = false;
    while tokio::time::Instant::now() < deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "go".into(),
                kind: "diagnostics".into(),
                file_path: main_str.clone(),
                line: 2,
                col_utf16: 8,
                query: String::new(),
            }),
        )
        .await
            && !resp.diagnostics.is_empty()
        {
            saw_diag = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(saw_diag, "gopls 应上报未使用 fmt 导入的诊断");

    let mut found_action = None;
    let mut last_actions = Vec::new();
    while tokio::time::Instant::now() < deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "go".into(),
                kind: "code_action".into(),
                file_path: main_str.clone(),
                line: 2,
                col_utf16: 8,
                query: String::new(),
            }),
        )
        .await
        {
            last_actions = resp.code_actions.clone();
            if let Some(act) = resp
                .code_actions
                .into_iter()
                .find(|a| !a.edits.is_empty() && a.edits.iter().all(|e| e.file_path == main_str))
            {
                found_action = Some(act);
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let act = found_action
        .unwrap_or_else(|| panic!("gopls 应返回带真实编辑的快速修复，实际返回: {last_actions:?}"));
    println!(
        "gopls quick fix action: {} ({} edits)",
        act.title,
        act.edits.len()
    );

    // 按行/UTF-16 列倒序应用编辑到 main.go
    let mut edits = act.edits;
    edits.sort_by_key(|a| std::cmp::Reverse((a.start_line, a.start_col_utf16)));
    let mut updated = src.to_string();
    for e in edits {
        let line_byte = |txt: &str, target_line: u32, col_utf16: u32| -> usize {
            let mut cur_line = 0u32;
            let mut line_start = 0usize;
            for (idx, b) in txt.bytes().enumerate() {
                if cur_line == target_line {
                    break;
                }
                if b == b'\n' {
                    cur_line += 1;
                    line_start = idx + 1;
                }
            }
            let slice = &txt[line_start..];
            let mut u16_acc = 0u32;
            for (off, ch) in slice.char_indices() {
                if ch == '\n' || u16_acc >= col_utf16 {
                    return line_start + off;
                }
                u16_acc += ch.len_utf16() as u32;
            }
            txt.len()
        };
        let start = line_byte(&updated, e.start_line, e.start_col_utf16);
        let end_pos = line_byte(&updated, e.end_line, e.end_col_utf16);
        updated.replace_range(start..end_pos, &e.new_text);
    }
    assert!(
        !updated.contains("\"fmt\""),
        "应用快速修复后应移除未使用的 fmt 导入，实际文本:\n{updated}"
    );

    assert!(matches!(
        rpc(
            &mut client,
            &mut seq,
            P::LspDocSyncReq(LspDocSyncReq {
                workspace_root: ws_str.clone(),
                language: "go".into(),
                file_path: main_str.clone(),
                action: "change".into(),
                version: 2,
                text: updated,
            })
        )
        .await,
        P::LspDocSyncResp(r) if r.ok
    ));

    let clear_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut cleared = false;
    let mut last_diagnostics = Vec::new();
    while tokio::time::Instant::now() < clear_deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "go".into(),
                kind: "diagnostics".into(),
                file_path: main_str.clone(),
                line: 0,
                col_utf16: 0,
                query: String::new(),
            }),
        )
        .await
        {
            last_diagnostics = resp.diagnostics.clone();
            if resp.diagnostics.is_empty() {
                cleared = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        cleared,
        "应用快速修复后诊断应归零，剩余诊断: {last_diagnostics:?}"
    );
    let _ = end.send(());
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn lsp_real_typescript_navigation_diagnostics_and_quick_fix() {
    use harnix_protocol::control_envelope::Payload as P;
    let ts_bin = harnixd::lsp::default_ts_server_path();
    if !Command::new(&ts_bin)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        println!(
            "跳过 TypeScript 真实 LSP 实测，未找到可用的 {}",
            ts_bin.display()
        );
        return;
    }

    let dir = unique_test_dir("ts-lsp-real");
    let _clean = DirCleanup(dir.clone());
    let rt = dir.join("rt");
    let ws = dir.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("tsconfig.json"),
        r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "bundler",
    "strict": true,
    "noUnusedLocals": true,
    "noEmit": true
  },
  "include": ["src/**/*.ts"]
}"#,
    )
    .unwrap();
    let util = ws.join("src/util.ts");
    let main = ws.join("src/main.ts");
    let util_src = "export function add(a: number, b: number): number {\n  return a + b;\n}\n";
    let main_src =
        "import { add } from \"./util\";\n\nconst unusedVal = 1;\nconsole.log(add(1, 2));\n";
    fs::write(&util, util_src).unwrap();
    fs::write(&main, main_src).unwrap();

    let (_mux, mut client, end, server) = spawn_test_daemon(&rt).await;
    let mut seq = 0;
    let ws_str = ws.display().to_string();
    let util_str = util.display().to_string();
    let main_str = main.display().to_string();

    for (path, text) in [(&util_str, util_src), (&main_str, main_src)] {
        assert!(matches!(
            rpc(
                &mut client,
                &mut seq,
                P::LspDocSyncReq(LspDocSyncReq {
                    workspace_root: ws_str.clone(),
                    language: "typescript".into(),
                    file_path: path.clone(),
                    action: "open".into(),
                    version: 1,
                    text: text.into(),
                })
            )
            .await,
            P::LspDocSyncResp(r) if r.ok
        ));
    }

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(25);
    let mut def_ok = false;
    while tokio::time::Instant::now() < deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "typescript".into(),
                kind: "definition".into(),
                file_path: main_str.clone(),
                line: 3,
                col_utf16: 12,
                query: String::new(),
            }),
        )
        .await
            && resp
                .locations
                .iter()
                .any(|l| l.file_path.ends_with("src/util.ts"))
        {
            def_ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        def_ok,
        "typescript-language-server 应跨文件跳转到 src/util.ts"
    );

    let refs = rpc(
        &mut client,
        &mut seq,
        P::LspQueryReq(LspQueryReq {
            workspace_root: ws_str.clone(),
            language: "typescript".into(),
            kind: "references".into(),
            file_path: util_str.clone(),
            line: 0,
            col_utf16: 16,
            query: String::new(),
        }),
    )
    .await;
    match refs {
        P::LspQueryResp(r) => {
            assert!(
                r.locations
                    .iter()
                    .any(|l| l.file_path.ends_with("src/main.ts")),
                "references 应包含 src/main.ts，实际: {:?}",
                r.locations
            );
        }
        other => panic!("unexpected references resp: {other:?}"),
    }

    let hover = rpc(
        &mut client,
        &mut seq,
        P::LspQueryReq(LspQueryReq {
            workspace_root: ws_str.clone(),
            language: "typescript".into(),
            kind: "hover".into(),
            file_path: main_str.clone(),
            line: 3,
            col_utf16: 12,
            query: String::new(),
        }),
    )
    .await;
    match hover {
        P::LspQueryResp(r) => {
            assert!(
                r.hover_markdown.contains("add") && r.hover_markdown.contains("number"),
                "hover 应包含 add 与 number，实际: {}",
                r.hover_markdown
            );
        }
        other => panic!("unexpected hover resp: {other:?}"),
    }

    let mut saw_diag = false;
    let mut last_diags = Vec::new();
    while tokio::time::Instant::now() < deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "typescript".into(),
                kind: "diagnostics".into(),
                file_path: main_str.clone(),
                line: 2,
                col_utf16: 6,
                query: String::new(),
            }),
        )
        .await
        {
            last_diags = resp.diagnostics.clone();
            if resp
                .diagnostics
                .iter()
                .any(|d| d.file_path.ends_with("src/main.ts") && d.message.contains("unusedVal"))
            {
                saw_diag = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        saw_diag,
        "typescript-language-server 应上报 unusedVal 诊断，实际: {last_diags:?}"
    );

    let mut found_action = None;
    let mut last_actions = Vec::new();
    while tokio::time::Instant::now() < deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "typescript".into(),
                kind: "code_action".into(),
                file_path: main_str.clone(),
                line: 2,
                col_utf16: 6,
                query: String::new(),
            }),
        )
        .await
        {
            last_actions = resp.code_actions.clone();
            if let Some(act) = resp
                .code_actions
                .into_iter()
                .find(|a| !a.edits.is_empty() && a.edits.iter().all(|e| e.file_path == main_str))
            {
                found_action = Some(act);
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let act = found_action.unwrap_or_else(|| {
        panic!("typescript-language-server 应返回带真实编辑的快速修复，实际: {last_actions:?}")
    });
    println!(
        "ts quick fix action: {} ({} edits)",
        act.title,
        act.edits.len()
    );

    let mut edits = act.edits;
    edits.sort_by_key(|a| std::cmp::Reverse((a.start_line, a.start_col_utf16)));
    let mut updated = main_src.to_string();
    for e in edits {
        let line_byte = |txt: &str, target_line: u32, col_utf16: u32| -> usize {
            let mut cur_line = 0u32;
            let mut line_start = 0usize;
            for (idx, b) in txt.bytes().enumerate() {
                if cur_line == target_line {
                    break;
                }
                if b == b'\n' {
                    cur_line += 1;
                    line_start = idx + 1;
                }
            }
            let slice = &txt[line_start..];
            let mut u16_acc = 0u32;
            for (off, ch) in slice.char_indices() {
                if ch == '\n' || u16_acc >= col_utf16 {
                    return line_start + off;
                }
                u16_acc += ch.len_utf16() as u32;
            }
            txt.len()
        };
        let start = line_byte(&updated, e.start_line, e.start_col_utf16);
        let end_pos = line_byte(&updated, e.end_line, e.end_col_utf16);
        updated.replace_range(start..end_pos, &e.new_text);
    }
    assert!(
        updated != main_src,
        "应用 TS 快速修复后文本应有变化:\n{updated}"
    );

    assert!(matches!(
        rpc(
            &mut client,
            &mut seq,
            P::LspDocSyncReq(LspDocSyncReq {
                workspace_root: ws_str.clone(),
                language: "typescript".into(),
                file_path: main_str.clone(),
                action: "change".into(),
                version: 2,
                text: updated,
            })
        )
        .await,
        P::LspDocSyncResp(r) if r.ok
    ));

    let clear_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut cleared = false;
    while tokio::time::Instant::now() < clear_deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "typescript".into(),
                kind: "diagnostics".into(),
                file_path: main_str.clone(),
                line: 0,
                col_utf16: 0,
                query: String::new(),
            }),
        )
        .await
            && resp
                .diagnostics
                .iter()
                .all(|d| !d.file_path.ends_with("src/main.ts"))
        {
            cleared = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(cleared, "应用 TS 快速修复后 src/main.ts 诊断应归零");
    let _ = end.send(());
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn lsp_real_python_navigation_and_diagnostics() {
    use harnix_protocol::control_envelope::Payload as P;
    let py_bin = harnixd::lsp::default_python_server_path();
    if Command::new(&py_bin).arg("--version").output().is_err() {
        println!(
            "跳过 Python 真实 LSP 实测，未找到可用的 {}",
            py_bin.display()
        );
        return;
    }

    let dir = unique_test_dir("py-lsp-real");
    let _clean = DirCleanup(dir.clone());
    let rt = dir.join("rt");
    let ws = dir.join("ws");
    fs::create_dir_all(ws.join("pkg")).unwrap();
    fs::write(
        ws.join("pyproject.toml"),
        "[project]\nname = \"py-lsp-smoke\"\nversion = \"0.1.0\"\n\n[tool.pyright]\ntypeCheckingMode = \"basic\"\n",
    )
    .unwrap();
    fs::write(ws.join("pkg/__init__.py"), "").unwrap();
    let calc = ws.join("pkg/calc.py");
    let main = ws.join("main.py");
    let calc_src = "def add(a: int, b: int) -> int:\n    return a + b\n";
    let main_src = "from pkg.calc import add\n\nresult: int = add(1, \"bad\")\n";
    fs::write(&calc, calc_src).unwrap();
    fs::write(&main, main_src).unwrap();

    let (_mux, mut client, end, server) = spawn_test_daemon(&rt).await;
    let mut seq = 0;
    let ws_str = ws.display().to_string();
    let calc_str = calc.display().to_string();
    let main_str = main.display().to_string();

    for (path, text) in [(&calc_str, calc_src), (&main_str, main_src)] {
        assert!(matches!(
            rpc(
                &mut client,
                &mut seq,
                P::LspDocSyncReq(LspDocSyncReq {
                    workspace_root: ws_str.clone(),
                    language: "python".into(),
                    file_path: path.clone(),
                    action: "open".into(),
                    version: 1,
                    text: text.into(),
                })
            )
            .await,
            P::LspDocSyncResp(r) if r.ok
        ));
    }

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(25);
    let mut def_ok = false;
    while tokio::time::Instant::now() < deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "python".into(),
                kind: "definition".into(),
                file_path: main_str.clone(),
                line: 2,
                col_utf16: 14,
                query: String::new(),
            }),
        )
        .await
            && resp
                .locations
                .iter()
                .any(|l| l.file_path.ends_with("pkg/calc.py"))
        {
            def_ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(def_ok, "pyright-langserver 应跨文件跳转到 pkg/calc.py");

    let hover = rpc(
        &mut client,
        &mut seq,
        P::LspQueryReq(LspQueryReq {
            workspace_root: ws_str.clone(),
            language: "python".into(),
            kind: "hover".into(),
            file_path: main_str.clone(),
            line: 2,
            col_utf16: 14,
            query: String::new(),
        }),
    )
    .await;
    match hover {
        P::LspQueryResp(r) => {
            assert!(
                r.hover_markdown.contains("add") && r.hover_markdown.contains("int"),
                "hover 应包含 add 与 int，实际: {}",
                r.hover_markdown
            );
        }
        other => panic!("unexpected hover resp: {other:?}"),
    }

    let mut saw_diag = false;
    let mut last_diags = Vec::new();
    while tokio::time::Instant::now() < deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "python".into(),
                kind: "diagnostics".into(),
                file_path: main_str.clone(),
                line: 2,
                col_utf16: 21,
                query: String::new(),
            }),
        )
        .await
        {
            last_diags = resp.diagnostics.clone();
            if resp
                .diagnostics
                .iter()
                .any(|d| d.file_path.ends_with("main.py"))
            {
                saw_diag = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        saw_diag,
        "pyright-langserver 应上报参数类型诊断，实际: {last_diags:?}"
    );

    let fixed_src = "from pkg.calc import add\n\nresult: int = add(1, 2)\n";
    assert!(matches!(
        rpc(
            &mut client,
            &mut seq,
            P::LspDocSyncReq(LspDocSyncReq {
                workspace_root: ws_str.clone(),
                language: "python".into(),
                file_path: main_str.clone(),
                action: "change".into(),
                version: 2,
                text: fixed_src.into(),
            })
        )
        .await,
        P::LspDocSyncResp(r) if r.ok
    ));

    let clear_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut cleared = false;
    while tokio::time::Instant::now() < clear_deadline {
        if let P::LspQueryResp(resp) = rpc(
            &mut client,
            &mut seq,
            P::LspQueryReq(LspQueryReq {
                workspace_root: ws_str.clone(),
                language: "python".into(),
                kind: "diagnostics".into(),
                file_path: main_str.clone(),
                line: 0,
                col_utf16: 0,
                query: String::new(),
            }),
        )
        .await
            && resp
                .diagnostics
                .iter()
                .all(|d| !d.file_path.ends_with("main.py"))
        {
            cleared = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(cleared, "修复 Python 类型错误后 main.py 诊断应归零");
    let _ = end.send(());
    server.await.unwrap().unwrap();
}
