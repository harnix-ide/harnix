//! M4b-1 日常可用版端到端验收测试：
//! 1. 多轮会话持久化 / 列表 / 读取 / 删除
//! 2. 异步非阻塞控制通道 + 即时取消在途任务
//! 3. Execute 模式 fs_list / fs_edit 自动影子快照与回滚 + 人类执行触发器 / 脏缓冲区强制降级待审
//! 4. 云端模型默认配置 + 0600 凭据存储（响应严禁回传明文 Key）

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[path = "support/mock_llm.rs"]
mod mock_llm;
use mock_llm::{read_full_http_request, spawn_mock_llm_capture};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    AgentCancelReq, AgentEventsSubReq, AgentProviderConfigReq, AgentRollbackReq,
    AgentSessionDeleteReq, AgentSessionGetReq, AgentSessionListReq, AgentSessionTurnReq,
    AgentStatusReq, AgentStreamEvent, ControlEnvelope, EndpointKind, MuxClient, MuxStream, PingReq,
    RuntimeInfo, StreamKind, TOKEN_FILENAME, control_envelope, read_frame, write_frame,
};
use harnixd::{DaemonConfig, run_daemon_until};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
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
    base.join(format!("hx-m4b1-{label}-{}-{nanos}", std::process::id()))
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_test_connections(user_dir: &Path, conns: &[(&str, &str, &str, &str)]) {
    fs::create_dir_all(user_dir).unwrap();
    let mut toml = String::from("[agent]\nprovider_connections = [\n");
    for (id, kind, url, key) in conns {
        let binding = if key.is_empty() {
            String::new()
        } else {
            format!(", credential_base_url = \"{url}\"")
        };
        toml.push_str(&format!(
            "  {{ id = \"{id}\", kind = \"{kind}\", display_name = \"{id}\", base_url = \"{url}\"{binding} }},\n"
        ));
    }
    toml.push_str("]\n");
    fs::write(user_dir.join("config.toml"), toml).unwrap();
    let creds: serde_json::Map<String, Value> = conns
        .iter()
        .filter(|(_, _, _, key)| !key.is_empty())
        .map(|(id, _, _, key)| (id.to_string(), json!(key)))
        .collect();
    if !creds.is_empty() {
        fs::write(
            user_dir.join("credentials.json"),
            Value::Object(creds).to_string(),
        )
        .unwrap();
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
        .open_control_and_hello("m4b1-test-client", "0.1.0", &token)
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

async fn spawn_hanging_llm() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0u8; 16384];
            let _ = sock.read(&mut buf).await;
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
    format!("http://{addr}")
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
    let deadline = Instant::now() + Duration::from_secs(10);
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
async fn m4b1_gate1_multi_turn_session_and_async_cancel() {
    let root = unique_test_dir("session-cancel");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();

    let sse_turn1 = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"第一轮已记录\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
        "data: [DONE]\n\n"
    );
    let sse_turn2 = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"第二轮接着答\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":22,\"completion_tokens\":6}}\n\n",
        "data: [DONE]\n\n"
    );
    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string();
    let (mock_url, captured_reqs, _hits) = spawn_mock_llm_capture(vec![
        (hdr.clone(), sse_turn1.to_string()),
        (hdr, sse_turn2.to_string()),
    ])
    .await;

    let hang_url = spawn_hanging_llm().await;
    write_test_connections(
        &root,
        &[
            ("deepseek", "deepseek", &mock_url, ""),
            ("hang", "deepseek", &hang_url, ""),
        ],
    );
    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let events = subscribe_agent_events(&mux, &ws).await;
    let mut id = 0u64;

    // 1. 第一轮多轮会话（async 立即返回 session_id + task_id）
    let t0 = Instant::now();
    let resp1 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: String::new(),
            prompt: "第一句：记住代号 ALFA-7".to_string(),
            mode: "advisor".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "deepseek".to_string(),
            model_override: "deepseek-chat".to_string(),
            base_url_override: String::new(),
            api_key_override: "sk-turn-key".to_string(),
            egress_mode_override: "cloud_direct".to_string(),
            dirty_files: Vec::new(),
            enable_package_proxy: false,
            proxy_offline_only: true,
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
    assert!(resp1.ok, "{}", resp1.message);
    assert!(!resp1.session_id.is_empty());
    assert!(!resp1.task_id.is_empty());
    assert!(t0.elapsed() < Duration::from_secs(1));

    let done1 = wait_for_task_done(&events, &resp1.task_id).await;
    assert_eq!(done1.kind, "task_completed");

    // 2. 第二轮续接同一 session_id，验证服务端收到的请求包含首轮历史消息
    let resp2 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: resp1.session_id.clone(),
            prompt: "第二句：我刚才的代号是什么？".to_string(),
            mode: "advisor".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "deepseek".to_string(),
            model_override: "deepseek-chat".to_string(),
            base_url_override: String::new(),
            api_key_override: "sk-turn-key".to_string(),
            egress_mode_override: "cloud_direct".to_string(),
            dirty_files: Vec::new(),
            enable_package_proxy: false,
            proxy_offline_only: true,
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
    assert!(resp2.ok);
    assert_eq!(resp2.session_id, resp1.session_id);
    let done2 = wait_for_task_done(&events, &resp2.task_id).await;
    assert_eq!(done2.kind, "task_completed");

    let reqs = captured_reqs.lock().await;
    assert_eq!(reqs.len(), 2);
    assert!(reqs[1].contains("ALFA-7"));
    assert!(reqs[1].contains("第一轮已记录"));
    drop(reqs);

    // 3. 查询会话列表与详情，再删除
    let list_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionListReq(AgentSessionListReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionListResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(list_resp.sessions.len(), 1);
    assert_eq!(list_resp.sessions[0].session_id, resp1.session_id);
    assert!(list_resp.sessions[0].message_count >= 4);

    let get_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionGetReq(AgentSessionGetReq {
            workspace_root: ws.display().to_string(),
            session_id: resp1.session_id.clone(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionGetResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(get_resp.ok);
    let sess_val: Value = serde_json::from_str(&get_resp.session_json).unwrap();
    assert_eq!(sess_val["provider"], "deepseek");

    // 4. 异步非阻塞控制通道 + 即时取消挂起中的 LLM 请求
    let t_submit = Instant::now();
    let hang_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: resp1.session_id.clone(),
            prompt: "长时间等待测试".to_string(),
            mode: "advisor".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "hang".to_string(),
            model_override: "deepseek-chat".to_string(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode_override: "cloud_direct".to_string(),
            dirty_files: Vec::new(),
            enable_package_proxy: false,
            proxy_offline_only: true,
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
    assert!(hang_resp.ok);
    assert!(t_submit.elapsed() < Duration::from_secs(1));

    // 控制流在模型阻塞期间仍能立刻响应 Ping 与 Cancel
    let t_ping = Instant::now();
    match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::Ping(PingReq {
            seq: 888,
            client_time_ms: 0,
        }),
    )
    .await
    {
        control_envelope::Payload::Pong(p) => assert_eq!(p.seq, 888),
        other => panic!("unexpected: {other:?}"),
    }
    assert!(t_ping.elapsed() < Duration::from_secs(1));

    let cancel_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentCancelReq(AgentCancelReq {
            workspace_root: ws.display().to_string(),
            task_id: hang_resp.task_id.clone(),
            pause_after_step: false,
        }),
    )
    .await
    {
        control_envelope::Payload::AgentCancelResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(cancel_resp.ok);

    let done_hang = wait_for_task_done(&events, &hang_resp.task_id).await;
    assert_eq!(done_hang.kind, "task_cancelled");
    assert!(t_submit.elapsed() < Duration::from_secs(4));

    // 删除会话
    let del_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionDeleteReq(AgentSessionDeleteReq {
            workspace_root: ws.display().to_string(),
            session_id: resp1.session_id,
        }),
    )
    .await
    {
        control_envelope::Payload::AgentSessionDeleteResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(del_resp.ok);

    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn m4b1_gate2_execute_mode_and_provider_config_credentials() {
    let root = unique_test_dir("exec-cfg");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(ws.join("src/lib.rs"), "pub fn val() -> i32 { 1 }\n").unwrap();

    // 为 Execute 模式与 config-based key 准备 3 轮 mock：
    // 轮次 1 (step1 fs_list -> step2 fs_edit -> step3 reply)
    // 轮次 2 (dirty_files + .cargo/config.toml 强降级入待审队列)
    let s1 = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c_list\",\"function\":{\"name\":\"fs_list\",\"arguments\":\"{\\\"path\\\":\\\"src\\\",\\\"max_depth\\\":2}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s2 = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c_edit\",\"function\":{\"name\":\"fs_edit\",\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\",\\\"old_text\\\":\\\"1 }\\\",\\\"new_text\\\":\\\"99 }\\\",\\\"summary\\\":\\\"改返回值为 99\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s3 = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"已完成 src/lib.rs 精确修改\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s4_downgrade = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{
                "delta": {
                    "tool_calls": [
                        {
                            "index": 0,
                            "id": "c_dirty",
                            "function": {
                                "name": "fs_edit",
                                "arguments": serde_json::to_string(&json!({
                                    "path": "src/lib.rs",
                                    "old_text": "1 }",
                                    "new_text": "777 }",
                                    "summary": "修改脏文件"
                                })).unwrap()
                            }
                        },
                        {
                            "index": 1,
                            "id": "c_trigger",
                            "function": {
                                "name": "fs_propose_patch",
                                "arguments": serde_json::to_string(&json!({
                                    "path": ".cargo/config.toml",
                                    "new_content": "[net]\noffline = true\n",
                                    "summary": "触发器文件"
                                })).unwrap()
                            }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        })
    );
    let s5_done = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"高风险与脏文件已进入待审队列\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string();
    let (mock_url, captured_reqs, _hits) = spawn_mock_llm_capture(vec![
        (
            "HTTP/1.1 200 OK\r\nContent-Type: application/json".to_string(),
            "{\"data\":[{\"id\":\"deepseek-chat\"}]}".to_string(),
        ),
        (hdr.clone(), s1.to_string()),
        (hdr.clone(), s2.to_string()),
        (hdr.clone(), s3.to_string()),
        (hdr.clone(), s4_downgrade),
        (hdr, s5_done.to_string()),
    ])
    .await;

    write_test_connections(&root, &[]);
    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let events = subscribe_agent_events(&mux, &ws).await;
    let mut id = 0u64;

    // 1. 保存云端默认服务商配置与 0600 密钥，验证响应严禁回传明文 Key
    let save_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: ws.display().to_string(),
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: mock_url,
            egress_mode: "cloud_direct".to_string(),
            api_key: "sk-saved-secret-xyz".to_string(),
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
    assert!(save_resp.ok, "{}", save_resp.message);
    assert_eq!(save_resp.egress_mode, "cloud_direct");
    assert!(!save_resp.presets.is_empty());
    assert_eq!(
        save_resp.connections.len(),
        1,
        "{:?}",
        save_resp.connections
    );
    let saved_conn = &save_resp.connections[0];
    assert_eq!(saved_conn.id, "deepseek-1");
    assert_eq!(saved_conn.kind, "deepseek");
    assert!(saved_conn.has_credential);
    assert_eq!(saved_conn.credential_source, "credentials");
    let raw_debug = format!("{save_resp:?}");
    assert!(!raw_debug.contains("sk-saved-secret-xyz"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let cred_mode = fs::metadata(root.join("credentials.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(cred_mode, 0o600);
    }

    // 2. 不传 provider/api_key 覆盖，直接发 Execute 模式请求，自动读取刚保存的默认配置与密钥
    let exec_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: String::new(),
            prompt: "执行精确修改并校验".to_string(),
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
            proxy_offline_only: true,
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
    assert!(exec_resp.ok);
    let done_exec = wait_for_task_done(&events, &exec_resp.task_id).await;
    assert_eq!(done_exec.kind, "task_completed");

    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn val() -> i32 { 99 }\n"
    );

    // 验证 HTTP 请求带上了 credentials.json 中保存的密钥
    assert!(
        captured_reqs.lock().await[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-saved-secret-xyz")
    );

    // 查看状态快照并回滚，确认恢复原文件内容
    let status1 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentStatusReq(AgentStatusReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentStatusResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(status1.pending_patches.is_empty());
    let snap = status1
        .snapshots
        .iter()
        .find(|s| s.label.contains("auto-exec-"))
        .expect("auto exec snapshot");
    let rb = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentRollbackReq(AgentRollbackReq {
            workspace_root: ws.display().to_string(),
            snapshot_id: snap.id.clone(),
            is_trusted_input: true,
        }),
    )
    .await
    {
        control_envelope::Payload::AgentRollbackResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(rb.ok, "{}", rb.message);
    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn val() -> i32 { 1 }\n"
    );

    // 3. Execute 模式下 dirty_files 与 .cargo/config.toml 触发器强制降级入待审队列
    let dg_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: exec_resp.session_id,
            prompt: "尝试改脏文件与触发器文件".to_string(),
            mode: "execute".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: String::new(),
            model_override: String::new(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode_override: String::new(),
            dirty_files: vec!["src/lib.rs".to_string()],
            enable_package_proxy: false,
            proxy_offline_only: true,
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
    assert!(dg_resp.ok);
    let done_dg = wait_for_task_done(&events, &dg_resp.task_id).await;
    assert_eq!(done_dg.kind, "task_completed");

    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn val() -> i32 { 1 }\n"
    );
    assert!(!ws.join(".cargo/config.toml").exists());

    let status2 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentStatusReq(AgentStatusReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentStatusResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(status2.pending_patches.len(), 2);
    let reqs = captured_reqs.lock().await;
    let last = reqs.last().unwrap();
    assert!(!last.contains("approval_token"), "审批令牌不能发给模型");
    for patch in &status2.pending_patches {
        assert!(!patch.approval_token.is_empty());
        assert!(!last.contains(&patch.approval_token));
        assert!(last.contains(&patch.patch_id));
    }

    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn provider_check_is_isolated_and_does_not_disclose_the_key() {
    use harnix_protocol::{ProviderCheckReq, ProviderCheckResp};
    let root = unique_test_dir("check");
    let _cleanup = DirCleanup(root.clone());
    let (mux, ctrl, stop, server) = spawn_test_daemon(&root.join("rt")).await;
    let (url, captured, hits) = spawn_mock_llm_capture(vec![
        ("HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json".into(),
            r#"{"error":"private-test-key"}"#.into()),
        ("HTTP/1.1 200 OK\r\nContent-Type: application/json".into(),
            r#"{"choices":[{"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}]}"#.into()),
    ]).await;
    let check = |base_url: String| {
        let mux = mux.clone();
        async move {
            let mut stream = mux.open_stream(StreamKind::ProviderCheck, 0).await.unwrap();
            let req = ProviderCheckReq {
                provider: "custom".into(),
                model: "test-model".into(),
                api_key: "private-test-key".into(),
                base_url,
                egress_mode: "local_only".into(),
                saved_connection_id: String::new(),
                provider_kind: "custom".into(),
            };
            write_frame(&mut stream, &req, &mut Vec::new())
                .await
                .unwrap();
            read_frame::<_, ProviderCheckResp>(&mut stream, &mut Vec::new())
                .await
                .unwrap()
                .unwrap()
        }
    };
    let blocked = check("https://example.invalid".into()).await;
    assert!(!blocked.ok && blocked.message.contains("仅本机"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let disconnected = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _ = read_full_http_request(&mut sock).await;
    });
    let lost = check(disconnected).await;
    assert!(!lost.ok && lost.message.contains("连接"), "{lost:?}");
    let denied = check(url.clone()).await;
    assert!(!denied.ok && denied.message.contains("401"));
    assert!(!denied.message.contains("private-test-key"));
    let good = check(url).await;
    assert!(good.ok, "{good:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    for raw in captured.lock().await.iter() {
        let body: Value = serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(body["messages"][0]["content"], "Reply OK");
        assert!(body.get("tools").is_none());
    }
    assert!(!root.join("credentials.json").exists());
    assert!(!root.join("config.toml").exists());
    drop(ctrl);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}
