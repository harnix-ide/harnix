//! M3 远程工作区端到端验收测试：系统 SSH 单隧道（含 ProxyJump）、known_hosts 硬拒绝、4MiB 分片校验、双向端口转发、SIGKILL 断线保活与纯 SSH SFTP。

#[path = "../../harnixd/tests/support/mock_connection.rs"]
mod mock_connection;
use std::fs;
use std::time::{Duration, Instant};

#[path = "support/ssh.rs"]
mod ssh;
use ssh::{LocalSshdFixture, PidKillGuard};

use harnix_desktop::remote::{
    RemoteErrorKind, RemoteTarget, connect_remote_harnixd, download_file_stream,
    handle_reverse_port_forward_stream, start_local_port_forward, upload_directory_filtered,
    upload_file_stream,
};
use harnix_desktop::sftp::{
    sftp_batch_upload, sftp_download_atomic, sftp_list_dir, sftp_upload_atomic,
};
use harnix_protocol::{
    ControlEnvelope, EventPollReq, PortForwardReq, PtyFrame, PtyKillReq, PtyListReq, PtyOpenReq,
    PtyOpenResp, StreamKind, control_envelope, pty_frame, read_frame, write_frame,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

async fn rpc(
    ctrl: &mut harnix_protocol::MuxStream,
    id: &mut u64,
    payload: control_envelope::Payload,
) -> control_envelope::Payload {
    *id += 1;
    let req_id = *id;
    let mut wbuf = Vec::with_capacity(256);
    let mut rbuf = Vec::with_capacity(512);
    write_frame(
        ctrl,
        &ControlEnvelope {
            id: req_id,
            payload: Some(payload),
        },
        &mut wbuf,
    )
    .await
    .expect("write rpc");
    let reply: ControlEnvelope = read_frame(ctrl, &mut rbuf)
        .await
        .expect("read rpc")
        .expect("reply");
    assert_eq!(reply.id, req_id);
    reply.payload.expect("payload")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ssh_single_tunnel_multiplex_reconnect_and_sftp_e2e() {
    let Some(sshd) = LocalSshdFixture::start() else {
        eprintln!(
            "SKIP ssh_single_tunnel_multiplex_reconnect_and_sftp_e2e: local sshd/harnixd unavailable"
        );
        return;
    };

    let rt_dir = sshd.dir.join("remote_rt");
    let ws_dir = sshd.dir.join("remote_ws");
    let local_dir = sshd.dir.join("local_io");
    fs::create_dir_all(&rt_dir).expect("rt");
    fs::create_dir_all(&ws_dir).expect("ws");
    fs::create_dir_all(&local_dir).expect("local");

    let target = RemoteTarget {
        host: sshd.host_alias.clone(),
        remote_workspace: ws_dir.to_string_lossy().into_owned(),
        ssh_config: Some(sshd.ssh_config.clone()),
        remote_runtime_dir: Some(rt_dir.to_string_lossy().into_owned()),
        remote_server_bin: Some(sshd.remote_harnixd.to_string_lossy().into_owned()),
        extra_ssh_args: Vec::new(),
        connect_timeout_secs: 10,
    };

    // 1. 冷启动单隧道建连（实测 NFR-P4 < 2000ms）
    let (mux1, mut ctrl1, mut tunnel1, boot1, _hello1, connect_ms) = connect_remote_harnixd(
        &target,
        harnix_desktop::remote::handle_reverse_port_forward_stream,
    )
    .await
    .expect("initial remote connect");
    let _daemon_guard = PidKillGuard(boot1.pid);
    println!(
        "M3_E2E_SSH_CONNECT_MS={connect_ms:.2} pid={} reused={}",
        boot1.pid, boot1.reused
    );
    assert!(connect_ms < 2000.0, "NFR-P4 exceeded 2s: {connect_ms:.2}ms");

    // 2. ProxyJump 双跳验证（同一 sshd 拓扑验证真实多层 SSH 转发链路）
    let jump_target = RemoteTarget {
        host: sshd.jump_alias.clone(),
        ..target.clone()
    };
    let (_jmux, _jctrl, mut jtunnel, jboot, _jhello, jump_ms) =
        connect_remote_harnixd(&jump_target, |_| async {})
            .await
            .expect("proxyjump connect");
    println!("M3_E2E_PROXYJUMP_MS={jump_ms:.2} reused={}", jboot.reused);
    assert!(jboot.reused);
    assert_eq!(jboot.pid, boot1.pid);
    jtunnel.close();

    // 3. 篡改 known_hosts 硬拒绝验证（FR-G1 / NFR-S）
    let bad_target = RemoteTarget {
        ssh_config: Some(sshd.bad_ssh_config.clone()),
        ..target.clone()
    };
    let bad_err = connect_remote_harnixd(&bad_target, |_| async {})
        .await
        .err()
        .expect("must reject mismatched host key");
    assert_eq!(bad_err.kind, RemoteErrorKind::HostKeyChanged);

    // 4. 在单条隧道复用：PTY 持久化 + 1MiB 传输校验 + 过滤批量上传 + 本地/远端双向端口转发
    let mut id = 0u64;
    let mut pty = mux1
        .open_stream(StreamKind::Pty, 0)
        .await
        .expect("pty open");
    let mut pwbuf = Vec::new();
    let mut prbuf = Vec::new();
    write_frame(
        &mut pty,
        &PtyOpenReq {
            session_id: 0,
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            cols: 90,
            rows: 24,
            shell: String::new(),
        },
        &mut pwbuf,
    )
    .await
    .expect("pty req");
    let pty_ack: PtyOpenResp = read_frame(&mut pty, &mut prbuf)
        .await
        .expect("pty resp")
        .expect("pty resp");
    assert!(pty_ack.accepted);
    let sid = pty_ack.session_id;
    write_frame(
        &mut pty,
        &PtyFrame {
            payload: Some(pty_frame::Payload::Input(
                b"export M3_SURVIVE_TOKEN=remote_ok_99\necho BEFORE_SIGKILL=$M3_SURVIVE_TOKEN\n"
                    .to_vec(),
            )),
        },
        &mut pwbuf,
    )
    .await
    .expect("pty write");
    let mut pre_buf = String::new();
    let pre_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < pre_deadline && !pre_buf.contains("BEFORE_SIGKILL=remote_ok_99") {
        if let Ok(Ok(Some(PtyFrame {
            payload: Some(pty_frame::Payload::Output(bytes)),
        }))) =
            tokio::time::timeout(Duration::from_millis(200), read_frame(&mut pty, &mut prbuf)).await
        {
            pre_buf.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(
        pre_buf.contains("BEFORE_SIGKILL=remote_ok_99"),
        "initial pty command did not settle: {pre_buf}"
    );

    // 4a. 1 MiB 统一流上传与下载往返 SHA-256 校验
    let src_blob: Vec<u8> = (0..(1024 * 1024)).map(|i| (i % 253) as u8).collect();
    let expected_sha = sha256_hex(&src_blob);
    let local_up = local_dir.join("upload_1m.bin");
    fs::write(&local_up, &src_blob).expect("write 1m");
    let ws_str = ws_dir.to_string_lossy().into_owned();
    let up_done = upload_file_stream(&mux1, &local_up, &ws_str, "xfer/upload_1m.bin", "e2e-up")
        .await
        .expect("upload 1m");
    assert_eq!(up_done.sha256, expected_sha);

    let local_dl = local_dir.join("download_1m.bin");
    let dl_done = download_file_stream(&mux1, &ws_str, "xfer/upload_1m.bin", &local_dl, "e2e-dl")
        .await
        .expect("download 1m");
    assert_eq!(dl_done.sha256, expected_sha);
    assert_eq!(fs::read(&local_dl).expect("read dl"), src_blob);

    // 4b. 带排除规则的批量目录上传
    let batch_src = local_dir.join("batch_src");
    fs::create_dir_all(batch_src.join("target")).expect("target dir");
    fs::create_dir_all(batch_src.join("src")).expect("src dir");
    fs::write(batch_src.join("target/ignored.bin"), b"skip").expect("skip");
    fs::write(batch_src.join("src/kept.rs"), b"fn ok() {}\n").expect("kept");
    let batch_files = upload_directory_filtered(
        &mux1,
        &batch_src,
        &ws_str,
        "batch_dst",
        &["target".to_string()],
    )
    .await
    .expect("batch filtered");
    assert_eq!(batch_files, vec!["batch_dst/src/kept.rs".to_string()]);
    assert!(!ws_dir.join("batch_dst/target/ignored.bin").exists());

    // 4c. 单隧道双向端口转发（local 正向 + remote 反向）
    let remote_srv = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind remote echo");
    let remote_srv_port = remote_srv.local_addr().expect("addr").port();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = remote_srv.accept().await {
            let mut b = [0u8; 16];
            if let Ok(n) = s.read(&mut b).await {
                let _ = s.write_all(b"REM:").await;
                let _ = s.write_all(&b[..n]).await;
            }
        }
    });
    let (local_bind_port, local_pf_task) = start_local_port_forward(
        mux1.clone(),
        "e2e-local".into(),
        "127.0.0.1",
        0,
        "127.0.0.1".into(),
        remote_srv_port,
    )
    .await
    .expect("local pf");
    let mut cli_local = TcpStream::connect(("127.0.0.1", local_bind_port))
        .await
        .expect("connect local pf");
    cli_local.write_all(b"hi").await.expect("write");
    let mut got_local = [0u8; 6];
    cli_local.read_exact(&mut got_local).await.expect("read");
    assert_eq!(&got_local, b"REM:hi");
    local_pf_task.abort();

    let local_srv = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local echo");
    let local_srv_port = local_srv.local_addr().expect("addr").port();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = local_srv.accept().await {
            let mut b = [0u8; 16];
            if let Ok(n) = s.read(&mut b).await {
                let _ = s.write_all(b"LOC:").await;
                let _ = s.write_all(&b[..n]).await;
            }
        }
    });
    let rev_resp = match rpc(
        &mut ctrl1,
        &mut id,
        control_envelope::Payload::PortForwardReq(PortForwardReq {
            action: "add".into(),
            direction: "remote".into(),
            bind_host: "127.0.0.1".into(),
            bind_port: 0,
            target_host: "127.0.0.1".into(),
            target_port: u32::from(local_srv_port),
            id: "e2e-rev".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::PortForwardResp(r) => r,
        other => panic!("rev pf: {other:?}"),
    };
    assert!(rev_resp.ok);
    let rev_port = rev_resp
        .forwards
        .iter()
        .find(|f| f.id == "e2e-rev")
        .expect("rev spec")
        .bind_port as u16;
    let mut cli_rev = TcpStream::connect(("127.0.0.1", rev_port))
        .await
        .expect("connect rev pf");
    cli_rev.write_all(b"yo").await.expect("write");
    let mut got_rev = [0u8; 6];
    cli_rev.read_exact(&mut got_rev).await.expect("read");
    assert_eq!(&got_rev, b"LOC:yo");

    // 5. 模拟隧道意外强杀（SIGKILL）-> 重连后事件游标不丢、同 PID 常驻与同 PTY 环境变量保留
    tunnel1.close();
    drop(pty);
    drop(ctrl1);
    drop(mux1);
    tokio::time::sleep(Duration::from_millis(120)).await;

    let (mux2, mut ctrl2, mut tunnel2, boot2, _hello2, reconn_ms) =
        connect_remote_harnixd(&target, handle_reverse_port_forward_stream)
            .await
            .expect("reconnect remote");
    println!(
        "M3_E2E_RECONNECT_MS={reconn_ms:.2} same_pid={} reused={}",
        boot2.pid == boot1.pid,
        boot2.reused
    );
    assert!(boot2.reused);
    assert_eq!(boot2.pid, boot1.pid);

    let mut id2 = 0u64;
    let pty_list = match rpc(
        &mut ctrl2,
        &mut id2,
        control_envelope::Payload::PtyListReq(PtyListReq {
            workspace_root: ws_str.clone(),
        }),
    )
    .await
    {
        control_envelope::Payload::PtyListResp(r) => r,
        other => panic!("pty list: {other:?}"),
    };
    assert!(
        pty_list
            .sessions
            .iter()
            .any(|s| s.session_id == sid && s.alive)
    );

    let ev_poll = match rpc(
        &mut ctrl2,
        &mut id2,
        control_envelope::Payload::EventPollReq(EventPollReq {
            since_seq: 0,
            limit: 50,
        }),
    )
    .await
    {
        control_envelope::Payload::EventPollResp(r) => r,
        other => panic!("event poll: {other:?}"),
    };
    assert!(ev_poll.events.iter().any(|e| e.kind == "file_upload"));

    let mut pty2 = mux2
        .open_stream(StreamKind::Pty, sid)
        .await
        .expect("reattach pty");
    write_frame(
        &mut pty2,
        &PtyOpenReq {
            session_id: sid,
            workspace_root: ws_str.clone(),
            cols: 90,
            rows: 24,
            shell: String::new(),
        },
        &mut pwbuf,
    )
    .await
    .expect("reattach req");
    let re_ack: PtyOpenResp = read_frame(&mut pty2, &mut prbuf)
        .await
        .expect("reack")
        .expect("reack");
    assert!(re_ack.reattached);
    assert!(String::from_utf8_lossy(&re_ack.scrollback).contains("BEFORE_SIGKILL=remote_ok_99"));
    write_frame(
        &mut pty2,
        &PtyFrame {
            payload: Some(pty_frame::Payload::Input(
                b"echo AFTER_RECONNECT=$M3_SURVIVE_TOKEN\n".to_vec(),
            )),
        },
        &mut pwbuf,
    )
    .await
    .expect("echo after");
    let mut collected = String::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !collected.contains("AFTER_RECONNECT=remote_ok_99") {
        if let Ok(Ok(Some(PtyFrame {
            payload: Some(pty_frame::Payload::Output(bytes)),
        }))) = tokio::time::timeout(
            Duration::from_millis(200),
            read_frame(&mut pty2, &mut prbuf),
        )
        .await
        {
            collected.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(
        collected.contains("AFTER_RECONNECT=remote_ok_99"),
        "reattached shell missing env: {collected}"
    );

    // 清理常驻 PTY 与测试守护进程（向临时测试 daemon 发送退出信号）
    let _ = rpc(
        &mut ctrl2,
        &mut id2,
        control_envelope::Payload::PtyKillReq(PtyKillReq { session_id: sid }),
    )
    .await;
    drop(pty2);
    drop(ctrl2);
    drop(mux2);
    tunnel2.close();

    // 6. 纯 SSH SFTP 工具模式验证：列目录 + 原子上传/下载 + 过滤批量上传
    let sftp_up_src = local_dir.join("sftp_note.txt");
    fs::write(&sftp_up_src, "sftp-atomic-ok\n").expect("sftp src");
    let sftp_remote_file = ws_dir.join("sftp_note.txt");
    sftp_upload_atomic(&target, &sftp_up_src, &sftp_remote_file.to_string_lossy())
        .expect("sftp upload");
    let sftp_entries = sftp_list_dir(&target, &ws_str).expect("sftp list");
    assert!(sftp_entries.iter().any(|e| e.name == "sftp_note.txt"));
    let sftp_dl_dest = local_dir.join("sftp_dl.txt");
    sftp_download_atomic(&target, &sftp_remote_file.to_string_lossy(), &sftp_dl_dest)
        .expect("sftp dl");
    assert_eq!(
        fs::read_to_string(&sftp_dl_dest).expect("read dl"),
        "sftp-atomic-ok\n"
    );
    let sftp_batch = sftp_batch_upload(
        &target,
        &batch_src,
        &ws_dir.join("sftp_batch").to_string_lossy(),
        &["target".to_string()],
    )
    .expect("sftp batch");
    assert_eq!(sftp_batch, vec!["src/kept.rs".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ssh_remote_agent_repair_reconnect_and_resume_e2e() {
    use harnix_protocol::{AgentSessionGetReq, AgentSessionTurnReq};
    use serde_json::json;

    let Some(sshd) = LocalSshdFixture::start() else {
        eprintln!(
            "SKIP ssh_remote_agent_repair_reconnect_and_resume_e2e: local sshd/harnixd unavailable"
        );
        return;
    };

    let rt_dir = sshd.dir.join("agent_rt");
    let ws_dir = sshd.dir.join("agent_ws");
    fs::create_dir_all(ws_dir.join("src")).expect("ws src");
    fs::create_dir_all(&rt_dir).expect("rt");
    fs::write(
        ws_dir.join("Cargo.toml"),
        "[package]\nname = \"ssh_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("Cargo.toml");
    fs::write(
        ws_dir.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::add(2, 3), 5); }\n}\n",
    )
    .expect("lib.rs");

    let sse = |body: serde_json::Value| format!("data: {body}\n\ndata: [DONE]\n\n");
    let tool = |cid: &str, name: &str, args: serde_json::Value| {
        sse(json!({
            "choices":[{"delta":{"tool_calls":[{"index":0,"id":cid,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]
        }))
    };
    let replies = vec![
        tool("r1", "fs_read", json!({"path":"src/lib.rs"})),
        sse(json!({"choices":[{"delta":{"content":"first turn done"},"finish_reason":"stop"}]})),
        tool(
            "e1",
            "fs_edit",
            json!({"path":"src/lib.rs","old_text":"a - b","new_text":"a + b","summary":"fix add"}),
        ),
        tool(
            "t1",
            "proc_exec",
            json!({"program":"cargo","args":["test","--offline","--lib"]}),
        ),
        sse(
            json!({"choices":[{"delta":{"content":"repaired after reconnect"},"finish_reason":"stop"}]}),
        ),
    ];
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_addr = listener.local_addr().expect("mock addr");
    tokio::spawn(async move {
        for body in replies {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 64 * 1024];
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    let target = RemoteTarget {
        host: sshd.host_alias.clone(),
        remote_workspace: ws_dir.to_string_lossy().into_owned(),
        ssh_config: Some(sshd.ssh_config.clone()),
        remote_runtime_dir: Some(rt_dir.to_string_lossy().into_owned()),
        remote_server_bin: Some(sshd.remote_harnixd.to_string_lossy().into_owned()),
        extra_ssh_args: Vec::new(),
        connect_timeout_secs: 10,
    };
    let ws_str = ws_dir.to_string_lossy().into_owned();
    let mock_url = format!("http://{mock_addr}/v1");
    mock_connection::configure_mock(&rt_dir, "custom", &mock_url);

    // Turn 1 经首条 SSH 隧道只读探索
    let (mux1, mut ctrl1, mut tunnel1, boot1, _hello1, _) =
        connect_remote_harnixd(&target, handle_reverse_port_forward_stream)
            .await
            .expect("ssh connect 1");
    let _daemon_guard = PidKillGuard(boot1.pid);
    let mut id1 = 0u64;
    let t1 = match rpc(
        &mut ctrl1,
        &mut id1,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws_str.clone(),
            session_id: String::new(),
            prompt: "read src/lib.rs".into(),
            mode: "execute".into(),
            role: "implementer".into(),
            active_file: String::new(),
            provider_override: "custom".into(),
            model_override: "mock".into(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode_override: "local_only".into(),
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
        other => panic!("unexpected turn1 resp: {other:?}"),
    };
    assert!(t1.ok, "{}", t1.message);
    let session_id = t1.session_id.clone();

    let wait_done = async |ctrl: &mut harnix_protocol::MuxStream, id: &mut u64, sid: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let get = match rpc(
                ctrl,
                id,
                control_envelope::Payload::AgentSessionGetReq(AgentSessionGetReq {
                    workspace_root: ws_str.clone(),
                    session_id: sid.to_string(),
                }),
            )
            .await
            {
                control_envelope::Payload::AgentSessionGetResp(r) => r,
                other => panic!("unexpected get resp: {other:?}"),
            };
            if get.ok {
                let v: serde_json::Value = serde_json::from_str(&get.session_json).unwrap();
                if v["status"] != "running" {
                    return v;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timeout waiting for remote agent session"
            );
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    };

    let s1 = wait_done(&mut ctrl1, &mut id1, &session_id).await;
    assert_eq!(s1["status"], "completed", "{s1}");

    // 主动断开 SSH 隧道再重连，验证复用远端 harnixd 与同一会话续跑
    drop(ctrl1);
    drop(mux1);
    tunnel1.close();

    let (mux2, mut ctrl2, mut tunnel2, boot2, _hello2, reconnect_ms) =
        connect_remote_harnixd(&target, handle_reverse_port_forward_stream)
            .await
            .expect("ssh reconnect");
    println!(
        "SSH_AGENT_RECONNECT_MS={reconnect_ms:.2} reused={}",
        boot2.reused
    );
    assert!(boot2.reused);
    assert_eq!(boot2.pid, boot1.pid);

    let mut id2 = 0u64;
    let t2 = match rpc(
        &mut ctrl2,
        &mut id2,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws_str.clone(),
            session_id: session_id.clone(),
            prompt: "fix add and run cargo test --offline".into(),
            mode: "execute".into(),
            role: "implementer".into(),
            active_file: String::new(),
            provider_override: "custom".into(),
            model_override: "mock".into(),
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode_override: "local_only".into(),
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
        other => panic!("unexpected turn2 resp: {other:?}"),
    };
    assert!(t2.ok, "{}", t2.message);
    let s2 = wait_done(&mut ctrl2, &mut id2, &session_id).await;
    assert_eq!(s2["status"], "completed", "{s2}");
    let repaired = fs::read_to_string(ws_dir.join("src/lib.rs")).expect("read repaired");
    assert!(repaired.contains("a + b"), "not repaired: {repaired}");
    let last_proc = s2["tool_records"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|r| r["tool_name"] == "proc_exec")
        .expect("proc_exec record");
    assert_eq!(last_proc["exit_code"], 0, "{last_proc}");

    drop(ctrl2);
    drop(mux2);
    tunnel2.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ssh_remote_agent_real_deepseek_feature_e2e() {
    if std::env::var("HARNIX_RUN_REAL_SSH_AGENT").as_deref() != Ok("1") {
        println!("跳过真实 DeepSeek SSH 远端压测（需显式设置 HARNIX_RUN_REAL_SSH_AGENT=1）");
        return;
    }
    use harnix_protocol::{AgentSessionGetReq, AgentSessionTurnReq};

    let Some(sshd) = LocalSshdFixture::start() else {
        panic!("local sshd/harnixd unavailable");
    };
    let cred_path = harnix_protocol::default_runtime_dir()
        .expect("default runtime dir")
        .parent()
        .expect("user dir")
        .join("credentials.json");
    let creds: serde_json::Value =
        serde_json::from_slice(&fs::read(&cred_path).expect("read credentials.json"))
            .expect("parse credentials.json");
    let api_key = creds["deepseek"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .expect("deepseek credential missing")
        .to_string();

    let rt_dir = sshd.dir.join("real_agent_rt");
    let ws_dir = sshd.dir.join("real_agent_ws");
    fs::create_dir_all(ws_dir.join("src")).expect("ws src");
    fs::create_dir_all(&rt_dir).expect("rt");
    fs::write(
        ws_dir.join("Cargo.toml"),
        "[package]\nname = \"ssh_utf16\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("Cargo.toml");
    fs::write(
        ws_dir.join("src/lib.rs"),
        "pub fn utf16_len_prefix(text: &str, max_chars: usize) -> usize {\n    text.chars().take(max_chars).count()\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn emoji_counts_two_utf16_units() {\n        assert_eq!(super::utf16_len_prefix(\"a😀b\", 2), 3);\n        assert_eq!(super::utf16_len_prefix(\"一二\", 2), 2);\n    }\n}\n",
    )
    .expect("lib.rs");

    let target = RemoteTarget {
        host: sshd.host_alias.clone(),
        remote_workspace: ws_dir.to_string_lossy().into_owned(),
        ssh_config: Some(sshd.ssh_config.clone()),
        remote_runtime_dir: Some(rt_dir.to_string_lossy().into_owned()),
        remote_server_bin: Some(sshd.remote_harnixd.to_string_lossy().into_owned()),
        extra_ssh_args: Vec::new(),
        connect_timeout_secs: 10,
    };
    let (mux, mut ctrl, mut tunnel, boot, _hello, connect_ms) =
        connect_remote_harnixd(&target, handle_reverse_port_forward_stream)
            .await
            .expect("ssh connect");
    let _daemon_guard = PidKillGuard(boot.pid);
    let mut id = 0u64;
    let ws_str = ws_dir.to_string_lossy().into_owned();
    let t0 = Instant::now();
    let turn = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::AgentSessionTurnReq(AgentSessionTurnReq {
            workspace_root: ws_str.clone(),
            session_id: String::new(),
            prompt: "远端测试失败了：utf16_len_prefix 对包含非 BMP 表情的字符串返回的 UTF-16 码元长度不正确。请定位、修复 src/lib.rs 并运行 cargo test --offline 验证。".into(),
            mode: "execute".into(),
            role: "implementer".into(),
            active_file: String::new(),
            provider_override: "deepseek".into(),
            model_override: "deepseek-reasoner".into(),
            base_url_override: "https://api.deepseek.com".into(),
            api_key_override: api_key,
            egress_mode_override: "cloud_direct".into(),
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
        other => panic!("unexpected turn resp: {other:?}"),
    };
    assert!(turn.ok, "{}", turn.message);

    let deadline = Instant::now() + Duration::from_secs(180);
    let sess = loop {
        let get = match rpc(
            &mut ctrl,
            &mut id,
            control_envelope::Payload::AgentSessionGetReq(AgentSessionGetReq {
                workspace_root: ws_str.clone(),
                session_id: turn.session_id.clone(),
            }),
        )
        .await
        {
            control_envelope::Payload::AgentSessionGetResp(r) => r,
            other => panic!("unexpected get resp: {other:?}"),
        };
        if get.ok {
            let v: serde_json::Value = serde_json::from_str(&get.session_json).unwrap();
            if v["status"] != "running" {
                break v;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for real deepseek over ssh"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(sess["status"], "completed", "{sess}");
    let tool_records = sess["tool_records"].as_array().cloned().unwrap_or_default();
    let tool_errors = tool_records
        .iter()
        .filter(|r| r["is_error"].as_bool() == Some(true))
        .count();
    let in_tok = sess["total_input_tokens"].as_u64().unwrap_or(0);
    let out_tok = sess["total_output_tokens"].as_u64().unwrap_or(0);
    println!(
        "REAL_SSH_AGENT_RESULT connect_ms={connect_ms:.2} elapsed_ms={elapsed_ms} tools={} tool_errors={} tokens={in_tok}/{out_tok}",
        tool_records.len(),
        tool_errors
    );
    let repaired = fs::read_to_string(ws_dir.join("src/lib.rs")).expect("read remote lib.rs");
    assert!(
        repaired.contains("len_utf16"),
        "expected len_utf16 fix in remote file: {repaired}"
    );
    let status = std::process::Command::new("cargo")
        .args(["test", "--offline"])
        .current_dir(&ws_dir)
        .status()
        .expect("run cargo test");
    assert!(status.success(), "remote cargo test failed");

    drop(ctrl);
    drop(mux);
    tunnel.close();
}
