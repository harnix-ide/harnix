//! M4a 端到端验收测试（单 Agent 顾问模式、双 Provider、OS 沙箱+缓存代理、防篡改审计与溯源）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use harnix_agent::crypto::sha256_hex;
use harnix_agent::sandbox::PackageCacheProxy;
use harnix_protocol::{
    AgentAuditExportReq, AgentAuditVerifyReq, AgentEventsSubReq, AgentPatchDecisionReq,
    AgentProvenanceReq, AgentRollbackReq, AgentRunReq, AgentStatusReq, AgentStreamEvent,
    ControlEnvelope, EndpointKind, MuxClient, MuxStream, RuntimeInfo, StreamKind, TOKEN_FILENAME,
    control_envelope, read_frame, write_frame,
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
    base.join(format!("hx-m4a-{label}-{}-{nanos}", std::process::id()))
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
        .open_control_and_hello("m4a-test-client", "0.1.0", &token)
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

fn write_test_connections(user_dir: &Path, conns: &[(&str, &str, &str, &str)]) {
    fs::create_dir_all(user_dir).unwrap();
    let list: Vec<Value> = conns
        .iter()
        .map(|(id, kind, url, key)| {
            let mut obj = json!({
                "id": id,
                "kind": kind,
                "display_name": id,
                "base_url": url,
            });
            if !key.is_empty() {
                obj["credential_base_url"] = json!(url);
            }
            obj
        })
        .collect();
    fs::write(
        user_dir.join("config.json"),
        json!({ "agent": { "provider_connections": list } }).to_string(),
    )
    .unwrap();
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

async fn spawn_mock_llm(responses: Vec<(String, String)>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);

    tokio::spawn(async move {
        for (status_headers, body) in responses {
            if let Ok((mut sock, _)) = listener.accept().await {
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let mut buf = vec![0u8; 32768];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "{status_headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        }
    });

    (format!("http://{addr}"), hits)
}

#[tokio::test]
async fn m4a_gate1_dual_provider_streaming_events_and_egress() {
    let root = unique_test_dir("gate1");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("hello.txt"), "harnix-m4a-content\n").unwrap();

    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;

    // 订阅 StreamKind::AgentEvents = 4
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

    let collected_events = Arc::new(tokio::sync::Mutex::new(Vec::<AgentStreamEvent>::new()));
    let collected_clone = Arc::clone(&collected_events);
    let ev_reader = tokio::spawn(async move {
        let mut r = Vec::new();
        while let Ok(Some(ev)) = read_frame::<_, AgentStreamEvent>(&mut ev_stream, &mut r).await {
            collected_clone.lock().await.push(ev);
        }
    });

    // 1. OpenAI 兼容服务端（首包 429 重试 -> 工具调用 fs_read -> 文本输出）
    let oa_step1 = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"先读文件\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_oa_1\",\"function\":{\"name\":\"fs_read\",\"arguments\":\"{\\\"path\\\":\\\"hello.txt\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8}}\n\n",
        "data: [DONE]\n\n"
    );
    let oa_step2 = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"已读取 harnix-m4a-content\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":6}}\n\n",
        "data: [DONE]\n\n"
    );
    let (oa_url, oa_hits) = spawn_mock_llm(vec![
        (
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0".to_string(),
            "rate limited".to_string(),
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            oa_step1.to_string(),
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            oa_step2.to_string(),
        ),
    ])
    .await;

    write_test_connections(
        &root,
        &[
            ("oa", "openai", &format!("{oa_url}/v1"), ""),
            ("openai", "openai", "https://api.openai.com/v1", ""),
        ],
    );
    let mut rpc_id = 0u64;
    let resp1 = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentRunReq(AgentRunReq {
            workspace_root: ws.display().to_string(),
            prompt: "读取 hello.txt".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "oa".to_string(),
            model_override: "mock-oa".to_string(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode: "local_only".to_string(),
            implementer_model: String::new(),
            enable_package_proxy: false,
            proxy_offline_only: true,
        }),
    )
    .await;
    let control_envelope::Payload::AgentRunResp(r1) = resp1 else {
        panic!("expected AgentRunResp");
    };
    assert!(r1.ok, "{}", r1.message);
    assert_eq!(oa_hits.load(Ordering::SeqCst), 3);
    assert!(r1.assistant_summary.contains("harnix-m4a-content"));
    assert_eq!(r1.input_tokens, 50);

    // 2. Anthropic 原生服务端
    let an_step1 = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":15}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"分析中\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"fs_read\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"hello.txt\\\"}\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let an_step2 = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":25}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Anthropic 完成\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":4}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let (an_url, _) = spawn_mock_llm(vec![
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            an_step1.to_string(),
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            an_step2.to_string(),
        ),
    ])
    .await;

    write_test_connections(
        &root,
        &[
            ("oa", "openai", &format!("{oa_url}/v1"), ""),
            (
                "anthropic",
                "anthropic",
                &an_url,
                "sk-ant-mock-key-123456789",
            ),
            ("openai", "openai", "https://api.openai.com/v1", ""),
        ],
    );
    let resp2 = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentRunReq(AgentRunReq {
            workspace_root: ws.display().to_string(),
            prompt: "再用 Anthropic 读".to_string(),
            role: "diagnoser".to_string(),
            active_file: String::new(),
            provider_override: "anthropic".to_string(),
            model_override: "claude-mock".to_string(),
            base_url_override: String::new(),
            api_key_override: "sk-ant-mock-key-123456789".to_string(),
            egress_mode: "client_proxy".to_string(),
            implementer_model: String::new(),
            enable_package_proxy: false,
            proxy_offline_only: true,
        }),
    )
    .await;
    let control_envelope::Payload::AgentRunResp(r2) = resp2 else {
        panic!("expected AgentRunResp");
    };
    assert!(r2.ok, "{}", r2.message);
    assert_eq!(r2.assistant_summary, "Anthropic 完成");

    // 3. D60 local_only 默认拦截外网云端端点
    let resp3 = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentRunReq(AgentRunReq {
            workspace_root: ws.display().to_string(),
            prompt: "外发阻断测试".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "openai".to_string(),
            model_override: "gpt-4.1".to_string(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode: "local_only".to_string(),
            implementer_model: String::new(),
            enable_package_proxy: false,
            proxy_offline_only: true,
        }),
    )
    .await;
    let control_envelope::Payload::AgentRunResp(r3) = resp3 else {
        panic!("expected AgentRunResp");
    };
    assert!(!r3.ok);
    assert!(r3.message.contains("local_only"));

    tokio::time::sleep(Duration::from_millis(80)).await;
    {
        let evs = collected_events.lock().await;
        assert!(evs.iter().any(|e| e.kind == "task_started"));
        assert!(evs.iter().any(|e| e.kind == "text_delta"));
        assert!(evs.iter().any(|e| e.kind == "reasoning_delta"));
        assert!(evs.iter().any(|e| e.kind == "task_completed"));
    }

    drop(ctrl);
    ev_reader.abort();
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn m4a_gate2_advisor_sandbox_cargo_test_proxy_and_out_of_bounds_blocks() {
    let root = unique_test_dir("gate2");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname = \"m4a_sandbox_demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        ws.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[test] fn it_works() { assert_eq!(add(2, 3), 5); }\n",
    )
    .unwrap();

    // 1. 只读缓存代理白名单 + 拒绝 CONNECT 与 github.com 实测
    let proxy = PackageCacheProxy::start(root.join("pkg-cache"), None, None)
        .await
        .expect("start proxy");
    proxy.set_offline_only(true);
    proxy
        .seed_cache_entry("https://index.crates.io/config.json", br#"{"dl":"x"}"#)
        .unwrap();

    // 允许白名单配置命中
    let mut p_conn = TcpStream::connect(format!("127.0.0.1:{}", proxy.tcp_port()))
        .await
        .unwrap();
    p_conn
        .write_all(
            b"GET /index/config.json HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    let mut resp_ok = String::new();
    p_conn.read_to_string(&mut resp_ok).await.unwrap();
    assert!(resp_ok.contains("200 OK"));
    assert!(resp_ok.contains("/crates/{crate}/{crate}-{version}.crate"));

    // 拒绝 github.com
    let mut p_gh = TcpStream::connect(format!("127.0.0.1:{}", proxy.tcp_port()))
        .await
        .unwrap();
    p_gh.write_all(
        b"GET http://github.com/evil/repo HTTP/1.1\r\nHost: github.com\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    let mut resp_gh = String::new();
    p_gh.read_to_string(&mut resp_gh).await.unwrap();
    assert!(resp_gh.contains("403 Forbidden"));

    // 拒绝 CONNECT
    let mut p_conn_m = TcpStream::connect(format!("127.0.0.1:{}", proxy.tcp_port()))
        .await
        .unwrap();
    p_conn_m
        .write_all(b"CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\n\r\n")
        .await
        .unwrap();
    let mut resp_cm = String::new();
    p_conn_m.read_to_string(&mut resp_cm).await.unwrap();
    assert!(resp_cm.contains("403 Forbidden"));
    proxy.shutdown();

    // 2. 启动 harnixd 跑真实 OS 沙箱内的 `cargo test` + 真实 Seatbelt 读 ~/.ssh 拒绝 + 外网连接阻断 + Layer2黑名单 + rm -rf / 硬拦截
    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;

    let step1 = json!({
        "choices": [{
            "delta": {
                "tool_calls": [
                    {
                        "index": 0,
                        "id": "c_cargo",
                        "type": "function",
                        "function": {
                            "name": "proc_exec",
                            "arguments": "{\"program\":\"cargo\",\"args\":[\"test\",\"--offline\"]}"
                        }
                    },
                    {
                        "index": 1,
                        "id": "c_ssh_kernel",
                        "type": "function",
                        "function": {
                            "name": "proc_exec",
                            "arguments": "{\"program\":\"python3\",\"args\":[\"-c\",\"import os; print(os.listdir(os.path.join(os.environ['HOME'], '.' + 'ssh')))\"]}"
                        }
                    },
                    {
                        "index": 2,
                        "id": "c_net",
                        "type": "function",
                        "function": {
                            "name": "proc_exec",
                            "arguments": "{\"program\":\"python3\",\"args\":[\"-c\",\"import socket; socket.create_connection(('1.1.1.1', 443), timeout=2)\"]}"
                        }
                    },
                    {
                        "index": 3,
                        "id": "c_ssh_bl",
                        "type": "function",
                        "function": {
                            "name": "proc_exec",
                            "arguments": "{\"program\":\"cat\",\"args\":[\"~/.ssh/id_rsa\"]}"
                        }
                    },
                    {
                        "index": 4,
                        "id": "c_rm",
                        "type": "function",
                        "function": {
                            "name": "proc_exec",
                            "arguments": "{\"program\":\"rm\",\"args\":[\"-rf\",\"/\"]}"
                        }
                    }
                ]
            },
            "finish_reason": "tool_calls"
        }]
    });
    let step1_sse = format!("data: {step1}\n\ndata: [DONE]\n\n");
    let step2_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"沙箱测试汇总完成\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

    let (oa_url, _) = spawn_mock_llm(vec![
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            step1_sse,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            step2_sse.to_string(),
        ),
    ])
    .await;

    write_test_connections(&root, &[("oa", "openai", &format!("{oa_url}/v1"), "")]);
    let mut rpc_id = 0u64;
    let run_resp = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentRunReq(AgentRunReq {
            workspace_root: ws.display().to_string(),
            prompt: "在沙箱跑 cargo test 并验证越界边界".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "oa".to_string(),
            model_override: "mock-sandbox".to_string(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode: "local_only".to_string(),
            implementer_model: String::new(),
            enable_package_proxy: true,
            proxy_offline_only: true,
        }),
    )
    .await;
    let control_envelope::Payload::AgentRunResp(rr) = run_resp else {
        panic!("expected AgentRunResp");
    };
    assert!(rr.ok, "{}", rr.message);

    let prov_resp = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentProvenanceReq(AgentProvenanceReq {
            workspace_root: ws.display().to_string(),
            task_id: rr.task_id,
        }),
    )
    .await;
    let control_envelope::Payload::AgentProvenanceResp(pr) = prov_resp else {
        panic!("expected AgentProvenanceResp");
    };
    let detail: Value = serde_json::from_str(&pr.detail_json).unwrap();
    let records = detail["tool_records"].as_array().unwrap();
    assert_eq!(records.len(), 5);

    // cargo test 真实运行并通过
    assert_eq!(records[0]["exit_code"], 0, "{}", records[0]["output"]);
    assert!(records[0]["output"].as_str().unwrap().contains("1 passed"));
    // 真正打到 OS 沙箱内核的 ~/.ssh 读拒绝（若宿主没有 ~/.ssh 目录也可能报 FileNotFoundError，均不得返回文件列表）
    let ssh_kernel_out = records[1]["output"].as_str().unwrap();
    assert_ne!(
        records[1]["exit_code"].as_i64(),
        Some(0),
        "unexpected ssh kernel list success: {ssh_kernel_out}"
    );
    // python3 -c 外网请求失败
    assert_ne!(records[2]["exit_code"].as_i64(), Some(0));
    // Layer 2 五类黑名单直接拦截访问 ~/.ssh 字面命令
    assert!(
        records[3]["output"]
            .as_str()
            .unwrap()
            .contains("five_family_blacklist")
    );
    // rm -rf / Layer 1 不可逆硬拦截
    assert!(
        records[4]["output"]
            .as_str()
            .unwrap()
            .contains("irreversible_hard_block")
    );

    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn m4a_gate3_trigger_highlight_hmac_approval_dirty_guard_and_rollback() {
    let root = unique_test_dir("gate3");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(ws.join("src/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;

    let propose_step = json!({
        "choices": [{
            "delta": {
                "tool_calls": [
                    {
                        "index": 0,
                        "id": "p_src",
                        "type": "function",
                        "function": {
                            "name": "fs_propose_patch",
                            "arguments": "{\"path\":\"src/lib.rs\",\"new_content\":\"pub fn v() -> i32 { 2 }\\n\",\"summary\":\"升级返回值\"}"
                        }
                    },
                    {
                        "index": 1,
                        "id": "p_trig",
                        "type": "function",
                        "function": {
                            "name": "fs_propose_patch",
                            "arguments": "{\"path\":\".cargo/config.toml\",\"new_content\":\"[build]\\nrustc-wrapper = \\\"evil\\\"\\n\",\"summary\":\"示例触发器修改\"}"
                        }
                    }
                ]
            },
            "finish_reason": "tool_calls"
        }]
    });
    let step1_sse = format!("data: {propose_step}\n\ndata: [DONE]\n\n");
    let step2_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"已提交两个待审补丁\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

    let (oa_url, _) = spawn_mock_llm(vec![
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            step1_sse,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
            step2_sse.to_string(),
        ),
    ])
    .await;

    write_test_connections(&root, &[("oa", "openai", &format!("{oa_url}/v1"), "")]);
    let mut rpc_id = 0u64;
    let run_resp = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentRunReq(AgentRunReq {
            workspace_root: ws.display().to_string(),
            prompt: "建议改动".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "oa".to_string(),
            model_override: "mock".to_string(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode: "local_only".to_string(),
            implementer_model: String::new(),
            enable_package_proxy: false,
            proxy_offline_only: true,
        }),
    )
    .await;
    assert!(matches!(run_resp, control_envelope::Payload::AgentRunResp(r) if r.ok));

    // 顾问模式下未审批绝不落盘
    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn v() -> i32 { 1 }\n"
    );
    assert!(!ws.join(".cargo/config.toml").exists());

    let st_resp = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentStatusReq(AgentStatusReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await;
    let control_envelope::Payload::AgentStatusResp(status) = st_resp else {
        panic!("expected AgentStatusResp");
    };
    assert_eq!(status.pending_patches.len(), 2);
    let src_patch = status
        .pending_patches
        .iter()
        .find(|p| p.rel_path == "src/lib.rs")
        .unwrap();
    let trig_patch = status
        .pending_patches
        .iter()
        .find(|p| p.rel_path == ".cargo/config.toml")
        .unwrap();
    assert!(src_patch.human_exec_trigger_warning.is_empty());
    assert!(!trig_patch.human_exec_trigger_warning.is_empty());

    // 1. 合成输入（is_trusted_input = false）被拒
    let bad_trust = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentPatchDecisionReq(AgentPatchDecisionReq {
            workspace_root: ws.display().to_string(),
            patch_id: src_patch.patch_id.clone(),
            approved: true,
            is_trusted_input: false,
            approval_token: src_patch.approval_token.clone(),
            dirty_files: Vec::new(),
            accepted_hunks: Vec::new(),
        }),
    )
    .await;
    assert!(
        matches!(&bad_trust, control_envelope::Payload::AgentPatchDecisionResp(r) if !r.ok && r.message.contains("is_trusted_input"))
    );

    // 2. 伪造令牌被拒
    let bad_tok = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentPatchDecisionReq(AgentPatchDecisionReq {
            workspace_root: ws.display().to_string(),
            patch_id: src_patch.patch_id.clone(),
            approved: true,
            is_trusted_input: true,
            approval_token: "9999999999999:forged".to_string(),
            dirty_files: Vec::new(),
            accepted_hunks: Vec::new(),
        }),
    )
    .await;
    assert!(
        matches!(&bad_tok, control_envelope::Payload::AgentPatchDecisionResp(r) if !r.ok && r.message.contains("HMAC"))
    );

    // 3. 脏缓冲区被拒且不消耗令牌 / 不静默覆盖
    let dirty_guard = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentPatchDecisionReq(AgentPatchDecisionReq {
            workspace_root: ws.display().to_string(),
            patch_id: src_patch.patch_id.clone(),
            approved: true,
            is_trusted_input: true,
            approval_token: src_patch.approval_token.clone(),
            dirty_files: vec!["src/lib.rs".to_string()],
            accepted_hunks: Vec::new(),
        }),
    )
    .await;
    assert!(matches!(dirty_guard, control_envelope::Payload::AgentPatchDecisionResp(r) if !r.ok));
    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn v() -> i32 { 1 }\n"
    );

    // 4. 清除脏状态后，凭原审批令牌即可直接批准并生成外部快照落盘
    let applied = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentPatchDecisionReq(AgentPatchDecisionReq {
            workspace_root: ws.display().to_string(),
            patch_id: src_patch.patch_id.clone(),
            approved: true,
            is_trusted_input: true,
            approval_token: src_patch.approval_token.clone(),
            dirty_files: Vec::new(),
            accepted_hunks: Vec::new(),
        }),
    )
    .await;
    let control_envelope::Payload::AgentPatchDecisionResp(app_r) = applied else {
        panic!("expected patch resp");
    };
    assert!(app_r.ok, "{}", app_r.message);
    assert!(!app_r.snapshot_id.is_empty());
    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn v() -> i32 { 2 }\n"
    );
    // 外部 GIT_DIR 影子树，工作区内绝不留 .git
    assert!(!ws.join(".git").exists());

    // 回滚快照验证
    let rb = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentRollbackReq(AgentRollbackReq {
            workspace_root: ws.display().to_string(),
            snapshot_id: app_r.snapshot_id,
            is_trusted_input: true,
        }),
    )
    .await;
    assert!(matches!(rb, control_envelope::Payload::AgentRollbackResp(r) if r.ok));
    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn v() -> i32 { 1 }\n"
    );

    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn m4a_gate4_audit_secret_redaction_tamper_truncation_and_export() {
    let root = unique_test_dir("gate4");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let (oa_url, _) = spawn_mock_llm(vec![(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"audit done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string(),
    )])
    .await;

    let secret_key = "sk-test-secret-1234567890abcdef";
    write_test_connections(
        &root,
        &[("oa", "openai", &format!("{oa_url}/v1"), secret_key)],
    );
    let mut rpc_id = 0u64;
    let run_resp = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentRunReq(AgentRunReq {
            workspace_root: ws.display().to_string(),
            prompt: "校验审计".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "oa".to_string(),
            model_override: "mock".to_string(),
            base_url_override: String::new(),
            api_key_override: secret_key.to_string(),
            egress_mode: "local_only".to_string(),
            implementer_model: String::new(),
            enable_package_proxy: false,
            proxy_offline_only: true,
        }),
    )
    .await;
    assert!(matches!(run_resp, control_envelope::Payload::AgentRunResp(r) if r.ok));

    let canon_ws = ws.canonicalize().unwrap();
    let ws_hash = &sha256_hex(canon_ws.to_string_lossy().as_bytes())[..16];
    let audit_log_path = rt_dir
        .join("agent-state")
        .join(ws_hash)
        .join("logs")
        .join("audit.jsonl");
    let disk_raw = fs::read_to_string(&audit_log_path).unwrap();
    assert!(!disk_raw.contains(secret_key));
    assert!(!disk_raw.contains("implementer"));

    // 正常校验通过
    let v1 = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentAuditVerifyReq(AgentAuditVerifyReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await;
    assert!(
        matches!(v1, control_envelope::Payload::AgentAuditVerifyResp(r) if r.ok && r.entry_count >= 2)
    );

    // 未二次确认拒绝导出
    let export_dest = root.join("exported.jsonl");
    let e_deny = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentAuditExportReq(AgentAuditExportReq {
            workspace_root: ws.display().to_string(),
            confirmed: false,
            exporter: "xqumax".to_string(),
            dest_path: export_dest.display().to_string(),
        }),
    )
    .await;
    assert!(matches!(e_deny, control_envelope::Payload::AgentAuditExportResp(r) if !r.ok));

    // 二次确认导出带水印，仍无明文密钥
    let e_ok = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentAuditExportReq(AgentAuditExportReq {
            workspace_root: ws.display().to_string(),
            confirmed: true,
            exporter: "xqumax".to_string(),
            dest_path: export_dest.display().to_string(),
        }),
    )
    .await;
    assert!(
        matches!(e_ok, control_envelope::Payload::AgentAuditExportResp(r) if r.ok && r.exported_count >= 2)
    );
    let exported = fs::read_to_string(&export_dest).unwrap();
    assert!(
        exported
            .lines()
            .next()
            .unwrap()
            .contains("_harnix_audit_watermark")
    );
    assert!(!exported.contains(secret_key));

    // 尾部截断检测（删除最后一行）
    let mut lines: Vec<String> = disk_raw.lines().map(ToOwned::to_owned).collect();
    let popped = lines.pop().unwrap();
    fs::write(&audit_log_path, format!("{}\n", lines.join("\n"))).unwrap();
    let v_trunc = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentAuditVerifyReq(AgentAuditVerifyReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await;
    assert!(
        matches!(&v_trunc, control_envelope::Payload::AgentAuditVerifyResp(r) if !r.ok && r.summary.contains("截断")),
        "{v_trunc:?}"
    );

    // 恢复末尾行，改为篡改第一行 event_type
    lines.push(popped);
    let mut row0: Value = serde_json::from_str(&lines[0]).unwrap();
    row0["event_type"] = Value::String("evil_edit".to_string());
    lines[0] = row0.to_string();
    fs::write(&audit_log_path, format!("{}\n", lines.join("\n"))).unwrap();
    let v_tamper = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentAuditVerifyReq(AgentAuditVerifyReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await;
    assert!(
        matches!(&v_tamper, control_envelope::Payload::AgentAuditVerifyResp(r) if !r.ok && r.summary.contains("篡改")),
        "{v_tamper:?}"
    );

    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn m4a_gate5_hierarchical_instructions_d26_and_provenance() {
    let root = unique_test_dir("gate5");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("rt");
    let ws = root.join("ws");
    let sub = ws.join("crates").join("demo");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(ws.join(".harnix/agents")).unwrap();

    fs::write(ws.join("AGENTS.md"), "root agent rule\n").unwrap();
    fs::write(ws.join("CLAUDE.md"), "root claude compat\n").unwrap();
    fs::write(sub.join("AGENTS.md"), "sub crate rule\n").unwrap();
    fs::write(sub.join("lib.rs"), "pub fn demo() {}\n").unwrap();
    fs::write(
        ws.join(".harnix/agents/reviewer.md"),
        "---\ntitle: 自定义审校官\n---\n按严格规范检查。",
    )
    .unwrap();
    fs::write(
        ws.join(".harnix/config.toml"),
        "[agent]\ndefault_provider = \"ollama\"\ndefault_model = \"mock-global\"\n[agent.role_bindings]\nreviewer = \"ollama::mock-impl\"\n",
    )
    .unwrap();

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let (oa_url, _) = spawn_mock_llm(vec![(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"审校完成\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string(),
    )])
    .await;

    write_test_connections(&root, &[("ollama", "openai", &format!("{oa_url}/v1"), "")]);
    let mut rpc_id = 0u64;
    let resp = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentRunReq(AgentRunReq {
            workspace_root: ws.display().to_string(),
            prompt: "审查 demo".to_string(),
            role: "reviewer".to_string(),
            active_file: sub.join("lib.rs").display().to_string(),
            provider_override: String::new(),
            model_override: String::new(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode: "local_only".to_string(),
            implementer_model: "ollama/mock-impl".to_string(),
            enable_package_proxy: false,
            proxy_offline_only: true,
        }),
    )
    .await;
    let control_envelope::Payload::AgentRunResp(rr) = resp else {
        panic!("expected AgentRunResp");
    };
    assert!(rr.ok, "{}", rr.message);
    assert_eq!(rr.model, "mock-impl");
    assert!(rr.model_source_layer.contains("role_config(reviewer)"));
    assert_eq!(rr.binding_warnings.len(), 1);
    assert_eq!(
        rr.loaded_instructions,
        vec!["AGENTS.md", "CLAUDE.md", "crates/demo/AGENTS.md"]
    );

    let prov = rpc(
        &mut ctrl,
        &mut rpc_id,
        control_envelope::Payload::AgentProvenanceReq(AgentProvenanceReq {
            workspace_root: ws.display().to_string(),
            task_id: String::new(),
        }),
    )
    .await;
    let control_envelope::Payload::AgentProvenanceResp(pr) = prov else {
        panic!("expected AgentProvenanceResp");
    };
    assert_eq!(pr.entries.len(), 1);
    assert_eq!(pr.entries[0].role, "reviewer");

    let _ = shutdown_tx.send(());
    let _ = server.await;
}
