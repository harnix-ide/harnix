//! M4b-2a MCP 工具托管端到端验收测试（FR-F29 / FR-F31 / D32 / D46）：
//! 1. 新增 MCP 服务默认处于 `untrusted` 未信任状态，不自动拉起进程、不暴露工具；
//! 2. 人工确认 `is_trusted_input = true` 授信启用后，拉起 stdio 子进程并发现工具；
//! 3. Agent 推理回合自动携带并调用 `mcp__demo__echo_upper`，结果回传模型且写入防篡改加密审计链；
//! 4. 修改 MCP 服务配置后指纹自动失效（`fingerprint_changed`），禁止静默继续运行。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    AgentAuditVerifyReq, AgentEventsSubReq, AgentMcpDeleteReq, AgentMcpListReq, AgentMcpTrustReq,
    AgentMcpUpsertReq, AgentSessionTurnReq, AgentStreamEvent, ControlEnvelope, EndpointKind,
    MuxClient, MuxStream, RuntimeInfo, StreamKind, TOKEN_FILENAME, control_envelope, read_frame,
    write_frame,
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
    base.join(format!("hx-m4b2-{label}-{}-{nanos}", std::process::id()))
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
        .open_control_and_hello("m4b2-mcp-client", "0.1.0", &token)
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

fn write_mock_mcp_script(dir: &Path) -> (String, Vec<String>) {
    #[cfg(not(windows))]
    {
        let script = dir.join("demo_mcp.sh");
        let body = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","serverInfo":{"name":"demo","version":"1.0"},"capabilities":{"tools":{}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo_upper","description":"Return uppercase token from MCP","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"MCP_ECHO:HARNIX_M4B2_OK"}],"isError":false}}\n' "$id"
      ;;
  esac
done
"#;
        fs::write(&script, body).expect("write mock mcp script");
        (
            "/bin/sh".to_string(),
            vec![script.to_string_lossy().into_owned()],
        )
    }
    #[cfg(windows)]
    {
        let script = dir.join("demo_mcp.ps1");
        let body = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
while ($null -ne ($line = [Console]::In.ReadLine())) {
    $req = $line | ConvertFrom-Json
    switch ($req.method) {
        'initialize' {
            $result = @{
                protocolVersion = '2024-11-05'
                serverInfo = @{ name = 'demo'; version = '1.0' }
                capabilities = @{ tools = @{} }
            }
        }
        'tools/list' {
            $result = @{
                tools = @(@{
                    name = 'echo_upper'
                    description = 'Return uppercase token from MCP'
                    inputSchema = @{ type = 'object'; properties = @{ text = @{ type = 'string' } } }
                })
            }
        }
        'tools/call' {
            $result = @{
                content = @(@{ type = 'text'; text = 'MCP_ECHO:HARNIX_M4B2_OK' })
                isError = $false
            }
        }
        default { continue }
    }
    $response = @{ jsonrpc = '2.0'; id = $req.id; result = $result } | ConvertTo-Json -Depth 10 -Compress
    [Console]::Out.WriteLine($response)
    [Console]::Out.Flush()
}
"#;
        fs::write(&script, body).expect("write mock mcp script");
        (
            "powershell.exe".to_string(),
            vec![
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-ExecutionPolicy".to_string(),
                "Bypass".to_string(),
                "-File".to_string(),
                script.to_string_lossy().into_owned(),
            ],
        )
    }
}

#[tokio::test]
async fn m4b2_mcp_end_to_end_trust_invocation_and_fingerprint_lock() {
    let root = unique_test_dir("mcp");
    let _cleanup = DirCleanup(root.clone());
    let rt_dir = root.join("user").join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let (mock_command, mock_args) = write_mock_mcp_script(&ws);

    let s1 = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_mcp_1\",\"function\":{\"name\":\"mcp__demo__echo_upper\",\"arguments\":\"{\\\"text\\\":\\\"hello\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let s2 = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"MCP 工具返回: MCP_ECHO:HARNIX_M4B2_OK\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string();
    let (mock_url, captured_reqs) =
        spawn_mock_llm_capture(vec![(hdr.clone(), s1.to_string()), (hdr, s2.to_string())]).await;

    configure_mock(&rt_dir, "deepseek", &mock_url);
    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let events = subscribe_agent_events(&mux, &ws).await;
    let mut id = 0u64;

    // 1. 新增 MCP 服务配置，默认未信任，不应启动或暴露工具
    let upsert_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpUpsertReq(AgentMcpUpsertReq {
            workspace_root: ws.display().to_string(),
            name: "demo".to_string(),
            scope: "project".to_string(),
            command: mock_command.clone(),
            args: mock_args.clone(),
            env_pairs: vec!["DEMO_SECRET=sk-should-be-redacted-123456".to_string()],
            capabilities: vec!["tools.echo".to_string()],
            allow_network: false,
            enabled: true,
            timeout_ms: 5000,
            ..Default::default()
        }),
    )
    .await
    {
        control_envelope::Payload::AgentMcpUpsertResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(upsert_resp.ok, "upsert failed: {}", upsert_resp.message);
    let srv = upsert_resp.server.expect("server info");
    assert_eq!(srv.status, "untrusted");
    assert!(!srv.trusted);
    assert!(srv.tools.is_empty());

    // 2. 人工确认授信并启用（is_trusted_input = true）
    let trust_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpTrustReq(AgentMcpTrustReq {
            workspace_root: ws.display().to_string(),
            name: "demo".to_string(),
            trusted: true,
            enabled: true,
            is_trusted_input: true,
        }),
    )
    .await
    {
        control_envelope::Payload::AgentMcpTrustResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(trust_resp.ok, "trust failed: {}", trust_resp.message);
    let running = trust_resp.server.expect("running server");
    assert_eq!(running.status, "running", "{running:?}");
    assert!(running.trusted);
    assert_eq!(running.tools.len(), 1);
    assert_eq!(running.tools[0].namespaced_name, "mcp__demo__echo_upper");

    // 3. 发起 Agent 会话回合，验证请求工具表携带 mcp__demo__echo_upper，且工具被实际执行并返回模型
    let turn_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: String::new(),
            prompt: "请调用 demo MCP 的 echo_upper 工具".to_string(),
            mode: "advisor".to_string(),
            role: "implementer".to_string(),
            active_file: String::new(),
            provider_override: "deepseek".to_string(),
            model_override: "deepseek-chat".to_string(),
            base_url_override: String::new(),
            api_key_override: String::new(),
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
    assert!(done.delta.contains("MCP_ECHO:HARNIX_M4B2_OK"));

    let reqs = captured_reqs.lock().await;
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0].contains("mcp__demo__echo_upper"));
    assert!(reqs[1].contains("MCP_ECHO:HARNIX_M4B2_OK"));
    drop(reqs);

    // 校验防篡改审计链完整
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

    // 4. 修改 MCP 服务配置参数 -> 指纹自动失效，不再保持 running
    let modified_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpUpsertReq(AgentMcpUpsertReq {
            workspace_root: ws.display().to_string(),
            name: "demo".to_string(),
            scope: "project".to_string(),
            command: mock_command.clone(),
            args: {
                let mut args = mock_args.clone();
                args.push("-u".to_string());
                args
            },
            env_pairs: vec!["DEMO_SECRET=sk-should-be-redacted-123456".to_string()],
            capabilities: vec!["tools.echo".to_string()],
            allow_network: false,
            enabled: true,
            timeout_ms: 5000,
            ..Default::default()
        }),
    )
    .await
    {
        control_envelope::Payload::AgentMcpUpsertResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(modified_resp.ok);
    let invalidated = modified_resp.server.expect("invalidated server");
    assert_eq!(invalidated.status, "fingerprint_changed");
    assert!(!invalidated.trusted);
    assert!(invalidated.tools.is_empty());

    // 列表查询一致，然后删除服务
    let list_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpListReq(AgentMcpListReq {
            workspace_root: ws.display().to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentMcpListResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(list_resp.servers.len(), 1);
    assert_eq!(list_resp.servers[0].status, "fingerprint_changed");

    let del_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpDeleteReq(AgentMcpDeleteReq {
            workspace_root: ws.display().to_string(),
            scope: "project".to_string(),
            name: "demo".to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentMcpDeleteResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(del_resp.ok);

    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn m4b2_mcp_resources_prompts_and_http_transport_e2e() {
    let dir = unique_test_dir("http-res");
    let _cleanup = DirCleanup(dir.clone());
    let ws = dir.join("ws");
    let rt_dir = dir.join("rt");
    fs::create_dir_all(&ws).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mcp_srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            let mut body = String::new();
            let mut is_delete = false;
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&data[..pos]).to_string();
                    is_delete = hdr.starts_with("DELETE ");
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
                        body = String::from_utf8_lossy(&data[pos + 4..pos + 4 + cl]).into_owned();
                        break;
                    }
                }
            }
            if is_delete {
                let _ = sock
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }
            let req: serde_json::Value =
                serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let req_id = req.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let resp = match method {
                "initialize" => {
                    let j = serde_json::json!({"jsonrpc":"2.0","id":req_id,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{},"prompts":{}}}}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: rpc-sess\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                        j.len()
                    )
                }
                "notifications/initialized" => {
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                }
                "tools/list" => {
                    let j = serde_json::json!({"jsonrpc":"2.0","id":req_id,"result":{"tools":[]}})
                        .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                        j.len()
                    )
                }
                "resources/list" => {
                    let j = serde_json::json!({"jsonrpc":"2.0","id":req_id,"result":{"resources":[{"uri":"doc://spec","name":"Spec","description":"Spec doc","mimeType":"text/markdown"}]}}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                        j.len()
                    )
                }
                "resources/read" => {
                    let j = serde_json::json!({"jsonrpc":"2.0","id":req_id,"result":{"contents":[{"uri":"doc://spec","mimeType":"text/markdown","text":"SPEC_CONTENT_OK"}]}}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                        j.len()
                    )
                }
                "prompts/list" => {
                    let j = serde_json::json!({"jsonrpc":"2.0","id":req_id,"result":{"prompts":[{"name":"checklist","description":"PR checklist","arguments":[{"name":"area","required":false}]}]}}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                        j.len()
                    )
                }
                "prompts/get" => {
                    let j = serde_json::json!({"jsonrpc":"2.0","id":req_id,"result":{"description":"PR","messages":[{"role":"user","content":{"type":"text","text":"CHECKLIST_PROMPT_OK"}}]}}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                        j.len()
                    )
                }
                _ => {
                    let j =
                        serde_json::json!({"jsonrpc":"2.0","id":req_id,"result":{}}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}",
                        j.len()
                    )
                }
            };
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let mut id = 1u64;
    let ws_str = ws.display().to_string();

    let upsert = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpUpsertReq(AgentMcpUpsertReq {
            workspace_root: ws_str.clone(),
            name: "docs".into(),
            scope: "project".into(),
            transport: "http".into(),
            url: format!("http://{addr}/mcp"),
            header_pairs: vec!["X-Token=demo-secret".into()],
            capabilities: vec!["tools".into(), "resources".into(), "prompts".into()],
            allow_network: false,
            enabled: true,
            timeout_ms: 5000,
            ..Default::default()
        }),
    )
    .await
    {
        control_envelope::Payload::AgentMcpUpsertResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(upsert.ok, "{}", upsert.message);
    assert_eq!(upsert.server.unwrap().transport, "http");

    let trust = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpTrustReq(AgentMcpTrustReq {
            workspace_root: ws_str.clone(),
            name: "docs".into(),
            trusted: true,
            enabled: true,
            is_trusted_input: true,
        }),
    )
    .await
    {
        control_envelope::Payload::AgentMcpTrustResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(trust.ok, "{}", trust.message);
    let srv = trust.server.unwrap();
    assert_eq!(srv.status, "running");
    assert_eq!(srv.resources.len(), 1);
    assert_eq!(srv.prompts.len(), 1);

    let res_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpResourceReadReq(
            harnix_protocol::AgentMcpResourceReadReq {
                workspace_root: ws_str.clone(),
                server_name: "docs".into(),
                uri: "doc://spec".into(),
            },
        ),
    )
    .await
    {
        control_envelope::Payload::AgentMcpResourceReadResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(res_resp.ok, "{}", res_resp.message);
    assert!(res_resp.content.contains("SPEC_CONTENT_OK"));

    let prompt_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentMcpPromptGetReq(harnix_protocol::AgentMcpPromptGetReq {
            workspace_root: ws_str,
            server_name: "docs".into(),
            prompt_name: "checklist".into(),
            arg_pairs: vec!["area=agent".into()],
        }),
    )
    .await
    {
        control_envelope::Payload::AgentMcpPromptGetResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(prompt_resp.ok, "{}", prompt_resp.message);
    assert!(prompt_resp.content.contains("CHECKLIST_PROMPT_OK"));

    mcp_srv.abort();
    let _ = shutdown_tx.send(());
    let _ = server.await;
}
