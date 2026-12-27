//! M4b-2d 角色化模型路由（D26 / FR-F17~F26）端到端验收测试：
//! 1. 加载 `.harnix/agents/auditor.md` 自定义角色并与 5 个内置角色一起通过 `AgentProviderConfigResp.roles` 返回；
//! 2. 通过 `AgentProviderConfigReq(save_roles=true)` 保存角色绑定、备用链与同模型提醒开关，验证按角色路由到不同模型与对应 `credentials.json` 密钥；
//! 3. FR-F25 备用模型回退：主模型连续返回 HTTP 503 后自动切换至备用模型端点完成任务，发出 `model_fallback` 事件并写入审计日志；
//! 4. FR-F26 同模型软提示：同模型 `reviewer` + `implementer` 发出 `role_warning`，开启 `ignore_same_model_review_warning=true` 后抑制。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    AgentAuditVerifyReq, AgentEventsSubReq, AgentProviderConfigReq, AgentRoleBindingUpdateProto,
    AgentSessionTurnReq, AgentStreamEvent, ControlEnvelope, EndpointKind, MuxClient, MuxStream,
    RuntimeInfo, StreamKind, TOKEN_FILENAME, control_envelope, read_frame, write_frame,
};
use harnixd::{DaemonConfig, run_daemon_until};
use serde_json::Value;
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
    base.join(format!("hx-m4b2d-{label}-{}-{nanos}", std::process::id()))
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
        .open_control_and_hello("m4b2d-test-client", "0.1.0", &token)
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

fn write_test_connections(user_dir: &Path, conns: &[(&str, &str, &str, &str)]) {
    fs::create_dir_all(user_dir).unwrap();
    let mut toml = String::from("[agent]\nprovider_connections = [\n");
    for (id, kind, url, binding_url) in conns {
        let binding = if binding_url.is_empty() {
            String::new()
        } else {
            format!(", credential_base_url = \"{binding_url}\"")
        };
        toml.push_str(&format!(
            "  {{ id = \"{id}\", kind = \"{kind}\", display_name = \"{id}\", base_url = \"{url}\"{binding} }},\n"
        ));
    }
    toml.push_str("]\n");
    fs::write(user_dir.join("config.toml"), toml).unwrap();
}

fn sse_reply(text: &str) -> (String, String) {
    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string();
    let body = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{}\"}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":12,\"completion_tokens\":6}}}}\n\ndata: [DONE]\n\n",
        text.replace('"', "\\\"")
    );
    (hdr, body)
}

#[tokio::test]
async fn m4b2d_role_routing_fallback_and_warnings_e2e() {
    let root = unique_test_dir("routing");
    let _cleanup = DirCleanup(root.clone());
    let user_dir = root.join("user");
    let rt_dir = user_dir.join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(ws.join(".harnix/agents")).unwrap();
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("src/lib.rs"),
        "pub fn sum(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();

    // 1. 写入自定义 `.harnix/agents/auditor.md`
    fs::write(
        ws.join(".harnix/agents/auditor.md"),
        "---\ntitle: 安全审计员 (auditor)\ndescription: 只读审查权限边界\nmodel: openai::audit-primary\nfallbacks: [deepseek::audit-backup]\n---\n你是安全审计员，请核对边界与错误处理。",
    )
    .unwrap();

    // 为不同 Provider 准备各自独立的 0600 凭据
    let cred_path = user_dir.join("credentials.json");
    harnix_agent::save_provider_credential(&cred_path, "deepseek", "sk-ds-route-key").unwrap();
    harnix_agent::save_provider_credential(&cred_path, "openai", "sk-oa-route-key").unwrap();

    // Mock A（主 DeepSeek / Implementer / 同模型 Reviewer）：
    // req 0: implementer turn (fs_read tool call)
    // req 1: implementer turn (final text)
    // req 2: reviewer same-model turn (触发 role_warning)
    // req 3: reviewer same-model turn after ignore=true (无 role_warning)
    let impl_step1 = (
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string(),
        concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_r1\",\"function\":{\"name\":\"fs_read\",\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\",\\\"start_line\\\":1,\\\"end_line\\\":10}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string(),
    );
    let impl_step2 = sse_reply("implementer 已读取 lib.rs");
    let rev_same_1 = sse_reply("同模型审查结论 1");
    let rev_same_2 = sse_reply("同模型审查结论 2");
    let (mock_primary_url, primary_reqs) =
        spawn_mock_llm_capture(vec![impl_step1, impl_step2, rev_same_1, rev_same_2]).await;

    // Mock B（独立端点：前 4 次故意返回 HTTP 503 Retry-After: 0 耗尽重试，测试 FR-F25 fallback）
    let err_503 = (
        "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Type: application/json"
            .to_string(),
        "{\"error\":\"upstream overloaded\"}".to_string(),
    );
    let (mock_failing_url, failing_reqs) = spawn_mock_llm_capture(vec![
        err_503.clone(),
        err_503.clone(),
        err_503.clone(),
        err_503,
    ])
    .await;

    // Mock C（OpenAI / 备用模型成功端点）
    let (mock_backup_url, backup_reqs) = spawn_mock_llm_capture(vec![
        sse_reply("独立 openai 审查通过"),
        sse_reply("已通过备用模型完成兜底回答"),
    ])
    .await;

    harnix_agent::save_provider_credential(&cred_path, "openai-down", "sk-oa-down").unwrap();
    write_test_connections(
        &user_dir,
        &[
            ("deepseek", "deepseek", &mock_primary_url, &mock_primary_url),
            ("openai", "openai", &mock_backup_url, &mock_backup_url),
            (
                "openai-down",
                "openai",
                &mock_failing_url,
                &mock_failing_url,
            ),
        ],
    );
    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let events = subscribe_agent_events(&mux, &ws).await;
    let mut id = 0u64;

    // 2. 保存全局默认（deepseek -> mock_primary_url）并配置角色路由（reviewer 先绑到同模型触发 FR-F26，fixer 绑到会 503 的端点并配 fallback 到 mock_backup_url）
    let cfg_save = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: ws.display().to_string(),
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: String::new(),
            egress_mode: "cloud_direct".to_string(),
            api_key: String::new(),
            save_roles: true,
            role_updates: vec![
                AgentRoleBindingUpdateProto {
                    role: "implementer".to_string(),
                    binding: "deepseek::ds-impl-v1".to_string(),
                    fallbacks: Vec::new(),
                },
                AgentRoleBindingUpdateProto {
                    role: "fixer".to_string(),
                    binding: "openai-down::primary-down".to_string(),
                    fallbacks: vec!["openai::backup-ok".to_string()],
                },
                AgentRoleBindingUpdateProto {
                    role: "reviewer".to_string(),
                    binding: "deepseek::ds-impl-v1".to_string(),
                    fallbacks: Vec::new(),
                },
            ],
            ignore_same_model_review_warning: false,
            require_verification_before_finish: false,
            enable_project_hooks: false,
            reasoning_effort: String::new(),
            save_provider_only: false,
            clear_api_key: false,
            refresh_models: false,
            connection_save: false,
            connection_delete: false,
            connection_id: String::new(),
            connection_kind: String::new(),
            connection_display_name: String::new(),
            ..Default::default()
        }),
    )
    .await
    {
        control_envelope::Payload::AgentProviderConfigResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(cfg_save.ok, "{}", cfg_save.message);
    assert!(!cfg_save.ignore_same_model_review_warning);
    assert!(
        cfg_save.roles.iter().any(|r| r.name == "auditor"),
        "expected custom role auditor in {:?}",
        cfg_save.roles
    );
    let rev_entry = cfg_save
        .roles
        .iter()
        .find(|r| r.name == "reviewer")
        .unwrap();
    assert_eq!(rev_entry.effective_provider, "deepseek");
    assert_eq!(rev_entry.effective_model, "ds-impl-v1");
    assert!(
        rev_entry
            .warnings
            .iter()
            .any(|w| w.contains("使用同一模型")),
        "expected same-model warning, got {:?}",
        rev_entry.warnings
    );

    // 3. 在同一会话先跑 implementer，再跑同模型 reviewer（触发 FR-F26 role_warning）
    let t_impl = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: String::new(),
            prompt: "读取 src/lib.rs 并总结".to_string(),
            mode: "advisor".to_string(),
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
    assert!(t_impl.ok);
    let session_id = t_impl.session_id.clone();
    let impl_done = wait_for_task_done(&events, &t_impl.task_id).await;
    assert_eq!(impl_done.kind, "task_completed");

    let t_rev1 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: session_id.clone(),
            prompt: "审查刚才改动".to_string(),
            mode: "advisor".to_string(),
            role: "reviewer".to_string(),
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
    let rev1_done = wait_for_task_done(&events, &t_rev1.task_id).await;
    assert_eq!(rev1_done.kind, "task_completed");
    assert!(
        events
            .lock()
            .await
            .iter()
            .any(|e| e.task_id == t_rev1.task_id
                && e.kind == "role_warning"
                && e.delta.contains("使用同一模型")),
        "expected same-model role_warning for reviewer"
    );

    // 4. 开启 ignore_same_model_review_warning=true，并把 reviewer 改绑回不同模型或验证提醒消失
    let cfg_ignore = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: ws.display().to_string(),
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: String::new(),
            egress_mode: String::new(),
            api_key: String::new(),
            save_roles: true,
            role_updates: Vec::new(),
            ignore_same_model_review_warning: true,
            require_verification_before_finish: false,
            enable_project_hooks: false,
            reasoning_effort: String::new(),
            save_provider_only: false,
            clear_api_key: false,
            refresh_models: false,
            connection_save: false,
            connection_delete: false,
            connection_id: String::new(),
            connection_kind: String::new(),
            connection_display_name: String::new(),
            ..Default::default()
        }),
    )
    .await
    {
        control_envelope::Payload::AgentProviderConfigResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(cfg_ignore.ignore_same_model_review_warning);
    let rev_entry2 = cfg_ignore
        .roles
        .iter()
        .find(|r| r.name == "reviewer")
        .unwrap();
    assert!(
        rev_entry2
            .warnings
            .iter()
            .all(|w| !w.contains("使用同一模型")),
        "same-model warning should be suppressed once ignored"
    );

    let t_rev2 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: session_id.clone(),
            prompt: "再次同模型审查".to_string(),
            mode: "advisor".to_string(),
            role: "reviewer".to_string(),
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
    let done_rev2 = wait_for_task_done(&events, &t_rev2.task_id).await;
    assert_eq!(done_rev2.kind, "task_completed", "{}", done_rev2.delta);
    assert!(
        !events
            .lock()
            .await
            .iter()
            .any(|e| e.task_id == t_rev2.task_id && e.kind == "role_warning"),
        "role_warning should not emit when ignored"
    );

    // 5. 将 reviewer 切换到独立 openai 模型 + 密钥验证多 Provider 按角色密钥隔离，以及 fixer 503 -> FR-F25 备用模型回退
    let _ = rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: ws.display().to_string(),
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: String::new(),
            egress_mode: String::new(),
            api_key: String::new(),
            save_roles: true,
            role_updates: vec![AgentRoleBindingUpdateProto {
                role: "reviewer".to_string(),
                binding: "openai::oa-review-v2".to_string(),
                fallbacks: Vec::new(),
            }],
            ignore_same_model_review_warning: true,
            require_verification_before_finish: false,
            enable_project_hooks: false,
            reasoning_effort: String::new(),
            save_provider_only: false,
            clear_api_key: false,
            refresh_models: false,
            connection_save: false,
            connection_delete: false,
            connection_id: String::new(),
            connection_kind: String::new(),
            connection_display_name: String::new(),
            ..Default::default()
        }),
    )
    .await;

    let t_rev_oa = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: String::new(),
            prompt: "用独立 openai 模型审查".to_string(),
            mode: "advisor".to_string(),
            role: "reviewer".to_string(),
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
    assert_eq!(
        wait_for_task_done(&events, &t_rev_oa.task_id).await.kind,
        "task_completed"
    );

    let t_fixer = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: String::new(),
            prompt: "触发备用模型回退".to_string(),
            mode: "advisor".to_string(),
            role: "fixer".to_string(),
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
    let fixer_done = wait_for_task_done(&events, &t_fixer.task_id).await;
    assert_eq!(fixer_done.kind, "task_completed");
    assert!(
        events
            .lock()
            .await
            .iter()
            .any(|e| e.task_id == t_fixer.task_id && e.kind == "model_fallback"),
        "expected FR-F25 model_fallback event"
    );

    // 校验各 Provider 收到了各自的 Authorization Bearer 密钥与路由模型名
    let p_reqs = primary_reqs.lock().await;
    assert_eq!(p_reqs.len(), 4);
    assert!(
        p_reqs[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-ds-route-key")
    );
    let f_reqs = failing_reqs.lock().await;
    assert_eq!(f_reqs.len(), 4);
    let b_reqs = backup_reqs.lock().await;
    assert_eq!(b_reqs.len(), 2);
    assert!(
        b_reqs[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-oa-route-key")
    );
    let b0_body: Value = serde_json::from_str(b_reqs[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(b0_body["model"].as_str(), Some("oa-review-v2"));
    let b1_body: Value = serde_json::from_str(b_reqs[1].split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(b1_body["model"].as_str(), Some("backup-ok"));

    // 审计链完整通过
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
    assert!(audit_resp.ok, "{}", audit_resp.summary);

    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn multi_provider_save_only_live_model_discovery_and_auto_routing_e2e() {
    let dir = unique_test_dir("multi-provider");
    let _cleanup = DirCleanup(dir.clone());
    let ws = dir.join("ws");
    let runtime_dir = dir.join("user").join("rt");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&runtime_dir).unwrap();

    // Mock OpenAI 与 DeepSeek 两个独立服务端，同时支持 GET /models 与 POST /chat/completions
    async fn start_mock(models_json: &'static str, reply_tag: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = if first_line.starts_with("GET ") && first_line.contains("/models") {
                        models_json.to_string()
                    } else {
                        format!(
                            r#"{{"id":"c1","object":"chat.completion","choices":[{{"index":0,"message":{{"role":"assistant","content":"{reply_tag}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":5,"completion_tokens":3}}}}"#
                        )
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}/v1")
    }

    let ds_url = start_mock(
        r#"{"data":[{"id":"deepseek-chat"},{"id":"deepseek-reasoner"}]}"#,
        "from-deepseek",
    )
    .await;
    let oa_url = start_mock(
        r#"{"data":[{"id":"gpt-4.1"},{"id":"o3-mini"}]}"#,
        "from-openai",
    )
    .await;

    write_test_connections(&dir.join("user"), &[]);
    let (_mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&runtime_dir).await;
    let mut id = 10u64;

    // 1. 独立保存 DeepSeek（不覆盖默认），初始为 local_only 时应自动切到 auto + cloud_direct
    let r1 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: ws.display().to_string(),
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: ds_url,
            egress_mode: "cloud_direct".to_string(),
            api_key: "sk-ds-multi".to_string(),
            save_roles: false,
            role_updates: Vec::new(),
            ignore_same_model_review_warning: false,
            require_verification_before_finish: false,
            enable_project_hooks: false,
            reasoning_effort: String::new(),
            save_provider_only: false,
            clear_api_key: false,
            refresh_models: true,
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
    assert_eq!(r1.connections.len(), 1);
    assert_eq!(r1.connections[0].id, "deepseek-1");
    assert_eq!(r1.egress_mode, "cloud_direct");
    assert!(
        r1.available_models
            .iter()
            .any(|m| m.provider == "deepseek-1" && m.id == "deepseek-chat" && m.source == "live")
    );

    // 2. 再独立保存 OpenAI，不应覆盖全局默认 auto，并且聚合两个供应商的全部实时模型
    let r2 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: ws.display().to_string(),
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: oa_url,
            egress_mode: String::new(),
            api_key: "sk-oa-multi".to_string(),
            save_roles: false,
            role_updates: Vec::new(),
            ignore_same_model_review_warning: false,
            require_verification_before_finish: false,
            enable_project_hooks: false,
            reasoning_effort: String::new(),
            save_provider_only: false,
            clear_api_key: false,
            refresh_models: true,
            connection_save: true,
            connection_delete: false,
            connection_id: String::new(),
            connection_kind: "openai".to_string(),
            connection_display_name: "OpenAI".to_string(),
            ..Default::default()
        }),
    )
    .await
    {
        control_envelope::Payload::AgentProviderConfigResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(r2.connections.len(), 2);
    let ds_conn_id = r2
        .connections
        .iter()
        .find(|c| c.kind == "deepseek")
        .unwrap()
        .id
        .clone();
    let oa_conn_id = r2
        .connections
        .iter()
        .find(|c| c.kind == "openai")
        .unwrap()
        .id
        .clone();
    assert!(
        r2.available_models
            .iter()
            .any(|m| m.provider == ds_conn_id && m.id == "deepseek-reasoner")
    );
    assert!(
        r2.available_models
            .iter()
            .any(|m| m.provider == oa_conn_id && m.id == "gpt-4.1")
    );
    assert!(!r2.auto_resolved_label.is_empty());

    // 3. 显式跨供应商调用内联改写（指定 openai/gpt-4.1）
    let ie = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentInlineEditReq(harnix_protocol::AgentInlineEditReq {
            workspace_root: ws.display().to_string(),
            file_path: "main.rs".to_string(),
            selected_text: "fn a() {}".to_string(),
            prefix_context: String::new(),
            suffix_context: String::new(),
            instruction: "改写".to_string(),
            provider_override: oa_conn_id.clone(),
            model_override: "gpt-4.1".to_string(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode_override: "cloud_direct".to_string(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentInlineEditResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(ie.ok, "{}", ie.message);
    assert_eq!(ie.provider, oa_conn_id);
    assert_eq!(ie.model, "gpt-4.1");
    assert_eq!(ie.replacement, "from-openai");

    let _ = shutdown_tx.send(());
    let _ = server.await;
}
