//! M4b-2c 长对话结构化压缩（FR-F12）、会话检索与四动作回退/分叉端到端验收测试：
//! 1. 多轮 Execute 会话后触发结构化压缩（LLM 摘要模式），磁盘原始 `messages` 完整留存；
//! 2. 会话检索命中压缩前早期关键词并返回 snippet；
//! 3. `fork` 从历史节点派生新分支（token 归零，原会话不变）；
//! 4. `rewind_both` 回退对话、恢复旧文件、清理快照后新建文件、自动拍 `pre-rewind` 保底快照，且审计链验真通过。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    AgentAuditVerifyReq, AgentEventsSubReq, AgentProviderConfigReq, AgentSessionBranchReq,
    AgentSessionCompactReq, AgentSessionGetReq, AgentSessionSearchReq, AgentSessionTurnReq,
    AgentStreamEvent, ControlEnvelope, EndpointKind, MuxClient, MuxStream, RuntimeInfo, StreamKind,
    TOKEN_FILENAME, control_envelope, read_frame, write_frame,
};
use harnixd::{DaemonConfig, run_daemon_until};
use serde_json::{Value, json};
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
    base.join(format!("hx-m4b2c-{label}-{}-{nanos}", std::process::id()))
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
        .open_control_and_hello("m4b2c-test-client", "0.1.0", &token)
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

#[tokio::test]
async fn m4b2c_compaction_search_fork_and_rewind_e2e() {
    let root = unique_test_dir("ops");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("user").join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(ws.join("src/a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();

    // 轮次 1 (reply) -> 轮次 2 (fs_edit + reply) -> 轮次 3 (fs_propose_patch + reply) -> 手动 /compact 非流式 JSON 摘要
    let t1 = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"已牢记 COMPACT_SEED_42\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
        "data: [DONE]\n\n"
    );
    let t2_call = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c_edit\",\"function\":{\"name\":\"fs_edit\",\"arguments\":\"{\\\"path\\\":\\\"src/a.rs\\\",\\\"old_text\\\":\\\"{ 1 }\\\",\\\"new_text\\\":\\\"{ 2 }\\\",\\\"summary\\\":\\\"改 a 为 2\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let t2_done = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"已把 src/a.rs 改为 2\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":6}}\n\n",
        "data: [DONE]\n\n"
    );
    let t3_call = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c_new\",\"function\":{\"name\":\"fs_propose_patch\",\"arguments\":\"{\\\"path\\\":\\\"src/b.rs\\\",\\\"new_content\\\":\\\"pub fn b() -> i32 { 9 }\\\\n\\\",\\\"summary\\\":\\\"新增 b.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let t3_done = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"已新增 src/b.rs\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":6}}\n\n",
        "data: [DONE]\n\n"
    );
    let compact_json = serde_json::json!({
        "choices": [{
            "message": {
                "content": "1. 当前目标：保留 COMPACT_SEED_42 并更新代码\n2. 已改文件与结论：src/a.rs 改为 2\n3. 已定约束与决策：遵守安全策略\n4. 未解决报错与线索：无\n5. 下一步待办：验证结果"
            }
        }],
        "usage": { "prompt_tokens": 15, "completion_tokens": 20 }
    })
    .to_string();

    let sse_hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string();
    let json_hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json".to_string();
    let (mock_url, captured_reqs) = spawn_mock_llm_capture(vec![
        (
            json_hdr.clone(),
            "{\"data\":[{\"id\":\"deepseek-chat\"}]}".to_string(),
        ),
        (sse_hdr.clone(), t1.to_string()),
        (sse_hdr.clone(), t2_call.to_string()),
        (sse_hdr.clone(), t2_done.to_string()),
        (sse_hdr.clone(), t3_call.to_string()),
        (sse_hdr, t3_done.to_string()),
        (json_hdr, compact_json),
    ])
    .await;

    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let events = subscribe_agent_events(&mux, &ws).await;
    let mut id = 0u64;

    // 预先保存全局默认端点与凭据，供 compact_session 直接调用 mock LLM
    let cfg_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: ws.display().to_string(),
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: mock_url.clone(),
            egress_mode: "cloud_direct".to_string(),
            api_key: "sk-m4b2c-key".to_string(),
            save_roles: false,
            role_updates: Vec::new(),
            ignore_same_model_review_warning: false,
            require_verification_before_finish: false,
            enable_project_hooks: false,
            reasoning_effort: String::new(),
            save_provider_only: false,
            clear_api_key: false,
            refresh_models: false,
            connection_save: true,
            connection_delete: false,
            connection_id: String::new(),
            connection_kind: "deepseek".to_string(),
            connection_display_name: "DeepSeek".to_string(),
            ..Default::default()
        }),
    )
    .await
    {
        control_envelope::Payload::AgentProviderConfigResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(cfg_resp.ok);

    // 1. 连续跑 3 轮 Execute 会话
    let mut session_id = String::new();
    for prompt in [
        "第一轮：请牢记关键代号 COMPACT_SEED_42",
        "第二轮：将 src/a.rs 改为 2",
        "第三轮：新增 src/b.rs",
    ] {
        let resp = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
                workspace_root: ws.display().to_string(),
                session_id: session_id.clone(),
                prompt: prompt.to_string(),
                mode: "execute".to_string(),
                role: "implementer".to_string(),
                active_file: String::new(),
                provider_override: String::new(),
                model_override: String::new(),
                base_url_override: String::new(),
                api_key_override: String::new(),
                egress_mode_override: String::new(),
                dirty_files: Vec::new(),
                enable_package_proxy: false,
                proxy_offline_only: false,
                image_paths: Vec::new(),
                inline_images: Vec::new(),
                reasoning_effort: String::new(),
                ide_context: "PRIVATE_TERMINAL_LINE".into(),
            }),
        )
        .await
        {
            control_envelope::Payload::AgentSessionTurnResp(r) => r,
            other => panic!("unexpected: {other:?}"),
        };
        assert!(resp.ok, "turn failed: {}", resp.message);
        session_id = resp.session_id;
        let done = wait_for_task_done(&events, &resp.task_id).await;
        assert_eq!(done.kind, "task_completed");
    }
    assert_eq!(
        fs::read_to_string(ws.join("src/a.rs")).unwrap(),
        "pub fn a() -> i32 { 2 }\n"
    );
    assert!(ws.join("src/b.rs").is_file());

    // 2. 手动结构化压缩（LLM 摘要）
    let compact_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionCompactReq(AgentSessionCompactReq {
            workspace_root: ws.display().to_string(),
            session_id: session_id.clone(),
            focus_hint: "保留 COMPACT_SEED_42".to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionCompactResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(compact_resp.ok, "compact failed: {}", compact_resp.message);
    assert_eq!(compact_resp.mode, "llm");
    assert!(compact_resp.summary.contains("COMPACT_SEED_42"));
    let reqs = captured_reqs.lock().await;
    assert_eq!(reqs.len(), 7);
    assert!(
        reqs[6]
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-m4b2c-key"),
        "compaction HTTP request must include resolved API key Bearer header, got:\n{}",
        reqs[5]
    );
    drop(reqs);

    // 验证磁盘仍保留完整未压缩消息
    let get_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionGetReq(AgentSessionGetReq {
            workspace_root: ws.display().to_string(),
            session_id: session_id.clone(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionGetResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(get_resp.ok);
    assert!(!get_resp.session_json.contains("PRIVATE_TERMINAL_LINE"));
    let sess_val: Value = serde_json::from_str(&get_resp.session_json).unwrap();
    let checkpoints = sess_val["turn_checkpoints"].as_array().unwrap();
    assert_eq!(checkpoints.len(), 3);
    let turn1_msg_idx = checkpoints[0]["message_index"].as_u64().unwrap() as u32;
    let turn3_msg_idx = checkpoints[2]["message_index"].as_u64().unwrap() as u32;

    // 3. 检索压缩前的早期原文关键字
    let search_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionSearchReq(AgentSessionSearchReq {
            workspace_root: ws.display().to_string(),
            query: "COMPACT_SEED_42".to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionSearchResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(search_resp.ok);
    assert_eq!(search_resp.hits.len(), 1);
    assert_eq!(search_resp.hits[0].session_id, session_id);
    assert!(
        search_resp.hits[0]
            .matched_snippet
            .contains("COMPACT_SEED_42")
    );

    // 4. 从第 1 轮节点 Fork 出新会话，验证 token 归零且原会话不变
    let fork_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionBranchReq(AgentSessionBranchReq {
            workspace_root: ws.display().to_string(),
            session_id: session_id.clone(),
            target_message_index: turn1_msg_idx,
            action: "fork".to_string(),
            is_trusted_input: true,
            dirty_files: Vec::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionBranchResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(fork_resp.ok, "fork failed: {}", fork_resp.message);
    assert_ne!(fork_resp.session_id, session_id);
    let fork_val: Value = serde_json::from_str(&fork_resp.session_json).unwrap();
    assert_eq!(fork_val["total_input_tokens"].as_u64().unwrap(), 0);
    assert_eq!(fork_val["estimated_cost_usd"], 0.0);
    assert_eq!(fork_val["snapshot_ids"], json!([]));
    assert_eq!(fork_val["touched_files"], json!([]));
    assert_eq!(fork_val["tool_records"], json!([]));
    assert_eq!(fork_val["forked_from"].as_str(), Some(session_id.as_str()));

    // 5a. 存在未保存脏缓冲时拒绝 rewind_both
    let dirty_rewind = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionBranchReq(AgentSessionBranchReq {
            workspace_root: ws.display().to_string(),
            session_id: session_id.clone(),
            target_message_index: turn3_msg_idx,
            action: "rewind_both".to_string(),
            is_trusted_input: true,
            dirty_files: vec!["src/a.rs".to_string()],
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionBranchResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(!dirty_rewind.ok);
    assert!(dirty_rewind.message.contains("未保存"));

    // 5b. 在第 3 轮节点执行 rewind_both：回退对话、恢复 src/a.rs=2、清理第 3 轮新建的 src/b.rs
    fs::write(ws.join("separate.txt"), "saved later").unwrap();
    let rewind_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionBranchReq(AgentSessionBranchReq {
            workspace_root: ws.display().to_string(),
            session_id: session_id.clone(),
            target_message_index: turn3_msg_idx,
            action: "rewind_both".to_string(),
            is_trusted_input: true,
            dirty_files: Vec::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionBranchResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(rewind_resp.ok, "rewind failed: {}", rewind_resp.message);
    assert!(!rewind_resp.restored_snapshot_id.is_empty());
    assert_eq!(
        fs::read_to_string(ws.join("separate.txt")).unwrap(),
        "saved later"
    );
    let restored: Value = serde_json::from_str(&rewind_resp.session_json).unwrap();
    assert_eq!(restored["touched_files"], json!(["src/a.rs"]));
    assert!(!ws.join("src/b.rs").exists());
    assert_eq!(
        fs::read_to_string(ws.join("src/a.rs")).unwrap(),
        "pub fn a() -> i32 { 2 }\n"
    );

    // 验证加密审计链完整通过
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
