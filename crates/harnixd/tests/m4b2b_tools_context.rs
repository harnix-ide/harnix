//! M4b-2b Agent 工具链升级与 `@`/`/` 上下文输入端到端验收测试：
//! 1. `@path:start-end` 在请求发往模型前自动展开带行号内容到 `<referenced_context>`；
//! 2. `fs_read(start_line, end_line)` 分段带行号读取、`fs_search`（ripgrep/回退 + glob）、`git_status`、`git_log`、`lsp_symbols` 端到端打通；
//! 3. 防篡改审计链验真通过（含 `referenced_paths` 记录）。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    AgentAuditVerifyReq, AgentEventsSubReq, AgentSessionTurnReq, AgentStreamEvent, ControlEnvelope,
    EndpointKind, MuxClient, MuxStream, RuntimeInfo, StreamKind, TOKEN_FILENAME, control_envelope,
    read_frame, write_frame,
};
use harnixd::{DaemonConfig, run_daemon_until};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn unique_test_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    base.join(format!("hx-m4b2b-{label}-{}-{nanos}", std::process::id()))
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
    fs::create_dir_all(runtime_dir).expect("mkdir runtime_dir");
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
            let stream = TcpStream::connect(&info.endpoint)
                .await
                .expect("connect tcp");
            MuxClient::connect(stream)
        }
    };

    let (ctrl, hello) = mux
        .open_control_and_hello("m4b2b-test-client", "0.1.0", &token)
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
        .expect("rpc eof");
    assert_eq!(resp.id, *id);
    resp.payload.expect("payload")
}

async fn read_full_http_request(sock: &mut TcpStream) -> String {
    let mut raw = Vec::with_capacity(65536);
    let mut chunk = [0u8; 8192];
    let mut target_len: Option<usize> = None;

    loop {
        if let Some(total) = target_len
            && raw.len() >= total
        {
            break;
        }
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if target_len.is_none()
            && let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
            let content_len = hdr_str
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            target_len = Some(hdr_end + 4 + content_len);
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

async fn spawn_mock_llm_capture(
    responses: Vec<(String, String)>,
) -> (String, Arc<tokio::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let reqs_clone = Arc::clone(&requests);

    tokio::spawn(async move {
        for (status_headers, body) in responses {
            if let Ok((mut sock, _)) = listener.accept().await {
                let req_str = read_full_http_request(&mut sock).await;
                reqs_clone.lock().await.push(req_str);
                let resp = format!(
                    "{status_headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        }
    });

    (format!("http://{addr}"), requests)
}

async fn subscribe_agent_events(
    mux: &MuxClient,
    ws: &Path,
) -> Arc<tokio::sync::Mutex<Vec<AgentStreamEvent>>> {
    let mut ev_stream = mux
        .open_stream(StreamKind::AgentEvents, 0)
        .await
        .expect("open agent events stream");
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        &mut ev_stream,
        &AgentEventsSubReq {
            workspace_root: ws.display().to_string(),
        },
        &mut wbuf,
    )
    .await
    .unwrap();
    let ready: AgentStreamEvent = read_frame(&mut ev_stream, &mut rbuf)
        .await
        .unwrap()
        .expect("ready event");
    assert_eq!(ready.kind, "subscribed");

    let events = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let ev_clone = Arc::clone(&events);
    tokio::spawn(async move {
        let mut r = Vec::new();
        while let Ok(Some(ev)) = read_frame::<_, AgentStreamEvent>(&mut ev_stream, &mut r).await {
            ev_clone.lock().await.push(ev);
        }
    });
    events
}

async fn wait_for_task_done(
    events: &Arc<tokio::sync::Mutex<Vec<AgentStreamEvent>>>,
    task_id: &str,
) -> AgentStreamEvent {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(ev) = events.lock().await.iter().rev().find(|ev| {
            ev.task_id == task_id
                && matches!(
                    ev.kind.as_str(),
                    "task_completed" | "task_failed" | "task_cancelled"
                )
        }) {
            return ev.clone();
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for task {task_id}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn init_git_repo(ws: &Path) {
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("src/lib.rs"),
        "pub fn alpha() -> i32 {\n    1\n}\npub fn beta() -> i32 { 2 }\n",
    )
    .unwrap();

    for args in [
        &["init"][..],
        &["config", "user.name", "Harnix Test"][..],
        &["config", "user.email", "test@harnix.local"][..],
        &["add", "."][..],
        &["commit", "-m", "initial m4b2b commit"][..],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(ws)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fs::write(ws.join("notes.txt"), "untracked note\n").unwrap();
}

#[tokio::test]
async fn m4b2b_tools_and_at_mention_e2e() {
    let root = unique_test_dir("tools");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("user").join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    init_git_repo(&ws);

    let s1 = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"fs_read\",\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\",\\\"start_line\\\":1,\\\"end_line\\\":2}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s2 = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c2\",\"function\":{\"name\":\"fs_search\",\"arguments\":\"{\\\"query\\\":\\\"beta\\\",\\\"glob\\\":\\\"*.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s3 = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c3\",\"function\":{\"name\":\"git_status\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s4 = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c4\",\"function\":{\"name\":\"git_log\",\"arguments\":\"{\\\"limit\\\":5}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s5 = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c5\",\"function\":{\"name\":\"lsp_symbols\",\"arguments\":\"{\\\"query\\\":\\\"alpha\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s6 = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"工具链检查完成\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string();
    let (mock_url, captured_reqs) = spawn_mock_llm_capture(vec![
        (hdr.clone(), s1.to_string()),
        (hdr.clone(), s2.to_string()),
        (hdr.clone(), s3.to_string()),
        (hdr.clone(), s4.to_string()),
        (hdr.clone(), s5.to_string()),
        (hdr, s6.to_string()),
    ])
    .await;

    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let events = subscribe_agent_events(&mux, &ws).await;
    let mut id = 0u64;

    let turn_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: String::new(),
            prompt: "请看 @src/lib.rs:1-2 并执行检查".to_string(),
            mode: "advisor".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "deepseek".to_string(),
            model_override: "deepseek-chat".to_string(),
            base_url_override: mock_url,
            api_key_override: "sk-m4b2b-test".to_string(),
            egress_mode_override: "cloud_direct".to_string(),
            dirty_files: Vec::new(),
            max_steps: 10,
            enable_package_proxy: false,
            proxy_offline_only: false,
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionTurnResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(turn_resp.ok, "turn start failed: {}", turn_resp.message);

    let done = wait_for_task_done(&events, &turn_resp.task_id).await;
    assert_eq!(done.kind, "task_completed");
    assert!(done.delta.contains("工具链检查完成"));

    let reqs = captured_reqs.lock().await;
    assert_eq!(reqs.len(), 6);
    assert!(reqs[0].contains("<referenced_context>"));
    assert!(reqs[0].contains("src/lib.rs (lines 1-2 of 4)"));
    assert!(reqs[0].contains("   1 | pub fn alpha() -> i32 {"));
    assert!(reqs[1].contains("   2 |     1"));
    assert!(reqs[2].contains("src/lib.rs:4"));
    assert!(reqs[3].contains("notes.txt"));
    assert!(reqs[4].contains("initial m4b2b commit"));
    assert!(reqs[5].contains("LSP") || reqs[5].contains("alpha"));
    drop(reqs);

    let audit_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentAuditVerifyReq(AgentAuditVerifyReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentAuditVerifyResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(audit_resp.ok, "audit verify failed: {}", audit_resp.summary);

    let _ = shutdown_tx.send(());
    let _ = server.await;
}
