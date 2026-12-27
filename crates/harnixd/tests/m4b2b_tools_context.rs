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

fn python_executable() -> &'static str {
    if cfg!(windows) { "python" } else { "python3" }
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[path = "support/mock_connection.rs"]
mod mock_connection;
use mock_connection::configure_mock;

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
    let deadline = Instant::now() + Duration::from_secs(60);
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

    configure_mock(&rt_dir, "deepseek", &mock_url);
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
            base_url_override: Default::default(),
            api_key_override: Default::default(),
            egress_mode_override: "cloud_direct".to_string(),
            dirty_files: Vec::new(),
            enable_package_proxy: false,
            proxy_offline_only: false,
            image_paths: Vec::new(),
            inline_images: Vec::new(),
            reasoning_effort: String::new(),
            ide_context: String::new(),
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

fn tool_step(id: &str, name: &str, args: serde_json::Value) -> (String, String) {
    let call = serde_json::json!({"index":0,"id":id,"function":{"name":name,"arguments":args.to_string()}});
    let event = serde_json::json!({"choices":[{"delta":{"tool_calls":[call]},"finish_reason":"tool_calls"}]});
    (
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".into(),
        format!("data: {event}\n\ndata: [DONE]\n\n"),
    )
}

// 只回放模型的工具选择。诊断、源码定位、编辑、快照和测试全部实际执行。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_repairs_harnix_core_with_live_diagnostics() {
    use serde_json::{Value, json};
    if !harnix_agent::default_sandbox_backend().is_available() {
        println!("缺少可用的系统沙箱，跳过本机 Agent 修复联调");
        return;
    }
    if !Command::new(harnixd::lsp::default_rust_analyzer_path())
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        println!("缺少可用的 rust-analyzer，跳过本机 Agent 修复联调");
        return;
    }
    let root = unique_test_dir("self");
    let _cleanup = DirCleanup(root.clone());
    let ws = root.join("core");
    fs::create_dir_all(ws.join("src")).unwrap();
    let src = include_str!("../../harnix-core/src/lib.rs")
        .split_once("#[cfg(test)]\nmod property_tests")
        .unwrap()
        .0;
    let good = "let mut column: u32 = 0;";
    let bad = "let mut column: u32 = \"broken\";";
    let file = ws.join("src/lib.rs");
    fs::write(&file, src.replace(good, bad)).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname=\"harnix-core\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
    )
    .unwrap();
    let (line, col) = src
        .lines()
        .enumerate()
        .find_map(|(i, l)| Some((i + 1, l.find("self.line_range(")? + 6)))
        .unwrap();
    let pos = |kind: &str| json!({"kind":kind,"path":"src/lib.rs","line":line,"column":col});
    let test = json!({"program":"cargo","args":["test","--offline","--lib"]});
    let done = json!({"choices":[{"delta":{"content":"已检查"},"finish_reason":"stop"}]});
    let (url, requests) = spawn_mock_llm_capture(vec![
        tool_step("d1", "lsp_diagnostics", json!({"path":"src/lib.rs"})),
        tool_step("definition", "lsp_navigate", pos("definition")),
        tool_step("refs", "lsp_navigate", pos("references")),
        tool_step("hover", "lsp_navigate", pos("hover")),
        tool_step("outline", "lsp_symbols", json!({"path":"src/lib.rs"})),
        tool_step("before", "proc_exec", test.clone()),
        tool_step(
            "fix",
            "fs_edit",
            json!({"path":"src/lib.rs","old_text":bad,"new_text":good}),
        ),
        tool_step("d2", "lsp_diagnostics", json!({"path":"src/lib.rs"})),
        tool_step("after", "proc_exec", test),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".into(),
            format!("data: {done}\n\ndata: [DONE]\n\n"),
        ),
    ])
    .await;
    configure_mock(&root.join("rt"), "deepseek", &url);
    let (mux, mut ctrl, stop, server) = spawn_test_daemon(&root.join("rt")).await;
    let events = subscribe_agent_events(&mux, &ws).await;
    let mut id = 0;
    let start = rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            prompt: "修复 LineMap 的类型错误并复测".into(),
            role: "implementer".into(),
            mode: "execute".into(),
            active_file: "src/lib.rs".into(),
            provider_override: "deepseek".into(),
            model_override: "deepseek-chat".into(),
            base_url_override: Default::default(),
            api_key_override: Default::default(),
            egress_mode_override: "cloud_direct".into(),
            enable_package_proxy: true,
            proxy_offline_only: true,
            image_paths: Vec::new(),
            ..Default::default()
        }),
    )
    .await;
    let control_envelope::Payload::AgentSessionTurnResp(turn) = start else {
        panic!("{start:?}")
    };
    assert!(turn.ok, "{}", turn.message);
    let done = wait_for_task_done(&events, &turn.task_id).await;
    assert_eq!(done.kind, "task_completed", "{done:?}");
    let records: Vec<Value> = events
        .lock()
        .await
        .iter()
        .filter(|e| e.kind == "tool_result")
        .map(|ev| serde_json::from_str::<Value>(&ev.detail_json).unwrap()["record"].clone())
        .collect();
    let _ = stop.send(());
    server.await.unwrap().unwrap();
    assert_eq!(records.len(), 9);
    let out = |i: usize| records[i]["output"].as_str().unwrap();
    for (i, r) in records.iter().enumerate() {
        println!(
            "{} {}",
            r["tool_name"],
            out(i).chars().take(270).collect::<String>()
        );
    }
    assert!(
        out(0).contains("[error] src/lib.rs:") && out(0).contains("u32"),
        "{}",
        out(0)
    );
    let decl = src
        .lines()
        .position(|l| l.contains("fn line_range("))
        .unwrap()
        + 1;
    assert!(
        out(1).contains(&format!("src/lib.rs:{decl}:")),
        "{}",
        out(1)
    );
    assert!(
        out(2).contains(&format!("src/lib.rs:{line}:"))
            && out(2).matches("src/lib.rs:").count() >= 3
    );
    assert!(out(3).contains("line_range"));
    assert!(
        records[4]["is_error"] == false
            && out(4).contains("符号大纲")
            && out(4).contains("line_range")
            && out(4).contains("(L"),
        "{}",
        out(4)
    );
    assert!(out(5).contains("E0308"));
    assert_eq!(fs::read_to_string(file).unwrap(), src);
    assert!(out(6).contains("快照"));
    assert!(
        records[7]["is_error"] == false && out(7).contains("本次语言服务未报告问题"),
        "{}",
        out(7)
    );
    assert_eq!(records[8]["exit_code"], 0, "{}", out(8));
    assert!(out(8).contains("test result: ok"));
    let reqs = requests.lock().await;
    assert!(reqs[0].contains("lsp_navigate") && reqs[0].contains("当前模式为 Execute"));
    assert!(!reqs[0].contains("当前工作在顾问模式"));
    assert!(reqs[6].contains("E0308") && reqs[9].contains("test result: ok"));
}

// 用单线程运行时确认等待命令时仍能处理停止请求。第二个工具和命令来自同一条模型回复。
#[tokio::test]
async fn cancel_during_command_skips_queued_edit() {
    use harnix_agent::{
        AgentRuntime, AgentRuntimeConfig, CommandOutput, ExecutionMode, SandboxBackend,
        SandboxError, SandboxPolicy, SessionTurnRequest,
    };
    use serde_json::json;
    struct WaitingCommand {
        started: tokio::sync::Notify,
        resume: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl SandboxBackend for WaitingCommand {
        fn name(&self) -> &'static str {
            "test"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn run(
            &self,
            _: &SandboxPolicy,
            _: &Path,
            _: &str,
            _: &[&str],
        ) -> Result<CommandOutput, SandboxError> {
            self.started.notify_one();
            let ok = self
                .resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .is_ok();
            Ok(CommandOutput {
                exit_code: if ok { 0 } else { 1 },
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                cancelled: false,
            })
        }
    }
    let root = unique_test_dir("cancel");
    let _cleanup = DirCleanup(root.clone());
    let ws = root.join("repo");
    fs::create_dir_all(&ws).unwrap();
    let file = ws.join("foo.rs");
    fs::write(&file, "fn before() {}\n").unwrap();
    let (resume, rx) = std::sync::mpsc::channel();
    let command = Arc::new(WaitingCommand {
        started: tokio::sync::Notify::new(),
        resume: std::sync::Mutex::new(rx),
    });
    let rt = Arc::new(
        Arc::into_inner(
            AgentRuntime::open(
                ws.clone(),
                root.join("state"),
                root.join("checkpoint"),
                AgentRuntimeConfig::default(),
            )
            .unwrap(),
        )
        .unwrap()
        .with_sandbox_override(command.clone()),
    );
    let calls = json!([
        {"index":0, "id":"check","function":{"name":"proc_exec","arguments":json!({"program":"cargo","args":["test"]}).to_string()}},
        {"index":1, "id":"edit","function":{"name":"fs_edit","arguments":json!({"path":"foo.rs","old_text":"before","new_text":"after"}).to_string()}}
    ]);
    let event = json!({"choices":[{"delta":{"tool_calls":calls},"finish_reason":"tool_calls"}]});
    let (url, _) = spawn_mock_llm_capture(vec![(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".into(),
        format!("data: {event}\n\ndata: [DONE]\n\n"),
    )])
    .await;
    rt.update_config(AgentRuntimeConfig {
        provider_connections: vec![harnix_workspace::config::ProviderConnectionConfig {
            id: "deepseek".into(),
            kind: "openai".into(),
            display_name: "Mock".into(),
            base_url: Some(url),
            credential_base_url: None,
        }],
        ..Default::default()
    })
    .await;
    let (session_id, task_id) = rt
        .start_session_turn(SessionTurnRequest {
            workspace_root: ws,
            session_id: None,
            prompt: "检查然后编辑".into(),
            mode: ExecutionMode::Execute,
            role: "implementer".into(),
            active_file: None,
            provider_override: Some("deepseek".into()),
            model_override: Some("deepseek-chat".into()),
            base_url_override: Default::default(),
            api_key_override: Default::default(),
            egress_mode_override: None,
            extra_instruction_files: vec![],
            dirty_files: vec![],
            implementer_model: None,
            enable_package_proxy: false,
            proxy_offline_only: true,
            image_paths: Vec::new(),
            inline_images: Vec::new(),
            reasoning_effort_override: None,
            ide_context: None,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), command.started.notified())
        .await
        .unwrap();
    let accepted = rt.cancel_task(&task_id).await;
    resume.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(session) = rt.load_session(&session_id)
                && session.status != "running"
            {
                break session;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    rt.shutdown().await;
    assert_eq!(fs::read_to_string(file).unwrap(), "fn before() {}\n");
    assert!(accepted);
    assert_eq!(result.status, "cancelled");
    assert_eq!(result.tool_records.len(), 2);
    assert_eq!(result.tool_records[0].exit_code, Some(0));
    assert!(result.tool_records[1].is_error && result.tool_records[1].output.contains("未执行"));
    assert!(result.snapshot_ids.is_empty());
}

#[tokio::test]
async fn lsp_implementation_and_call_hierarchy_and_headless_run() {
    use harnix_agent::DataEgressMode;
    use harnixd::agent::{HeadlessAgentRunOptions, run_headless_agent_task};
    use serde_json::json;

    let root = unique_test_dir("call-hier");
    let _cleanup = DirCleanup(root.clone());
    let ws = root.join("proj");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
    )
    .unwrap();
    let code = r#"pub trait Greeter {
    fn greet(&self) -> &'static str;
}

pub struct Bot;

impl Greeter for Bot {
    fn greet(&self) -> &'static str {
        helper()
    }
}

fn helper() -> &'static str {
    "hi"
}

pub fn entry(b: &Bot) -> &'static str {
    b.greet()
}
"#;
    fs::write(ws.join("src/lib.rs"), code).unwrap();

    // 1. D60 local_only 阻断外部 URL 的无头运行验证 + 本机模拟回环写 JSON
    let (url, _reqs) = spawn_mock_llm_capture(vec![(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".into(),
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices":[{"delta":{"content":"headless ok"},"finish_reason":"stop"}]})
        ),
    )])
    .await;
    let out_json = root.join("prov.json");
    let prov = run_headless_agent_task(HeadlessAgentRunOptions {
        workspace_root: ws.clone(),
        runtime_dir: root.join("rt"),
        prompt: "smoke".into(),
        provider: "custom".into(),
        model: "mock".into(),
        base_url: Some(url),
        api_key_env: None,
        egress_mode: DataEgressMode::LocalOnly,
        mode: harnix_agent::ExecutionMode::Execute,
        role: "implementer".into(),
        out_path: Some(out_json.clone()),
        require_verification: false,
        use_saved_credentials: false,
        image_paths: Vec::new(),
        session_id: None,
        output_schema: None,
        max_budget_usd: None,
        max_total_tokens: None,
    })
    .await
    .expect("headless run");
    assert_eq!(prov.status, "completed");
    assert!(out_json.is_file());

    let blocked = run_headless_agent_task(HeadlessAgentRunOptions {
        workspace_root: ws.clone(),
        runtime_dir: root.join("rt2"),
        prompt: "smoke".into(),
        provider: "deepseek".into(),
        model: "deepseek-chat".into(),
        base_url: Some("https://api.deepseek.com".into()),
        api_key_env: None,
        egress_mode: DataEgressMode::LocalOnly,
        mode: harnix_agent::ExecutionMode::Execute,
        role: "implementer".into(),
        out_path: None,
        require_verification: false,
        use_saved_credentials: false,
        image_paths: Vec::new(),
        session_id: None,
        output_schema: None,
        max_budget_usd: None,
        max_total_tokens: None,
    })
    .await
    .expect("returns provenance with error");
    assert_eq!(blocked.status, "failed");
    assert!(
        blocked
            .error
            .as_deref()
            .unwrap_or("")
            .contains("local_only")
    );

    // 2. 真实 rust-analyzer 测试 implementation / incoming_calls / outgoing_calls
    if !Command::new(harnixd::lsp::default_rust_analyzer_path())
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        println!("缺少 rust-analyzer，跳过调用链与实现查询测试");
        return;
    }
    let greet_decl_line = 2usize; // fn greet(&self)
    let greet_decl_col = 8usize;
    let greet_impl_line = 8usize;
    let greet_impl_col = 8usize;
    let helper_line = 13usize;
    let helper_col = 4usize;

    let (url_lsp, _) = spawn_mock_llm_capture(vec![
        tool_step(
            "imp",
            "lsp_navigate",
            json!({"kind":"implementation","path":"src/lib.rs","line":greet_decl_line,"column":greet_decl_col}),
        ),
        tool_step(
            "in",
            "lsp_navigate",
            json!({"kind":"incoming_calls","path":"src/lib.rs","line":helper_line,"column":helper_col}),
        ),
        tool_step(
            "out",
            "lsp_navigate",
            json!({"kind":"outgoing_calls","path":"src/lib.rs","line":greet_impl_line,"column":greet_impl_col}),
        ),
        tool_step("wsym", "lsp_symbols", json!({"query": "helper"})),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".into(),
            format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]})
            ),
        ),
    ])
    .await;
    let lsp_prov = run_headless_agent_task(HeadlessAgentRunOptions {
        workspace_root: ws,
        runtime_dir: root.join("rt-lsp"),
        prompt: "inspect call hierarchy".into(),
        provider: "custom".into(),
        model: "mock".into(),
        base_url: Some(url_lsp),
        api_key_env: None,
        egress_mode: DataEgressMode::LocalOnly,
        mode: harnix_agent::ExecutionMode::Execute,
        role: "implementer".into(),
        out_path: None,
        require_verification: false,
        use_saved_credentials: false,
        image_paths: Vec::new(),
        session_id: None,
        output_schema: None,
        max_budget_usd: None,
        max_total_tokens: None,
    })
    .await
    .expect("lsp call hierarchy");
    assert_eq!(lsp_prov.tool_records.len(), 4);
    assert!(
        lsp_prov.tool_records[0].output.contains("src/lib.rs:8:"),
        "implementation={}",
        lsp_prov.tool_records[0].output
    );
    assert!(
        lsp_prov.tool_records[1].output.contains("greet"),
        "incoming_calls={}",
        lsp_prov.tool_records[1].output
    );
    assert!(
        lsp_prov.tool_records[2].output.contains("helper"),
        "outgoing_calls={}",
        lsp_prov.tool_records[2].output
    );
    assert!(
        !lsp_prov.tool_records[3].is_error
            && lsp_prov.tool_records[3].output.contains("helper")
            && lsp_prov.tool_records[3].output.contains("src/lib.rs:"),
        "headless workspace_symbol={}",
        lsp_prov.tool_records[3].output
    );
}

#[cfg(unix)]
#[tokio::test]
async fn go_diagnostics_quick_fix_and_agent_repair_with_mock_gopls() {
    use harnix_protocol::{LspDocSyncReq, LspQueryReq};
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    let root = unique_test_dir("go-mock-repair");
    let _cleanup = DirCleanup(root.clone());
    let ws = root.join("ws");
    let rt = root.join("rt");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("go.mod"), "module example.com/demo\n\ngo 1.24\n").unwrap();
    let main_go = ws.join("main.go");
    let broken = "package main\n\nfunc main() {\n\tx := 1\n}\n";
    fs::write(&main_go, broken).unwrap();

    // 明确使用模拟 Go 语言服务验证 Harnix 侧诊断、quickfix 和 Agent 修复链路
    let mock_gopls = root.join("mock_gopls.py");
    fs::write(
        &mock_gopls,
        r#"#!/usr/bin/env python3
import json, sys, urllib.parse

def read_msg():
    cl = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode("ascii", "ignore").strip()
        if not s:
            break
        if s.lower().startswith("content-length:"):
            cl = int(s.split(":", 1)[1].strip())
    if cl is None:
        return None
    return json.loads(sys.stdin.buffer.read(cl).decode("utf-8"))

def send_msg(obj):
    data = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode("ascii") + data)
    sys.stdout.buffer.flush()

last_text = ""
last_uri = ""
while True:
    msg = read_msg()
    if msg is None:
        break
    m = msg.get("method")
    mid = msg.get("id")
    if m == "initialize":
        send_msg({"jsonrpc":"2.0","id":mid,"result":{"capabilities":{"textDocumentSync":1,"codeActionProvider":{"resolveProvider":True}}}})
    elif m == "textDocument/didOpen":
        td = msg["params"]["textDocument"]
        last_uri = td["uri"]
        last_text = td["text"]
        diags = []
        if "\tx := 1" in last_text:
            diags.append({"range":{"start":{"line":3,"character":1},"end":{"line":3,"character":2}},"severity":1,"source":"compiler","message":"declared and not used: x"})
        send_msg({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":last_uri,"version":td["version"],"diagnostics":diags}})
    elif m == "textDocument/didChange":
        last_uri = msg["params"]["textDocument"]["uri"]
        last_text = msg["params"]["contentChanges"][0]["text"]
    elif m == "textDocument/codeAction":
        actions = []
        if "\tx := 1" in last_text:
            actions.append({
                "title": "Replace x with _",
                "kind": "quickfix",
                "isPreferred": True,
                "data": {"uri": last_uri}
            })
        send_msg({"jsonrpc":"2.0","id":mid,"result":actions})
    elif m == "codeAction/resolve":
        item = msg["params"]
        u = item["data"]["uri"]
        item["edit"] = {"changes": {u: [{"range":{"start":{"line":3,"character":1},"end":{"line":3,"character":2}},"newText":"_"}]}}
        send_msg({"jsonrpc":"2.0","id":mid,"result":item})
    elif m == "shutdown":
        send_msg({"jsonrpc":"2.0","id":mid,"result":None})
    elif m == "exit":
        break
"#,
    )
    .unwrap();
    fs::set_permissions(&mock_gopls, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(ws.join(".harnix")).unwrap();
    fs::write(
        ws.join(".harnix/config.toml"),
        format!(
            "[workspace]\ntrusted = true\n[lsp]\ngopls_path = \"{}\"\n",
            mock_gopls.display()
        ),
    )
    .unwrap();

    let (_mux, mut client, end, server) = spawn_test_daemon(&rt).await;
    let ws_str = ws.display().to_string();
    let main_str = main_go.display().to_string();

    // 1. 验证桌面/服务端 LSP code_action + codeAction/resolve 对 Go 文件生效
    async fn send_go(
        ctrl: &mut MuxStream,
        p: control_envelope::Payload,
    ) -> control_envelope::Payload {
        let env = ControlEnvelope {
            id: 1,
            payload: Some(p),
        };
        write_frame(ctrl, &env, &mut Vec::new()).await.unwrap();
        let resp: ControlEnvelope = read_frame(ctrl, &mut Vec::new()).await.unwrap().unwrap();
        resp.payload.unwrap()
    }
    assert!(matches!(
        send_go(
            &mut client,
            control_envelope::Payload::LspDocSyncReq(LspDocSyncReq {
                workspace_root: ws_str.clone(),
                language: "go".into(),
                file_path: main_str.clone(),
                action: "open".into(),
                version: 1,
                text: broken.into(),
            })
        )
        .await,
        control_envelope::Payload::LspDocSyncResp(r) if r.ok
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;
    let control_envelope::Payload::LspQueryResp(qf_resp) = send_go(
        &mut client,
        control_envelope::Payload::LspQueryReq(LspQueryReq {
            workspace_root: ws_str.clone(),
            language: "go".into(),
            kind: "code_action".into(),
            file_path: main_str.clone(),
            line: 3,
            col_utf16: 1,
            query: String::new(),
        }),
    )
    .await
    else {
        panic!("expected LspQueryResp");
    };
    assert_eq!(qf_resp.code_actions.len(), 1);
    assert_eq!(qf_resp.code_actions[0].title, "Replace x with _");
    assert!(qf_resp.code_actions[0].is_preferred);
    assert_eq!(qf_resp.code_actions[0].edits[0].new_text, "_");
    let _ = end.send(());
    server.await.unwrap().unwrap();

    // 2. 验证 headless Agent 走模拟 gopls 完成诊断 -> 修复 -> 复检闭环
    let sse = |body: serde_json::Value| {
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            format!("data: {body}\n\ndata: [DONE]\n\n"),
        )
    };
    let tool = |cid: &str, name: &str, args: serde_json::Value| {
        sse(json!({
            "choices":[{"delta":{"tool_calls":[{"index":0,"id":cid,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]
        }))
    };
    let (url, _) = spawn_mock_llm_capture(vec![
        tool("d1", "lsp_diagnostics", json!({"path":"main.go"})),
        tool(
            "e1",
            "fs_edit",
            json!({"path":"main.go","old_text":"\tx := 1\n","new_text":"\t_ = 1\n","summary":"fix unused var"}),
        ),
        tool("d2", "lsp_diagnostics", json!({"path":"main.go"})),
        sse(json!({"choices":[{"delta":{"content":"go fixed"},"finish_reason":"stop"}]})),
    ])
    .await;
    let prov = harnixd::agent::run_headless_agent_task(harnixd::agent::HeadlessAgentRunOptions {
        workspace_root: ws.clone(),
        runtime_dir: root.join("rt-agent"),
        prompt: "fix go unused variable".into(),
        provider: "custom".into(),
        model: "mock-go".into(),
        base_url: Some(url),
        api_key_env: None,
        egress_mode: harnix_agent::DataEgressMode::LocalOnly,
        mode: harnix_agent::ExecutionMode::Execute,
        role: "implementer".into(),
        out_path: None,
        require_verification: false,
        use_saved_credentials: false,
        image_paths: Vec::new(),
        session_id: None,
        output_schema: None,
        max_budget_usd: None,
        max_total_tokens: None,
    })
    .await
    .expect("go agent repair");
    assert_eq!(prov.status, "completed");
    assert!(
        prov.tool_records[0]
            .output
            .contains("declared and not used: x"),
        "d1={}",
        prov.tool_records[0].output
    );
    assert!(
        prov.tool_records[2].output.contains("未报告问题"),
        "d2={}",
        prov.tool_records[2].output
    );
    assert_eq!(
        fs::read_to_string(&main_go).unwrap(),
        "package main\n\nfunc main() {\n\t_ = 1\n}\n"
    );
}

#[tokio::test]
async fn batch_patch_decision_and_rebase_rpc_e2e() {
    use harnix_protocol::{
        AgentPatchBatchDecisionReq, AgentPatchBatchItem, AgentPatchRebaseReq, AgentStatusReq,
    };
    use serde_json::json;

    let root = unique_test_dir("batch-rpc");
    let _cleanup = DirCleanup(root.clone());
    let ws = root.join("ws");
    let rt = root.join("rt");
    fs::create_dir_all(&ws).unwrap();
    let f_a = ws.join("a.txt");
    let f_b = ws.join("b.txt");
    fs::write(&f_a, "1\n2\n3\n4\n5\n").unwrap();
    fs::write(&f_b, "old-b\n").unwrap();

    let sse = |body: serde_json::Value| {
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            format!("data: {body}\n\ndata: [DONE]\n\n"),
        )
    };
    let tool = |cid: &str, name: &str, args: serde_json::Value| {
        sse(json!({
            "choices":[{"delta":{"tool_calls":[{"index":0,"id":cid,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]
        }))
    };
    let (mock_url, _) = spawn_mock_llm_capture(vec![
        tool(
            "e1",
            "fs_edit",
            json!({"path":"a.txt","old_text":"5\n","new_text":"FIVE\n","summary":"edit a"}),
        ),
        tool(
            "e2",
            "fs_edit",
            json!({"path":"b.txt","old_text":"old-b\n","new_text":"new-b\n","summary":"edit b"}),
        ),
        sse(json!({"choices":[{"delta":{"content":"proposed"},"finish_reason":"stop"}]})),
    ])
    .await;

    configure_mock(&rt, "custom", &mock_url);
    let (_mux, mut client, end, server) = spawn_test_daemon(&rt).await;
    let ws_str = ws.display().to_string();
    let mut seq = 1u64;
    async fn call(
        ctrl: &mut MuxStream,
        seq: &mut u64,
        p: control_envelope::Payload,
    ) -> control_envelope::Payload {
        let env = ControlEnvelope {
            id: *seq,
            payload: Some(p),
        };
        *seq += 1;
        write_frame(ctrl, &env, &mut Vec::new()).await.unwrap();
        let resp: ControlEnvelope = read_frame(ctrl, &mut Vec::new()).await.unwrap().unwrap();
        resp.payload.unwrap()
    }

    let control_envelope::Payload::AgentSessionTurnResp(turn) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws_str.clone(),
            session_id: String::new(),
            prompt: "edit two files".into(),
            mode: "advisor".into(),
            role: "implementer".into(),
            provider_override: "custom".into(),
            model_override: "mock".into(),
            base_url_override: Default::default(),
            egress_mode_override: "local_only".into(),
            ..Default::default()
        }),
    )
    .await
    else {
        panic!("expected turn resp");
    };
    assert!(turn.ok, "{}", turn.message);

    // 等 Advisor 任务结束并产生 2 个待审补丁
    let deadline = Instant::now() + Duration::from_secs(10);
    let patches = loop {
        let control_envelope::Payload::AgentStatusResp(st) = call(
            &mut client,
            &mut seq,
            control_envelope::Payload::AgentStatusReq(AgentStatusReq {
                workspace_root: ws_str.clone(),
            }),
        )
        .await
        else {
            panic!("expected status");
        };
        if st.pending_patches.len() == 2 && st.active_task_status != "running" {
            break st.pending_patches;
        }
        assert!(Instant::now() < deadline, "timeout waiting for 2 patches");
        tokio::time::sleep(Duration::from_millis(80)).await;
    };

    // 外部改写 a.txt 第 1 行 -> AgentStatusResp 应标记 disk_conflicted
    fs::write(&f_a, "ONE\n2\n3\n4\n5\n").unwrap();
    let control_envelope::Payload::AgentStatusResp(st_conf) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentStatusReq(AgentStatusReq {
            workspace_root: ws_str.clone(),
        }),
    )
    .await
    else {
        panic!("expected status");
    };
    let pa = st_conf
        .pending_patches
        .iter()
        .find(|p| p.rel_path == "a.txt")
        .unwrap();
    assert!(pa.disk_conflicted);

    // 三方合并刷新 a.txt
    let control_envelope::Payload::AgentPatchRebaseResp(rb) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentPatchRebaseReq(AgentPatchRebaseReq {
            workspace_root: ws_str.clone(),
            patch_id: pa.patch_id.clone(),
            is_trusted_input: true,
        }),
    )
    .await
    else {
        panic!("expected rebase resp");
    };
    assert!(rb.ok, "{}", rb.message);

    // 刷新状态拿到新令牌并原子批量落地
    let control_envelope::Payload::AgentStatusResp(st_ok) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentStatusReq(AgentStatusReq {
            workspace_root: ws_str.clone(),
        }),
    )
    .await
    else {
        panic!("expected status");
    };
    assert_eq!(patches.len(), 2);
    let items: Vec<AgentPatchBatchItem> = st_ok
        .pending_patches
        .iter()
        .map(|p| {
            assert!(!p.disk_conflicted);
            AgentPatchBatchItem {
                patch_id: p.patch_id.clone(),
                approval_token: p.approval_token.clone(),
                accepted_hunks: Vec::new(),
            }
        })
        .collect();
    let control_envelope::Payload::AgentPatchBatchDecisionResp(batch) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentPatchBatchDecisionReq(AgentPatchBatchDecisionReq {
            workspace_root: ws_str.clone(),
            items,
            approved: true,
            is_trusted_input: true,
            dirty_files: Vec::new(),
        }),
    )
    .await
    else {
        panic!("expected batch resp");
    };
    assert!(batch.ok, "{}", batch.message);
    assert_eq!(batch.applied_patch_ids.len(), 2);
    assert!(!batch.snapshot_id.is_empty());
    assert_eq!(fs::read_to_string(&f_a).unwrap(), "ONE\n2\n3\n4\nFIVE\n");
    assert_eq!(fs::read_to_string(&f_b).unwrap(), "new-b\n");

    let _ = end.send(());
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn graceful_pause_rpc_and_headless_verification_nudge_e2e() {
    use harnix_protocol::{AgentCancelReq, AgentSessionGetReq};
    use serde_json::json;

    let root = unique_test_dir("pause-verify-e2e");
    let _cleanup = DirCleanup(root.clone());
    let ws = root.join("ws");
    let rt = root.join("rt");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("demo.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();

    let sse = |body: serde_json::Value| {
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            format!("data: {body}\n\ndata: [DONE]\n\n"),
        )
    };
    let tool = |cid: &str, name: &str, args: serde_json::Value| {
        sse(json!({
            "choices":[{"delta":{"tool_calls":[{"index":0,"id":cid,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]
        }))
    };

    // 1. headless require_verification: 改完未测提醒 1 次 -> 执行 ls 仍然没有验证代码
    let (v_url, _) = spawn_mock_llm_capture(vec![
        tool(
            "e1",
            "fs_edit",
            json!({"path":"demo.rs","old_text":"1","new_text":"9","summary":"update"}),
        ),
        sse(json!({"choices":[{"delta":{"content":"done early"},"finish_reason":"stop"}]})),
        tool(
            "p1",
            "proc_exec",
            json!({"program":"ls","args":["demo.rs"]}),
        ),
        sse(json!({"choices":[{"delta":{"content":"verified"},"finish_reason":"stop"}]})),
    ])
    .await;
    let prov = harnixd::agent::run_headless_agent_task(harnixd::agent::HeadlessAgentRunOptions {
        workspace_root: ws.clone(),
        runtime_dir: root.join("rt-verify"),
        prompt: "update demo.rs".into(),
        provider: "custom".into(),
        model: "mock".into(),
        base_url: Some(v_url),
        api_key_env: None,
        egress_mode: harnix_agent::DataEgressMode::LocalOnly,
        mode: harnix_agent::ExecutionMode::Execute,
        role: "implementer".into(),
        out_path: None,
        require_verification: true,
        use_saved_credentials: false,
        image_paths: Vec::new(),
        session_id: None,
        output_schema: None,
        max_budget_usd: None,
        max_total_tokens: None,
    })
    .await
    .expect("headless verify");
    assert_eq!(prov.status, "failed");
    assert_eq!(prov.modified_files, vec!["demo.rs".to_string()]);
    assert_eq!(prov.verification_status, "unverified");

    // 2. AgentCancelReq { pause_after_step: true } 端到端优雅暂停
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (hit_tx, hit_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let _ = sock.read(&mut buf).await;
        let _ = hit_tx.send(());
        let body = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"tp","type":"function","function":{"name":"task_plan","arguments":json!({"steps":[{"title":"next step","status":"pending"}]}).to_string()}}]}}]})
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    });

    configure_mock(&rt, "custom", &format!("http://{addr}/v1"));
    let (_mux, mut client, end, server) = spawn_test_daemon(&rt).await;
    let ws_str = ws.display().to_string();
    let mut seq = 1u64;
    async fn call(
        ctrl: &mut MuxStream,
        seq: &mut u64,
        p: control_envelope::Payload,
    ) -> control_envelope::Payload {
        let env = ControlEnvelope {
            id: *seq,
            payload: Some(p),
        };
        *seq += 1;
        write_frame(ctrl, &env, &mut Vec::new()).await.unwrap();
        let resp: ControlEnvelope = read_frame(ctrl, &mut Vec::new()).await.unwrap().unwrap();
        resp.payload.unwrap()
    }
    let control_envelope::Payload::AgentSessionTurnResp(turn) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws_str.clone(),
            prompt: "pause me".into(),
            mode: "execute".into(),
            role: "implementer".into(),
            provider_override: "custom".into(),
            model_override: "mock".into(),
            base_url_override: Default::default(),
            egress_mode_override: "local_only".into(),
            ..Default::default()
        }),
    )
    .await
    else {
        panic!("expected turn resp");
    };
    assert!(turn.ok);
    let _ = hit_rx.await;
    let control_envelope::Payload::AgentCancelResp(cancel) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentCancelReq(AgentCancelReq {
            workspace_root: ws_str.clone(),
            task_id: turn.task_id.clone(),
            pause_after_step: true,
        }),
    )
    .await
    else {
        panic!("expected cancel resp");
    };
    assert!(cancel.ok && cancel.message.contains("暂停"));

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let control_envelope::Payload::AgentSessionGetResp(get) = call(
            &mut client,
            &mut seq,
            control_envelope::Payload::AgentSessionGetReq(AgentSessionGetReq {
                workspace_root: ws_str.clone(),
                session_id: turn.session_id.clone(),
            }),
        )
        .await
        else {
            panic!("expected get resp");
        };
        if get.ok {
            let v: serde_json::Value = serde_json::from_str(&get.session_json).unwrap();
            if v["status"] != "running" {
                assert_eq!(v["status"], "paused");
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for paused status"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let _ = end.send(());
    server.await.unwrap().unwrap();
}

fn host_go_mod_version() -> &'static str {
    let minor = std::process::Command::new("go")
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
async fn go_real_gopls_diagnostics_and_sandbox_go_test_agent_repair() {
    if ![("go", "version"), ("gopls", "version")]
        .iter()
        .all(|(bin, arg)| {
            std::process::Command::new(bin)
                .arg(arg)
                .output()
                .is_ok_and(|out| out.status.success())
        })
    {
        println!("跳过真实 gopls + 沙箱 go test 闭环，未找到可用的 go 和 gopls");
        return;
    }

    let root = unique_test_dir("real-gopls-agent");
    let _cleanup = DirCleanup(root.clone());
    let ws = root.join("ws");
    fs::create_dir_all(ws.join(".harnix")).unwrap();
    let lsp_timeout = if cfg!(windows) {
        // gopls 首次冷启动在 Windows 上可能超过默认 15 秒，只在 Windows 放宽。
        "\n[lsp]\nrequest_timeout_ms = 30000\n"
    } else {
        ""
    };
    fs::write(
        ws.join(".harnix/config.toml"),
        format!("[workspace]\ntrusted = true\n{lsp_timeout}"),
    )
    .unwrap();
    fs::write(
        ws.join("go.mod"),
        format!(
            "module example.org/realgo\n\ngo {}\n",
            host_go_mod_version()
        ),
    )
    .unwrap();
    fs::write(
        ws.join("math.go"),
        "package realgo\n\nfunc Add(a, b int) int {\n\treturn \"bad\"\n}\n",
    )
    .unwrap();
    fs::write(
        ws.join("math_test.go"),
        "package realgo\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(2, 3) != 5 {\n\t\tt.Fatal(\"unexpected sum\")\n\t}\n}\n",
    )
    .unwrap();

    use serde_json::json;
    let sse = |body: serde_json::Value| {
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            format!("data: {body}\n\ndata: [DONE]\n\n"),
        )
    };
    let tool = |cid: &str, name: &str, args: serde_json::Value| {
        sse(json!({
            "choices":[{"delta":{"tool_calls":[{"index":0,"id":cid,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]
        }))
    };
    let (url, _) = spawn_mock_llm_capture(vec![
        tool("p1", "project_context", json!({})),
        tool("d1", "lsp_diagnostics", json!({"path":"math.go"})),
        tool(
            "e1",
            "fs_edit",
            json!({"path":"math.go","old_text":"\treturn \"bad\"\n","new_text":"\treturn a + b\n","summary":"fix return type"}),
        ),
        tool("d2", "lsp_diagnostics", json!({"path":"math.go"})),
        tool(
            "t1",
            "proc_exec",
            json!({"program":"go","args":["test","./..."],"timeout_secs":120}),
        ),
        sse(json!({"choices":[{"delta":{"content":"real go fixed and verified"},"finish_reason":"stop"}]})),
    ])
    .await;

    let prov = harnixd::agent::run_headless_agent_task(harnixd::agent::HeadlessAgentRunOptions {
        workspace_root: ws.clone(),
        runtime_dir: root.join("rt-agent"),
        prompt: "inspect, fix go compile error, and run go test".into(),
        provider: "custom".into(),
        model: "mock-real-go".into(),
        base_url: Some(url),
        api_key_env: None,
        egress_mode: harnix_agent::DataEgressMode::LocalOnly,
        mode: harnix_agent::ExecutionMode::Execute,
        role: "implementer".into(),
        out_path: None,
        require_verification: false,
        use_saved_credentials: false,
        image_paths: Vec::new(),
        session_id: None,
        output_schema: None,
        max_budget_usd: None,
        max_total_tokens: None,
    })
    .await
    .expect("real gopls agent repair");

    assert_eq!(prov.status, "completed");
    assert_eq!(prov.tool_records.len(), 5, "{:?}", prov.tool_records);
    let ctx_out = &prov.tool_records[0].output;
    assert!(ctx_out.contains("Go (go.mod)"), "{ctx_out}");
    assert!(ctx_out.contains("math_test.go"), "{ctx_out}");
    assert!(ctx_out.contains("go test ./..."), "{ctx_out}");
    assert!(
        prov.tool_records[1].is_error || prov.tool_records[1].output.contains("cannot use"),
        "d1={}",
        prov.tool_records[1].output
    );
    assert!(
        prov.tool_records[1].output.contains("string")
            || prov.tool_records[1].output.contains("cannot use"),
        "d1={}",
        prov.tool_records[1].output
    );
    assert!(
        !prov.tool_records[2].is_error,
        "e1={}",
        prov.tool_records[2].output
    );
    assert!(
        !prov.tool_records[3].is_error,
        "d2={}",
        prov.tool_records[3].output
    );
    assert_eq!(
        prov.tool_records[4].exit_code,
        Some(0),
        "go test output: {}",
        prov.tool_records[4].output
    );
    assert_eq!(prov.modified_files, vec!["math.go"]);
    assert_eq!(prov.verification_status, "verified");
    assert_eq!(
        prov.last_verification_command.as_deref(),
        Some("go test ./...")
    );
}

#[tokio::test]
async fn ts_and_python_real_lsp_diagnostics_and_agent_repair() {
    let ts_bin = harnixd::lsp::default_ts_server_path();
    let py_bin = harnixd::lsp::default_python_server_path();
    let has_ts = std::process::Command::new(&ts_bin)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
        && std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
    let has_py = std::process::Command::new(&py_bin)
        .arg("--version")
        .output()
        .is_ok()
        && std::process::Command::new(python_executable())
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
    if !has_ts || !has_py {
        println!("跳过 TS/Python 真实 LSP + 沙箱测试闭环 (has_ts={has_ts}, has_py={has_py})");
        return;
    }

    use serde_json::json;
    let sse = |body: serde_json::Value| {
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            format!("data: {body}\n\ndata: [DONE]\n\n"),
        )
    };
    let tool = |cid: &str, name: &str, args: serde_json::Value| {
        sse(json!({
            "choices":[{"delta":{"tool_calls":[{"index":0,"id":cid,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]
        }))
    };

    // 1. TypeScript + node --test
    {
        let root = unique_test_dir("real-ts-agent");
        let _cleanup = DirCleanup(root.clone());
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".harnix")).unwrap();
        fs::write(
            ws.join(".harnix/config.toml"),
            "[workspace]\ntrusted = true\n",
        )
        .unwrap();
        fs::write(
            ws.join("package.json"),
            r#"{"name":"real-ts-agent","type":"module","scripts":{"test":"node --test math.test.ts"}}"#,
        )
        .unwrap();
        fs::write(
            ws.join("tsconfig.json"),
            r#"{"compilerOptions":{"target":"ES2022","module":"ESNext","moduleResolution":"bundler","strict":true,"allowImportingTsExtensions":true,"noEmit":true},"include":["*.ts"]}"#,
        )
        .unwrap();
        fs::write(
            ws.join("math.ts"),
            "export function add(a: number, b: number): number {\n  return \"bad\";\n}\n",
        )
        .unwrap();
        fs::write(
            ws.join("math.test.ts"),
            "import test from \"node:test\";\nimport assert from \"node:assert/strict\";\nimport { add } from \"./math.ts\";\n\ntest(\"add\", () => {\n  assert.equal(add(2, 3), 5);\n});\n",
        )
        .unwrap();

        let (url, _) = spawn_mock_llm_capture(vec![
            tool("p1", "project_context", json!({})),
            tool("d1", "lsp_diagnostics", json!({"path":"math.ts"})),
            tool(
                "e1",
                "fs_edit",
                json!({"path":"math.ts","old_text":"  return \"bad\";\n","new_text":"  return a + b;\n","summary":"fix ts return type"}),
            ),
            tool("d2", "lsp_diagnostics", json!({"path":"math.ts"})),
            tool(
                "t1",
                "proc_exec",
                json!({"program":"node","args":["--test","math.test.ts"],"timeout_secs":60}),
            ),
            sse(json!({"choices":[{"delta":{"content":"real ts fixed and verified"},"finish_reason":"stop"}]})),
        ])
        .await;

        let prov =
            harnixd::agent::run_headless_agent_task(harnixd::agent::HeadlessAgentRunOptions {
                workspace_root: ws.clone(),
                runtime_dir: root.join("rt-agent"),
                prompt: "inspect, fix ts error, and run node --test".into(),
                provider: "custom".into(),
                model: "mock-real-ts".into(),
                base_url: Some(url),
                api_key_env: None,
                egress_mode: harnix_agent::DataEgressMode::LocalOnly,
                mode: harnix_agent::ExecutionMode::Execute,
                role: "implementer".into(),
                out_path: None,
                require_verification: false,
                use_saved_credentials: false,
                image_paths: Vec::new(),
                session_id: None,
                output_schema: None,
                max_budget_usd: None,
                max_total_tokens: None,
            })
            .await
            .expect("real ts agent repair");

        assert_eq!(prov.status, "completed");
        assert_eq!(prov.tool_records.len(), 5, "{:?}", prov.tool_records);
        assert!(
            prov.tool_records[0].output.contains("real-ts-agent")
                || prov.tool_records[0].output.contains("package.json"),
            "p1={}",
            prov.tool_records[0].output
        );
        assert!(
            prov.tool_records[1].is_error
                || prov.tool_records[1]
                    .output
                    .to_ascii_lowercase()
                    .contains("string"),
            "d1={}",
            prov.tool_records[1].output
        );
        assert!(
            !prov.tool_records[2].is_error,
            "e1={}",
            prov.tool_records[2].output
        );
        assert!(
            !prov.tool_records[3].is_error,
            "d2={}",
            prov.tool_records[3].output
        );
        assert_eq!(
            prov.tool_records[4].exit_code,
            Some(0),
            "node --test output: {}",
            prov.tool_records[4].output
        );
        assert_eq!(prov.modified_files, vec!["math.ts"]);
        assert_eq!(prov.verification_status, "verified");
    }

    // 2. Python + python3 -m unittest
    {
        let root = unique_test_dir("real-py-agent");
        let _cleanup = DirCleanup(root.clone());
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".harnix")).unwrap();
        fs::write(
            ws.join(".harnix/config.toml"),
            "[workspace]\ntrusted = true\n",
        )
        .unwrap();
        fs::write(
            ws.join("pyproject.toml"),
            "[project]\nname = \"real-py-agent\"\nversion = \"0.1.0\"\n\n[tool.pyright]\ntypeCheckingMode = \"basic\"\n",
        )
        .unwrap();
        fs::write(
            ws.join("math_mod.py"),
            "def add(a: int, b: int) -> int:\n    return \"bad\"\n",
        )
        .unwrap();
        fs::write(
            ws.join("test_math.py"),
            "import unittest\nfrom math_mod import add\n\nclass TestMath(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n",
        )
        .unwrap();

        let (url, _) = spawn_mock_llm_capture(vec![
            tool("p1", "project_context", json!({})),
            tool("d1", "lsp_diagnostics", json!({"path":"math_mod.py"})),
            tool(
                "e1",
                "fs_edit",
                json!({"path":"math_mod.py","old_text":"    return \"bad\"\n","new_text":"    return a + b\n","summary":"fix py return type"}),
            ),
            tool("d2", "lsp_diagnostics", json!({"path":"math_mod.py"})),
            tool(
                "t1",
                "proc_exec",
                json!({"program":python_executable(),"args":["-m","unittest"],"timeout_secs":60}),
            ),
            sse(json!({"choices":[{"delta":{"content":"real py fixed and verified"},"finish_reason":"stop"}]})),
        ])
        .await;

        let prov =
            harnixd::agent::run_headless_agent_task(harnixd::agent::HeadlessAgentRunOptions {
                workspace_root: ws.clone(),
                runtime_dir: root.join("rt-agent"),
                prompt: "inspect, fix python error, and run unittest".into(),
                provider: "custom".into(),
                model: "mock-real-py".into(),
                base_url: Some(url),
                api_key_env: None,
                egress_mode: harnix_agent::DataEgressMode::LocalOnly,
                mode: harnix_agent::ExecutionMode::Execute,
                role: "implementer".into(),
                out_path: None,
                require_verification: false,
                use_saved_credentials: false,
                image_paths: Vec::new(),
                session_id: None,
                output_schema: None,
                max_budget_usd: None,
                max_total_tokens: None,
            })
            .await
            .expect("real py agent repair");

        assert_eq!(prov.status, "completed");
        assert_eq!(prov.tool_records.len(), 5, "{:?}", prov.tool_records);
        assert!(
            prov.tool_records[0].output.contains("real-py-agent")
                || prov.tool_records[0].output.contains("pyproject.toml"),
            "p1={}",
            prov.tool_records[0].output
        );
        assert!(
            prov.tool_records[1].is_error
                || prov.tool_records[1]
                    .output
                    .to_ascii_lowercase()
                    .contains("not assignable")
                || prov.tool_records[1]
                    .output
                    .to_ascii_lowercase()
                    .contains("str"),
            "d1={}",
            prov.tool_records[1].output
        );
        assert!(
            !prov.tool_records[2].is_error,
            "e1={}",
            prov.tool_records[2].output
        );
        assert!(
            !prov.tool_records[3].is_error,
            "d2={}",
            prov.tool_records[3].output
        );
        assert_eq!(
            prov.tool_records[4].exit_code,
            Some(0),
            "python3 -m unittest output: {}",
            prov.tool_records[4].output
        );
        assert_eq!(prov.modified_files, vec!["math_mod.py"]);
        assert_eq!(prov.verification_status, "verified");
    }
}

#[tokio::test]
async fn long_session_over_30_steps_with_compaction_and_recovery() {
    let root = unique_test_dir("long-30plus-compact");
    let _cleanup = DirCleanup(root.clone());
    let ws = root.join("ws");
    let rt_dir = root.join("rt-agent");
    fs::create_dir_all(ws.join(".harnix")).unwrap();
    fs::create_dir_all(ws.join("pkg")).unwrap();
    fs::write(
        ws.join(".harnix/config.toml"),
        "[workspace]\ntrusted = true\n",
    )
    .unwrap();
    fs::write(
        ws.join("pyproject.toml"),
        "[project]\nname = \"long-session-demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(ws.join("pkg/__init__.py"), "").unwrap();
    fs::write(
        ws.join("pkg/mod_a.py"),
        "def add(a: int, b: int) -> int:\n    return a - b\n",
    )
    .unwrap();
    fs::write(
        ws.join("pkg/mod_b.py"),
        "def mul(a: int, b: int) -> int:\n    return a + b\n",
    )
    .unwrap();
    fs::write(
        ws.join("test_mods.py"),
        "import unittest\nfrom pkg.mod_a import add\nfrom pkg.mod_b import mul\n\nclass TestMods(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n    def test_mul(self):\n        self.assertEqual(mul(3, 4), 12)\n",
    )
    .unwrap();
    // 准备多个小模块供多轮只读探索，避免触发 duplicate_readonly 熔断
    for i in 1..=12 {
        fs::write(
            ws.join(format!("pkg/extra_{i}.py")),
            format!("def helper_{i}(x: int) -> int:\n    return x + {i}\n"),
        )
        .unwrap();
    }

    use serde_json::json;
    let mut steps: Vec<(serde_json::Value, Option<u64>)> = Vec::new();
    // 步 1: 写入 4 阶段计划
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c01","type":"function","function":{"name":"task_plan","arguments":json!({
            "steps":[
                {"id":"1","title":"探索工作区","status":"in_progress"},
                {"id":"2","title":"修复 mod_a","status":"pending"},
                {"id":"3","title":"修复 mod_b","status":"pending"},
                {"id":"4","title":"运行测试验证","status":"pending"}
            ]
        }).to_string()}}]}}]}),
        Some(1200),
    ));
    // 步 2: 项目上下文
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c02","type":"function","function":{"name":"project_context","arguments":"{}"}}]}}]}),
        Some(1800),
    ));
    // 步 3..=14: 逐个读取 extra_1..=extra_12
    for i in 1..=12 {
        steps.push((
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":format!("r{i:02}"),"type":"function","function":{"name":"fs_read","arguments":json!({"path":format!("pkg/extra_{i}.py"),"start_line":1,"end_line":20}).to_string()}}]}}]}),
            Some(2500 + (i as u64) * 200),
        ));
    }
    // 步 15: 查找文件
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"f01","type":"function","function":{"name":"fs_find","arguments":json!({"pattern":"*.py"}).to_string()}}]}}]}),
        Some(6000),
    ));
    // 步 16: 返回高水位 usage (>75% of 128k = 96k)，触发第 17 步前的两阶段自动压缩
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"s01","type":"function","function":{"name":"fs_search","arguments":json!({"query":"def add"}).to_string()}}]}}],"usage":{"prompt_tokens":105000,"completion_tokens":40}}),
        None,
    ));
    // 步 17..=20: 压缩后继续读取目标与测试
    for (cid, path) in [
        ("t17", "pkg/mod_a.py"),
        ("t18", "pkg/mod_b.py"),
        ("t19", "test_mods.py"),
        ("t20", "pyproject.toml"),
    ] {
        steps.push((
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":cid,"type":"function","function":{"name":"fs_read","arguments":json!({"path":path,"start_line":1,"end_line":40}).to_string()}}]}}]}),
            Some(4200),
        ));
    }
    // 步 21: 搜索 mul
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"s02","type":"function","function":{"name":"fs_search","arguments":json!({"query":"def mul"}).to_string()}}]}}]}),
        Some(4500),
    ));
    // 步 22: 更新计划到修复 mod_a
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"p22","type":"function","function":{"name":"task_plan","arguments":json!({
            "steps":[
                {"id":"1","title":"探索工作区","status":"completed"},
                {"id":"2","title":"修复 mod_a","status":"in_progress"},
                {"id":"3","title":"修复 mod_b","status":"pending"},
                {"id":"4","title":"运行测试验证","status":"pending"}
            ]
        }).to_string()}}]}}]}),
        Some(4600),
    ));
    // 步 23: 修复 mod_a
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"e23","type":"function","function":{"name":"fs_edit","arguments":json!({"path":"pkg/mod_a.py","old_text":"    return a - b\n","new_text":"    return a + b\n","summary":"fix add"}).to_string()}}]}}]}),
        Some(4800),
    ));
    // 步 24: 更新计划到修复 mod_b
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"p24","type":"function","function":{"name":"task_plan","arguments":json!({
            "steps":[
                {"id":"1","title":"探索工作区","status":"completed"},
                {"id":"2","title":"修复 mod_a","status":"completed"},
                {"id":"3","title":"修复 mod_b","status":"in_progress"},
                {"id":"4","title":"运行测试验证","status":"pending"}
            ]
        }).to_string()}}]}}]}),
        Some(5000),
    ));
    // 步 25: 修复 mod_b
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"e25","type":"function","function":{"name":"fs_edit","arguments":json!({"path":"pkg/mod_b.py","old_text":"    return a + b\n","new_text":"    return a * b\n","summary":"fix mul"}).to_string()}}]}}]}),
        Some(5200),
    ));
    // 步 26..=27: 回读确认修改
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"r26","type":"function","function":{"name":"fs_read","arguments":json!({"path":"pkg/mod_a.py","start_line":1,"end_line":20}).to_string()}}]}}]}),
        Some(5300),
    ));
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"r27","type":"function","function":{"name":"fs_read","arguments":json!({"path":"pkg/mod_b.py","start_line":1,"end_line":20}).to_string()}}]}}]}),
        Some(5400),
    ));
    // 步 28: 更新计划到验证
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"p28","type":"function","function":{"name":"task_plan","arguments":json!({
            "steps":[
                {"id":"1","title":"探索工作区","status":"completed"},
                {"id":"2","title":"修复 mod_a","status":"completed"},
                {"id":"3","title":"修复 mod_b","status":"completed"},
                {"id":"4","title":"运行测试验证","status":"in_progress"}
            ]
        }).to_string()}}]}}]}),
        Some(5500),
    ));
    // 步 29: 沙箱运行 unittest 验证
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"t29","type":"function","function":{"name":"proc_exec","arguments":json!({"program":python_executable(),"args":["-m","unittest"],"timeout_secs":60}).to_string()}}]}}]}),
        Some(5800),
    ));
    // 步 30: 查看目录确认无残留
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"l30","type":"function","function":{"name":"fs_list","arguments":json!({"path":"pkg","max_depth":2}).to_string()}}]}}]}),
        Some(6000),
    ));
    // 步 31: 全部计划标记 completed
    steps.push((
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"p31","type":"function","function":{"name":"task_plan","arguments":json!({
            "steps":[
                {"id":"1","title":"探索工作区","status":"completed"},
                {"id":"2","title":"修复 mod_a","status":"completed"},
                {"id":"3","title":"修复 mod_b","status":"completed"},
                {"id":"4","title":"运行测试验证","status":"completed"}
            ]
        }).to_string()}}]}}]}),
        Some(6200),
    ));
    // 步 32: 完成总结
    steps.push((
        json!({"choices":[{"delta":{"content":"已完成全部 32 步跨模块修复并验证通过"},"finish_reason":"stop"}]}),
        Some(6300),
    ));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let compaction_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let saw_compacted_context = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let comp_clone = Arc::clone(&compaction_calls);
    let seen_clone = Arc::clone(&saw_compacted_context);

    tokio::spawn(async move {
        let mut step_idx = 0usize;
        while let Ok((mut sock, _)) = listener.accept().await {
            let req_str = read_full_http_request(&mut sock).await;
            let body_part = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
            let is_compaction = !body_part.contains("\"tools\"")
                || body_part.contains("摘要") && !body_part.contains("task_plan");
            if body_part.contains("COMPACTED_MARKER_V1") {
                seen_clone.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let resp = if is_compaction {
                comp_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let json_body = json!({
                    "choices":[{"message":{"role":"assistant","content":"COMPACTED_MARKER_V1: 已完成早期 1..12 extra 模块探索，下一步需修复 pkg/mod_a.py 和 pkg/mod_b.py 并运行 unittest。"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":3200,"completion_tokens":40}
                })
                .to_string();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
                    json_body.len()
                )
            } else {
                let payload = if step_idx < steps.len() {
                    let (mut chunk, usage_in) = steps[step_idx].clone();
                    step_idx += 1;
                    if let Some(in_tok) = usage_in {
                        chunk["usage"] = json!({"prompt_tokens":in_tok,"completion_tokens":24});
                    }
                    chunk
                } else {
                    json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]})
                };
                let sse_body = format!("data: {payload}\n\ndata: [DONE]\n\n");
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
                    sse_body.len()
                )
            };
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    let prov = harnixd::agent::run_headless_agent_task(harnixd::agent::HeadlessAgentRunOptions {
        workspace_root: ws.clone(),
        runtime_dir: rt_dir,
        prompt: "探索工作区、修复 pkg/mod_a.py 与 pkg/mod_b.py 并运行 unittest 验证".into(),
        provider: "custom".into(),
        model: "mock-long-32".into(),
        base_url: Some(format!("http://{addr}")),
        api_key_env: None,
        egress_mode: harnix_agent::DataEgressMode::LocalOnly,
        mode: harnix_agent::ExecutionMode::Execute,
        role: "implementer".into(),
        out_path: None,
        require_verification: false,
        use_saved_credentials: false,
        image_paths: Vec::new(),
        session_id: None,
        output_schema: None,
        max_budget_usd: None,
        max_total_tokens: None,
    })
    .await
    .expect("long session over 30 steps");

    assert_eq!(prov.status, "completed");
    let assistant_steps = prov
        .messages
        .iter()
        .filter(|m| m.role == harnix_agent::provider::ChatRole::Assistant)
        .count();
    assert!(
        assistant_steps >= 32,
        "应至少完成 32 个助手步骤，实际={assistant_steps}"
    );
    assert!(
        compaction_calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "高水位上下文应触发至少 1 次阶段二摘要压缩"
    );
    assert!(
        saw_compacted_context.load(std::sync::atomic::Ordering::SeqCst),
        "压缩后的后续请求应携带压缩摘要标记"
    );
    assert_eq!(prov.verification_status, "verified");
    assert!(prov.modified_files.contains(&"pkg/mod_a.py".to_string()));
    assert!(prov.modified_files.contains(&"pkg/mod_b.py".to_string()));
    assert!(
        fs::read_to_string(ws.join("pkg/mod_a.py"))
            .unwrap()
            .contains("a + b")
    );
    assert!(
        fs::read_to_string(ws.join("pkg/mod_b.py"))
            .unwrap()
            .contains("a * b")
    );
}

#[tokio::test]
async fn steer_and_ask_user_rpc_e2e() {
    let dir = unique_test_dir("steer-ask-e2e");
    let ws = dir.join("ws");
    let rt_dir = dir.join("runtime");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&rt_dir).unwrap();
    let ws_str = ws.display().to_string();

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut ready_tx = Some(ready_tx);
        for idx in 0..2usize {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut data = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&data[..pos]).to_string();
                    let cl = hdr
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if data.len() >= pos + 4 + cl {
                        break;
                    }
                }
            }
            if idx == 0
                && let Some(tx) = ready_tx.take()
            {
                let _ = tx.send(());
            }
            let sse = if idx == 0 {
                let args = serde_json::json!({
                    "question": "使用方案 A 还是 B？",
                    "options": ["A", "B"]
                })
                .to_string();
                let chunk = serde_json::json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "q1",
                                "type": "function",
                                "function": { "name": "ask_user", "arguments": args }
                            }]
                        }
                    }]
                });
                format!(
                    "data: {chunk}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5}}}}\n\ndata: [DONE]\n\n"
                )
            } else {
                "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n".to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    configure_mock(&rt_dir, "custom", &format!("http://{mock_addr}/v1"));
    let (_mux, mut client, end, server) = spawn_test_daemon(&rt_dir).await;
    let mut seq = 1u64;
    async fn call(
        ctrl: &mut MuxStream,
        seq: &mut u64,
        p: control_envelope::Payload,
    ) -> control_envelope::Payload {
        let env = ControlEnvelope {
            id: *seq,
            payload: Some(p),
        };
        *seq += 1;
        write_frame(ctrl, &env, &mut Vec::new()).await.unwrap();
        let resp: ControlEnvelope = read_frame(ctrl, &mut Vec::new()).await.unwrap().unwrap();
        resp.payload.unwrap()
    }

    let control_envelope::Payload::AgentSessionTurnResp(turn) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws_str.clone(),
            prompt: "ask and steer".into(),
            mode: "advisor".into(),
            role: "implementer".into(),
            provider_override: "custom".into(),
            model_override: "mock".into(),
            base_url_override: Default::default(),
            egress_mode_override: "local_only".into(),
            ..Default::default()
        }),
    )
    .await
    else {
        panic!("expected turn resp");
    };
    assert!(turn.ok);
    let _ = ready_rx.await;

    let control_envelope::Payload::AgentSteerResp(steer) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentSteerReq(harnix_protocol::AgentSteerReq {
            workspace_root: ws_str.clone(),
            task_id: turn.task_id.clone(),
            message: "优先保证兼容性".into(),
        }),
    )
    .await
    else {
        panic!("expected steer resp");
    };
    assert!(steer.ok);
    assert_eq!(steer.pending_count, 1);

    let qid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let control_envelope::Payload::AgentStatusResp(st) = call(
                &mut client,
                &mut seq,
                control_envelope::Payload::AgentStatusReq(harnix_protocol::AgentStatusReq {
                    workspace_root: ws_str.clone(),
                }),
            )
            .await
                && let Some(q) = st.pending_questions.first()
            {
                break q.question_id.clone();
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("pending question in status");

    let control_envelope::Payload::AgentQuestionAnswerResp(ans) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentQuestionAnswerReq(
            harnix_protocol::AgentQuestionAnswerReq {
                workspace_root: ws_str.clone(),
                question_id: qid,
                selected_options: vec!["B".into()],
                free_text: "保持接口不变".into(),
                skipped: false,
            },
        ),
    )
    .await
    else {
        panic!("expected answer resp");
    };
    assert!(ans.ok);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let control_envelope::Payload::AgentStatusResp(st) = call(
            &mut client,
            &mut seq,
            control_envelope::Payload::AgentStatusReq(harnix_protocol::AgentStatusReq {
                workspace_root: ws_str.clone(),
            }),
        )
        .await
            && st.active_task_status == "completed"
        {
            assert!(st.pending_questions.is_empty());
            break;
        }
        assert!(Instant::now() < deadline, "task did not complete");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let _ = end.send(());
    let _ = server.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn lsp_rename_and_bg_proc_stop_rpc_e2e() {
    let dir = unique_test_dir("rename-bgproc-e2e");
    let ws = dir.join("ws");
    let rt_dir = dir.join("runtime");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(&rt_dir).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        ws.join("src/helper.rs"),
        "pub fn old_name() -> i32 { 42 }\n",
    )
    .unwrap();
    fs::write(
        ws.join("src/lib.rs"),
        "pub mod helper;\npub fn answer() -> i32 { helper::old_name() }\n",
    )
    .unwrap();

    // 1. 测试通过 AgentStatusReq 列出并由 AgentBgProcStopReq 停止后台进程
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let has_ra = Command::new("rust-analyzer")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());

    tokio::spawn(async move {
        let mut step = 0usize;
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut data = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&data[..pos]).to_string();
                    let cl = hdr
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if data.len() >= pos + 4 + cl {
                        break;
                    }
                }
            }
            step += 1;
            let sse = if step == 1 && has_ra {
                let args = serde_json::json!({
                    "path": "src/helper.rs",
                    "line": 1,
                    "column": 8,
                    "new_name": "new_name"
                })
                .to_string();
                format!(
                    "data: {}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5}}}}\n\ndata: [DONE]\n\n",
                    serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"rn1","type":"function","function":{"name":"lsp_rename","arguments":args}}]}}]})
                )
            } else if (step == 2 && has_ra) || (step == 1 && !has_ra) {
                let args = if cfg!(windows) {
                    serde_json::json!({
                        "program": "powershell.exe",
                        "args": ["-NoProfile", "-NonInteractive", "-Command", "Write-Output 'bg_ready'; Start-Sleep -Seconds 30"],
                        "timeout_secs": 30
                    })
                } else {
                    serde_json::json!({
                        "program": "sh",
                        "args": ["-c", "echo bg_ready; sleep 30"],
                        "timeout_secs": 30
                    })
                }
                .to_string();
                format!(
                    "data: {}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5}}}}\n\ndata: [DONE]\n\n",
                    serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"bg1","type":"function","function":{"name":"proc_start","arguments":args}}]}}]})
                )
            } else {
                "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n".to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    configure_mock(&rt_dir, "custom", &format!("http://{mock_addr}/v1"));
    let (_mux, mut client, end, server) = spawn_test_daemon(&rt_dir).await;
    let ws_str = ws.display().to_string();
    let mut seq = 1u64;
    async fn call(
        ctrl: &mut MuxStream,
        seq: &mut u64,
        p: control_envelope::Payload,
    ) -> control_envelope::Payload {
        let env = ControlEnvelope {
            id: *seq,
            payload: Some(p),
        };
        *seq += 1;
        write_frame(ctrl, &env, &mut Vec::new()).await.unwrap();
        let resp: ControlEnvelope = read_frame(ctrl, &mut Vec::new()).await.unwrap().unwrap();
        resp.payload.unwrap()
    }

    let control_envelope::Payload::AgentSessionTurnResp(turn) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws_str.clone(),
            prompt: "rename and start bg".into(),
            mode: "execute".into(),
            role: "implementer".into(),
            provider_override: "custom".into(),
            model_override: "mock".into(),
            base_url_override: Default::default(),
            egress_mode_override: "local_only".into(),
            ..Default::default()
        }),
    )
    .await
    else {
        panic!("expected turn resp");
    };
    assert!(turn.ok);

    let bg_id = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let control_envelope::Payload::AgentStatusResp(st) = call(
                &mut client,
                &mut seq,
                control_envelope::Payload::AgentStatusReq(harnix_protocol::AgentStatusReq {
                    workspace_root: ws_str.clone(),
                }),
            )
            .await
                && let Some(p) = st.background_procs.iter().find(|p| p.running)
            {
                break p.bg_id.clone();
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    })
    .await
    .expect("running bg proc listed in AgentStatusResp");

    let control_envelope::Payload::AgentBgProcStopResp(stop) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentBgProcStopReq(harnix_protocol::AgentBgProcStopReq {
            workspace_root: ws_str.clone(),
            bg_id: bg_id.clone(),
        }),
    )
    .await
    else {
        panic!("expected bg proc stop resp");
    };
    assert!(stop.ok, "{}", stop.message);

    if has_ra {
        let helper = fs::read_to_string(ws.join("src/helper.rs")).unwrap();
        let lib = fs::read_to_string(ws.join("src/lib.rs")).unwrap();
        assert!(helper.contains("fn new_name"), "helper={helper}");
        assert!(lib.contains("helper::new_name()"), "lib={lib}");
    }

    let _ = end.send(());
    let _ = server.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn inline_image_over_mux_rpc_e2e() {
    let dir = unique_test_dir("inline-img-rpc");
    let ws = dir.join("ws");
    let rt_dir = dir.join("runtime");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&rt_dir).unwrap();
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01";
    let expected_b64 = harnix_agent::encode_base64(png);

    let received = Arc::new(std::sync::Mutex::new(String::new()));
    let rec_srv = Arc::clone(&received);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut data = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = sock.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr = String::from_utf8_lossy(&data[..pos]).to_string();
                let cl = hdr
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if data.len() >= pos + 4 + cl {
                    *rec_srv.lock().unwrap() =
                        String::from_utf8_lossy(&data[pos + 4..pos + 4 + cl]).into_owned();
                    break;
                }
            }
        }
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"image ok\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    });

    configure_mock(&rt_dir, "openai", &format!("http://{mock_addr}/v1"));
    let (_mux, mut client, end, server) = spawn_test_daemon(&rt_dir).await;
    let ws_str = ws.display().to_string();
    let mut seq = 1u64;
    async fn call(
        ctrl: &mut MuxStream,
        seq: &mut u64,
        p: control_envelope::Payload,
    ) -> control_envelope::Payload {
        let env = ControlEnvelope {
            id: *seq,
            payload: Some(p),
        };
        *seq += 1;
        write_frame(ctrl, &env, &mut Vec::new()).await.unwrap();
        let resp: ControlEnvelope = read_frame(ctrl, &mut Vec::new()).await.unwrap().unwrap();
        resp.payload.unwrap()
    }
    let control_envelope::Payload::AgentSessionTurnResp(turn) = call(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws_str.clone(),
            prompt: "inspect pasted screenshot".into(),
            mode: "advisor".into(),
            role: "implementer".into(),
            provider_override: "openai".into(),
            model_override: "gpt-4.1".into(),
            base_url_override: Default::default(),
            egress_mode_override: "local_only".into(),
            inline_images: vec![harnix_protocol::AgentInlineImageProto {
                filename: "clip.png".into(),
                mime: "image/png".into(),
                data: png.to_vec(),
            }],
            reasoning_effort: String::new(),
            ..Default::default()
        }),
    )
    .await
    else {
        panic!("expected turn resp");
    };
    assert!(turn.ok);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let control_envelope::Payload::AgentStatusResp(st) = call(
            &mut client,
            &mut seq,
            control_envelope::Payload::AgentStatusReq(harnix_protocol::AgentStatusReq {
                workspace_root: ws_str.clone(),
            }),
        )
        .await
            && st.active_task_status == "completed"
        {
            break;
        }
        assert!(Instant::now() < deadline, "inline image task timed out");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let body = received.lock().unwrap().clone();
    assert!(
        body.contains(&format!("data:image/png;base64,{expected_b64}")),
        "expected inline base64 PNG in model request"
    );

    let _ = end.send(());
    let _ = server.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn inline_edit_rpc_strips_fences_and_returns_diff() {
    let dir = unique_test_dir("inline-edit");
    let _cleanup = DirCleanup(dir.clone());
    let ws = dir.join("ws");
    let rt_dir = dir.join("rt");
    fs::create_dir_all(&ws).unwrap();
    let file = ws.join("main.rs");
    let orig = "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    fs::write(&file, orig).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = sock.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr = String::from_utf8_lossy(&data[..pos]).to_string();
                let cl = hdr
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if data.len() >= pos + 4 + cl {
                    break;
                }
            }
        }
        let body = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "```rust\n    a.checked_add(b).unwrap()\n```"
                },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 12, "completion_tokens": 7 }
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    });

    configure_mock(&rt_dir, "openai", &format!("http://{mock_addr}/v1"));
    let (_mux, mut client, end, server) = spawn_test_daemon(&rt_dir).await;
    let mut seq = 1u64;
    let payload = rpc(
        &mut client,
        &mut seq,
        control_envelope::Payload::AgentInlineEditReq(harnix_protocol::AgentInlineEditReq {
            workspace_root: ws.display().to_string(),
            file_path: "main.rs".into(),
            selected_text: "    a + b".into(),
            prefix_context: "fn add(a: i32, b: i32) -> i32 {\n".into(),
            suffix_context: "\n}\n".into(),
            instruction: "改为 checked_add 并 unwrap".into(),
            provider_override: "openai".into(),
            model_override: "gpt-4.1".into(),
            base_url_override: Default::default(),
            api_key_override: Default::default(),
            egress_mode_override: "local_only".into(),
        }),
    )
    .await;

    let control_envelope::Payload::AgentInlineEditResp(resp) = payload else {
        panic!("expected AgentInlineEditResp");
    };
    assert!(resp.ok, "unexpected failure: {}", resp.message);
    assert_eq!(resp.replacement, "    a.checked_add(b).unwrap()");
    assert!(resp.unified_diff.contains("-    a + b"));
    assert!(resp.unified_diff.contains("+    a.checked_add(b).unwrap()"));
    assert_eq!(resp.input_tokens, 12);
    assert_eq!(resp.output_tokens, 7);
    // 绝不直接写盘
    assert_eq!(fs::read_to_string(&file).unwrap(), orig);

    let _ = end.send(());
    let _ = server.await;
}
