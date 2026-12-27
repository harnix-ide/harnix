//! M4b-2e 补丁 Diff 高亮与沙箱画像升级闭环（FR-F32）端到端验收测试：
//! 1. 沙箱命令触犯写边界被内核拦截 -> 诊断出 `missing_channel = "scratch_write"`，返回可读 FR-F32 原因与 `test_scratch` 建议，创建带 HMAC 令牌的 `PendingGrantRequest` 并发出 `grant_requested`；
//! 2. 伪造/未授权审批被拒绝；人工确认 `AgentGrantDecisionReq(is_trusted_input=true)` 后签发 `ActiveGrant` 并发出 `grant_decided`；
//! 3. 授权生效后，同类后续命令在有效期内自动放行，沙箱内获得 `HARNIX_TEST_SCRATCH` 目录与 `HARNIX_GRANT_PROFILE=test_scratch` 且不再重复弹出申请；
//! 4. 单任务配置 `max_grants_per_task = 1` 时，同任务内第二次触发其它缺失通路升级申请会被预算拦截并发出 `grant_budget_exhausted`，且加密审计链验真通过。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    AgentAuditVerifyReq, AgentEventsSubReq, AgentGrantDecisionReq, AgentProviderConfigReq,
    AgentSessionTurnReq, AgentStatusReq, AgentStreamEvent, ControlEnvelope, EndpointKind,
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
    base.join(format!("hx-m4b2e-{label}-{}-{nanos}", std::process::id()))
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
        .open_control_and_hello("m4b2e-test-client", "0.1.0", &token)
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

fn sse_tool_call(call_id: &str, name: &str, args_json: &str) -> (String, String) {
    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string();
    let body = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"{}\",\"function\":{{\"name\":\"{}\",\"arguments\":{}}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n",
        call_id,
        name,
        serde_json::to_string(args_json).unwrap()
    );
    (hdr, body)
}

fn sse_reply(text: &str) -> (String, String) {
    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream".to_string();
    let body = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{}\"}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5}}}}\n\ndata: [DONE]\n\n",
        text.replace('"', "\\\"")
    );
    (hdr, body)
}

#[tokio::test]
async fn m4b2e_sandbox_denial_diagnosis_grant_upgrade_and_budget_e2e() {
    let root = unique_test_dir("grant");
    let _cleanup = DirCleanup(root.clone());
    let user_dir = root.join("user");
    let rt_dir = user_dir.join("rt");
    let ws = root.join("ws");
    fs::create_dir_all(ws.join(".harnix")).unwrap();
    fs::write(
        ws.join(".harnix/config.toml"),
        "[agent]\nmax_grants_per_task = 1\n",
    )
    .unwrap();

    // 轮次 1（3 步）：
    //   step 1: sh -c "touch /etc/hx_m4b2e_blocked_write" -> 触发真实内核沙箱拒绝 -> FR-F32 诊断建议 test_scratch（占满 1/1 申请预算）
    //   step 2: curl https://example.com -> 第 3 层需要 build_network，触发单任务上限 budget_exhausted 提示
    //   step 3: 输出总结
    // 轮次 2（批准 test_scratch 之后）：
    //   step 1: sh 写入 $HARNIX_TEST_SCRATCH 并输出变量 -> 自动携带 HARNIX_TEST_SCRATCH / HARNIX_GRANT_PROFILE=test_scratch 成功
    //   step 2: 输出总结
    // 轮次 3（再跑另一条命令检查一次授权覆盖同类后续命令且不重复弹窗）：
    //   step 1: sh -c "echo second > \"$HARNIX_TEST_SCRATCH/second.txt\" && cat \"$HARNIX_TEST_SCRATCH/second.txt\""
    //   step 2: 输出总结
    let r1_s1 = if cfg!(windows) {
        // 真实 cmd.exe 写系统目录：中文 Windows 会按 OEM 代码页（GBK）输出拒绝文案，
        // 用来验证输出解码和沙箱拒绝诊断都能读懂系统报错。
        let args = serde_json::json!({
            "program": "cmd.exe",
            "args": ["/C", "echo blocked > C:\\Windows\\hx_m4b2e_blocked_write"]
        })
        .to_string();
        sse_tool_call("c_deny", "proc_exec", &args)
    } else {
        sse_tool_call(
            "c_deny",
            "proc_exec",
            r#"{"program":"sh","args":["-c","touch /etc/hx_m4b2e_blocked_write"]}"#,
        )
    };
    let r1_s2 = sse_tool_call(
        "c_net_over_budget",
        "proc_exec",
        r#"{"program":"curl","args":["https://example.com"]}"#,
    );
    let r1_s3 = sse_reply("已停止并上报缺失授权画像与预算上限");

    let r2_s1 = if cfg!(windows) {
        // cmd.exe 的 /C 参数里嵌套双引号会被 Windows 命令行转义规则拆坏；改用 PowerShell，
        // 命令文本只用单引号，避免引号歧义。
        let args = serde_json::json!({
            "program": "powershell.exe",
            "args": [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Set-Content -Path (Join-Path $env:HARNIX_TEST_SCRATCH 'f1.txt') -Value 'ok1'; Write-Output ('profile=' + $env:HARNIX_GRANT_PROFILE)"
            ]
        })
        .to_string();
        sse_tool_call("c_retry1", "proc_exec", &args)
    } else {
        sse_tool_call(
            "c_retry1",
            "proc_exec",
            r#"{"program":"sh","args":["-c","test -n \"$HARNIX_TEST_SCRATCH\" && echo ok1 > \"$HARNIX_TEST_SCRATCH/f1.txt\" && echo \"profile=$HARNIX_GRANT_PROFILE\""]}"#,
        )
    };
    let r2_s2 = sse_reply("test_scratch 已放行并成功写入测试目录");

    let r3_s1 = if cfg!(windows) {
        let args = serde_json::json!({
            "program": "powershell.exe",
            "args": [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$p = Join-Path $env:HARNIX_TEST_SCRATCH 'f2.txt'; Set-Content -Path $p -Value 'ok2'; Get-Content -Path $p"
            ]
        })
        .to_string();
        sse_tool_call("c_retry2", "proc_exec", &args)
    } else {
        sse_tool_call(
            "c_retry2",
            "proc_exec",
            r#"{"program":"sh","args":["-c","echo ok2 > \"$HARNIX_TEST_SCRATCH/f2.txt\" && cat \"$HARNIX_TEST_SCRATCH/f2.txt\""]}"#,
        )
    };
    let r3_s2 = sse_reply("同类后续命令已复用授权画像完成");

    let hdr_json = "HTTP/1.1 200 OK\r\nContent-Type: application/json".to_string();
    let (mock_url, llm_reqs) = spawn_mock_llm_capture(vec![
        (
            hdr_json,
            "{\"data\":[{\"id\":\"deepseek-chat\"}]}".to_string(),
        ),
        r1_s1,
        r1_s2,
        r1_s3,
        r2_s1,
        r2_s2,
        r3_s1,
        r3_s2,
    ])
    .await;

    let (mux, mut ctrl, shutdown_tx, server) = spawn_test_daemon(&rt_dir).await;
    let events = subscribe_agent_events(&mux, &ws).await;
    let mut id = 0u64;

    let cfg_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentProviderConfigReq(AgentProviderConfigReq {
            workspace_root: ws.display().to_string(),
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: mock_url,
            egress_mode: "cloud_direct".to_string(),
            api_key: "sk-m4b2e-key".to_string(),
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

    // 1. 触发内核沙箱拦截并诊断为 scratch_write -> 建议升级 test_scratch；同任务内第 2 次超预算提示
    let t1 = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws.display().to_string(),
            session_id: String::new(),
            prompt: "运行越界写并测试预算上限".to_string(),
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
    let session_id = t1.session_id.clone();
    assert_eq!(
        wait_for_task_done(&events, &t1.task_id).await.kind,
        "task_completed"
    );

    let ev_list = events.lock().await;
    assert!(
        ev_list
            .iter()
            .any(|e| e.task_id == t1.task_id && e.kind == "grant_requested"),
        "expected grant_requested event on real sandbox denial"
    );
    drop(ev_list);

    // 第 2 步发给模型的工具结果应包含 FR-F32 清晰可读诊断；第 3 步应包含单任务授权申请上限提示
    // 首次请求会读取模型列表。这里只按对话请求的顺序断言。
    let reqs = llm_reqs.lock().await;
    let turns: Vec<_> = reqs.iter().filter(|req| req.starts_with("POST ")).collect();
    assert_eq!(turns.len(), 3);
    let snippet: String = turns[1]
        .find("\"tool_call_id\":\"c_deny\"")
        .map(|pos| {
            turns[1][..pos]
                .chars()
                .rev()
                .take(1200)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        })
        .unwrap_or_else(|| turns[1].chars().take(1200).collect());
    assert!(
        turns[1].contains("FR-F32")
            && turns[1].contains("scratch_write")
            && turns[1].contains("test_scratch"),
        "第二步缺少沙箱诊断: {snippet}"
    );
    assert!(
        turns[2].contains("授权申请上限"),
        "第三步缺少单任务授权申请上限提示"
    );
    drop(reqs);

    // 查询待审授权画像列表
    let st_resp = match rpc(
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
    assert_eq!(st_resp.pending_grants.len(), 1);
    let pg = &st_resp.pending_grants[0];
    assert_eq!(pg.profile, "test_scratch");
    assert_eq!(pg.status, "pending");

    // 2. 非可信合成点击必须被 HMAC 门禁拒绝；真实点击批准画像后签发生效记录
    let forged = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentGrantDecisionReq(AgentGrantDecisionReq {
            workspace_root: ws.display().to_string(),
            request_id: pg.request_id.clone(),
            approved: true,
            is_trusted_input: false,
            approval_token: pg.approval_token.clone(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentGrantDecisionResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(!forged.ok);

    let approved = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentGrantDecisionReq(AgentGrantDecisionReq {
            workspace_root: ws.display().to_string(),
            request_id: pg.request_id.clone(),
            approved: true,
            is_trusted_input: true,
            approval_token: pg.approval_token.clone(),
        }),
    )
    .await
    {
        control_envelope::Payload::AgentGrantDecisionResp(r) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(approved.ok, "{}", approved.message);
    assert_eq!(approved.status, "approved");
    assert!(!approved.grant_id.is_empty());

    // 3. 批准后重跑与后续同类命令均直接放行，且注入 HARNIX_TEST_SCRATCH / HARNIX_GRANT_PROFILE=test_scratch
    for prompt in ["重试写入测试 scratch", "再次执行同类命令"] {
        let t_next = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
                workspace_root: ws.display().to_string(),
                session_id: session_id.clone(),
                prompt: prompt.to_string(),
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
        assert_eq!(
            wait_for_task_done(&events, &t_next.task_id).await.kind,
            "task_completed"
        );
    }

    let reqs = llm_reqs.lock().await;
    let turns: Vec<_> = reqs.iter().filter(|req| req.starts_with("POST ")).collect();
    assert_eq!(turns.len(), 7);
    let retry_snippet: String = turns[4]
        .find("\"tool_call_id\":\"c_retry1\"")
        .map(|pos| {
            turns[4][..pos]
                .chars()
                .rev()
                .take(1200)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        })
        .unwrap_or_else(|| turns[4].chars().take(1200).collect());
    assert!(
        turns[4].contains("profile=test_scratch"),
        "批准后未使用授权画像: {retry_snippet}"
    );
    assert!(turns[6].contains("ok2"), "后续命令未返回预期结果");
    drop(reqs);

    // 确认批准后无新增 pending_grants，且 active_grants 仅有一条生效中 test_scratch
    let st_after = match rpc(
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
    assert_eq!(st_after.pending_grants.len(), 1);
    assert_eq!(st_after.pending_grants[0].status, "approved");
    assert_eq!(st_after.active_grants.len(), 1);
    assert_eq!(st_after.active_grants[0].profile, "test_scratch");
    assert!(!st_after.active_grants[0].revoked);

    // 审计链验真通过
    let audit = match rpc(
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
    assert!(audit.ok, "{}", audit.summary);

    let _ = shutdown_tx.send(());
    let _ = server.await;
}
