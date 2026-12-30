//! P4 L3 双协议独立进程监管、熔断脱敏与第一方 SVN 插件完整验收测试。

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_plugin::l3::L3Protocol;
use harnixd::plugins::process::{
    CrashAction, CrashSupervisorState, L3ProcessClient, RedactedLogRing, STDERR_RING_LIMIT_BYTES,
};
use harnixd::plugins::sandbox::PluginSandboxPolicy;
use harnixd::plugins::svn::{
    MockSvnBackend, SvnBackend, SvnDiffLineKind, SvnError, SvnService, SystemSvnBackend,
};
use serde_json::json;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("harnix-{prefix}-{id}-{ts}"));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn l3_dual_protocols_share_handshake_cancel_chunk_crash_and_no_replay_suite() {
    let bin = env!("CARGO_BIN_EXE_harnix-svn-plugin");
    // 预热 macOS 对新编译 Mach-O 二进制的首次安全扫描，再测量协议冷启动+握手耗时
    let _ = std::process::Command::new(bin)
        .args(["--protocol", "invalid"])
        .output();
    let ws = TempDir::new("p4-ws");

    for proto in [
        L3Protocol::ProtobufV1,
        L3Protocol::JsonRpc20ContentLength,
        L3Protocol::JsonRpc20Ndjson,
    ] {
        let args = vec![
            "--protocol".to_owned(),
            proto.as_str().to_owned(),
            "--mock".to_owned(),
        ];

        // 1. 冷启动与握手 < 500ms
        let mut client = L3ProcessClient::spawn_unsandboxed_for_test(
            bin,
            &args,
            proto,
            &ws.0.to_string_lossy(),
            "harnix.svn",
            1,
            Duration::from_secs(3),
        )
        .unwrap();
        println!(
            "L3 {:?} cold start + handshake: {:.2}ms",
            proto,
            client.cold_start_ms()
        );
        assert!(
            client.cold_start_ms() < 500.0,
            "{proto:?} cold start {:.2}ms >= 500ms",
            client.cold_start_ms()
        );
        let inst_v1 = client.instance_id().to_owned();

        // 2. 健康探活
        client.health_ping(Duration::from_secs(2)).unwrap();

        // 3. status / diff(分块) / log / commit 链路
        let status = client.call("svn.status", "{}", 2000, false, None).unwrap();
        assert!(status.result_json.contains("src/lib.rs"));

        let diff = client.call("svn.diff", "{}", 2000, false, None).unwrap();
        let diff_raw = String::from_utf8(diff.chunks).unwrap();
        assert!(diff_raw.contains("Index: src/lib.rs"));
        assert!(diff_raw.contains("+    println!(\"new\");"));
        assert!(diff_raw.contains("-    println!(\"old\");"));

        let log = client.call("svn.log", "{}", 2000, false, None).unwrap();
        assert!(log.result_json.contains("fix & improve"));

        let commit = client
            .call(
                "svn.commit",
                r#"{"message":"init","paths":["src/lib.rs"]}"#,
                2000,
                true,
                None,
            )
            .unwrap();
        assert!(commit.result_json.contains("verified_status"));

        // 4. 错误结构化返回（merge 首版不支持）
        let merge_err = client
            .call("svn.merge", "{}", 2000, false, None)
            .unwrap_err();
        assert_eq!(merge_err.code, "SVN_UNSUPPORTED");

        // 5. 在途取消
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            cancel_trigger.store(true, Ordering::Release);
        });
        let slow_err = client
            .call("test.slow", "{}", 3000, false, Some(&cancel))
            .unwrap_err();
        assert_eq!(slow_err.code, "CANCELLED");

        // 6. 有副作用请求崩溃 -> RESULT_UNKNOWN 且禁止自动重放；stderr 自动脱敏
        let crash_err = client
            .call("test.commit_crash", "{}", 2000, true, None)
            .unwrap_err();
        assert_eq!(crash_err.code, "RESULT_UNKNOWN");
        client.shutdown();
        let stderr = client.recent_stderr();
        assert!(
            stderr.contains("[REDACTED]"),
            "expected redaction: {stderr}"
        );
        assert!(!stderr.contains("super-secret-token"));
        assert!(!stderr.contains("my-pass-123"));

        // 7. 重启分配新实例 ID 与递增 generation
        let mut client_v2 = L3ProcessClient::spawn_unsandboxed_for_test(
            bin,
            &args,
            proto,
            &ws.0.to_string_lossy(),
            "harnix.svn",
            2,
            Duration::from_secs(3),
        )
        .unwrap();
        assert_ne!(client_v2.instance_id(), inst_v1);
        assert_eq!(client_v2.generation(), 2);
        client_v2.health_ping(Duration::from_secs(2)).unwrap();
        client_v2.shutdown();
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn l3_svn_plugin_starts_inside_plugin_sandbox() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_harnix-svn-plugin"));
    let package = TempDir::new("p4-package");
    let copy = package.0.join(bin.file_name().unwrap());
    fs::copy(bin, &copy).unwrap();
    let bin = copy;
    let private_dir = TempDir::new("p4-sb-priv");
    let ws = TempDir::new("p4-sb-ws");
    let home = TempDir::new("p4-sb-home");
    let policy =
        PluginSandboxPolicy::for_plugin(package.0.clone(), private_dir.0.clone(), &ws.0, &home.0);
    let args = vec!["--protocol".into(), "protobuf-v1".into(), "--mock".into()];
    let mut client = L3ProcessClient::spawn_sandboxed(
        &bin.to_string_lossy(),
        &args,
        &policy,
        L3Protocol::ProtobufV1,
        &ws.0.to_string_lossy(),
        "harnix.svn",
        1,
        Duration::from_secs(3),
    )
    .unwrap();
    let pong = client.health_ping(Duration::from_secs(2)).unwrap();
    assert!(pong > 0);
    let st = client.call("svn.status", "{}", 2000, false, None).unwrap();
    assert!(st.result_json.contains("src/lib.rs"));
    client.shutdown();
}

#[test]
fn supervisor_backoff_circuit_breaker_and_4k_log_ring() {
    let mut sup = CrashSupervisorState::new(1);
    let t0 = Instant::now();
    assert_eq!(
        sup.record_crash(t0),
        CrashAction::RestartAfter(Duration::from_secs(1))
    );
    assert_eq!(
        sup.record_crash(t0 + Duration::from_secs(5)),
        CrashAction::RestartAfter(Duration::from_secs(3))
    );
    assert_eq!(
        sup.record_crash(t0 + Duration::from_secs(10)),
        CrashAction::TripCircuitBreaker
    );
    assert!(sup.is_faulted());

    let mut ring = RedactedLogRing::default();
    for i in 0..200 {
        ring.push_line(&format!("line-{i} token=secret-{i} Bearer tok-{i}"));
    }
    assert!(ring.len() <= STDERR_RING_LIMIT_BYTES);
    let txt = ring.contents();
    assert!(txt.contains("[REDACTED]"));
    assert!(!txt.contains("secret-199"));
    assert!(!txt.contains("tok-199"));
}

#[test]
fn svn_service_covers_all_13_fr_d6_commands_and_error_guards() {
    let ws = TempDir::new("p4-svn-mock");
    let svc = SvnService::new(MockSvnBackend::default());

    assert_eq!(svc.probe().unwrap().binary, "mock-svn");
    assert_eq!(svc.status(&ws.0, None).unwrap()[0].item, "modified");
    assert_eq!(svc.info(&ws.0, None).unwrap().revision, "42");
    assert_eq!(
        svc.log(&ws.0, None, Some(10)).unwrap()[0].msg,
        "fix & improve"
    );
    assert_eq!(svc.ls(&ws.0, None).unwrap()[0].name, "README.md");
    assert_eq!(
        svc.diff_summarize(&ws.0, None).unwrap()[0].path,
        "src/lib.rs"
    );

    let (_raw, files) = svc.diff(&ws.0, None).unwrap();
    assert_eq!(files.len(), 2);
    assert!(
        files[0]
            .lines
            .iter()
            .any(|l| l.kind == SvnDiffLineKind::Added)
    );
    assert!(
        files[0]
            .lines
            .iter()
            .any(|l| l.kind == SvnDiffLineKind::Removed)
    );
    assert!(!files[0].property_changes.is_empty());
    assert!(files[1].is_binary);

    // 全部 8 个写操作均核对退出码并回查 status
    assert!(
        svc.checkout(&ws.0, "https://svn.example.com/repo", None)
            .unwrap()
            .verified_status
            .len()
            == 1
    );
    assert!(svc.update(&ws.0, &[]).unwrap().verified_status.len() == 1);
    assert!(
        svc.commit(&ws.0, "msg", &["src/lib.rs".into()])
            .unwrap()
            .verified_status
            .len()
            == 1
    );
    assert!(
        svc.revert(&ws.0, &["src/lib.rs".into()])
            .unwrap()
            .verified_status
            .len()
            == 1
    );
    assert!(
        svc.resolve(&ws.0, "working", &["src/lib.rs".into()])
            .unwrap()
            .verified_status
            .len()
            == 1
    );
    assert!(
        svc.add(&ws.0, &["new.rs".into()])
            .unwrap()
            .verified_status
            .len()
            == 1
    );
    assert!(
        svc.delete(&ws.0, &["old.rs".into()])
            .unwrap()
            .verified_status
            .len()
            == 1
    );
    assert!(svc.mv(&ws.0, "a.rs", "b.rs").unwrap().verified_status.len() == 1);

    // merge / externals 明确拒绝
    assert!(matches!(
        svc.dispatch(&ws.0, "svn.merge", &json!({})),
        Err(SvnError::UnsupportedInV2FirstRelease(_))
    ));
    assert!(matches!(
        svc.dispatch(&ws.0, "svn.externals", &json!({})),
        Err(SvnError::UnsupportedInV2FirstRelease(_))
    ));

    // 损坏 XML 明确报错，禁止猜测本地化提示
    let bad_xml = SvnService::new(MockSvnBackend {
        corrupt_status_xml: true,
        ..Default::default()
    });
    assert!(matches!(
        bad_xml.status(&ws.0, None),
        Err(SvnError::XmlParse(_))
    ));

    // 断连写操作返回 OutcomeUnknown
    let net_down = SvnService::new(MockSvnBackend {
        fail_next_write_unknown: true,
        ..Default::default()
    });
    assert!(matches!(
        net_down.commit(&ws.0, "msg", &[]),
        Err(SvnError::OutcomeUnknown(_))
    ));

    // 缺失 svn 二进制时返回分平台安装引导
    let missing = SystemSvnBackend::new(Some(PathBuf::from("/nonexistent/harnix-svn-missing")));
    let err = missing.probe().unwrap_err();
    assert!(matches!(err, SvnError::BinaryMissing(_)));
    let msg = err.to_string();
    assert!(msg.contains("brew install subversion"));
    assert!(msg.contains("apt install subversion"));
    assert!(msg.contains("winget install"));
}

#[test]
fn svn_xml_accepts_wrapped_attributes_and_rejects_malformed_documents() {
    use harnixd::plugins::svn::{parse_log_xml, parse_status_xml};
    let status = parse_status_xml("<status><target path='.'><entry\n path='file&#x20;name'><wc-status\n item='added' props='none'/></entry></target></status>").unwrap();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].path, "file name");
    assert!(parse_status_xml("<status><target></status>").is_err());
    assert!(parse_log_xml("<log><logentry revision='1'><msg>x</logentry></log>").is_err());
}

#[test]
fn svn_invalid_paths_cannot_become_whole_workspace_changes() {
    let ws = TempDir::new("scope");
    let svc = SvnService::new(MockSvnBackend::default());
    for target in [json!("../other"), json!(false), json!("/tmp/other")] {
        assert!(
            matches!(
                svc.dispatch(&ws.0, "svn.diff", &json!({"target":target})),
                Err(SvnError::InvalidArgument(_))
            ),
            "{target}"
        );
    }
    assert!(matches!(
        svc.dispatch(
            &ws.0,
            "svn.checkout",
            &json!({"url":"https://svn.example.com/repo","dir":false})
        ),
        Err(SvnError::InvalidArgument(_))
    ));
    for paths in [
        json!("a.rs"),
        json!([false]),
        json!(["a.rs", null]),
        json!(["../other"]),
        json!(["/tmp/other"]),
        json!([""]),
    ] {
        assert!(
            matches!(
                svc.dispatch(
                    &ws.0,
                    "svn.commit",
                    &json!({"message":"change","paths":paths})
                ),
                Err(SvnError::InvalidArgument(_))
            ),
            "{paths}"
        );
    }
}

#[test]
fn svn_unverified_write_reports_unknown_outcome() {
    let svc = SvnService::new(MockSvnBackend {
        corrupt_status_xml: true,
        ..Default::default()
    });
    let ws = TempDir::new("postcheck");
    assert!(matches!(
        svc.commit(&ws.0, "msg", &[]),
        Err(SvnError::OutcomeUnknown(_))
    ));
}

#[cfg(unix)]
#[test]
fn svn_drains_both_pipes_while_command_runs() {
    use std::os::unix::fs::PermissionsExt;
    let ws = TempDir::new("pipes");
    let bin = ws.0.join("svn");
    fs::write(
        &bin,
        "#!/bin/sh\nhead -c 524288 /dev/zero\nhead -c 524288 /dev/zero >&2\n",
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let out = SystemSvnBackend::new(Some(bin))
        .exec(&ws.0, &[], Duration::from_secs(10))
        .unwrap();
    assert_eq!((out.stdout.len(), out.stderr.len()), (524288, 524288));
}

#[test]
fn l3_cancellation_before_dispatch_never_executes_request() {
    let mut client = L3ProcessClient::spawn_unsandboxed_for_test(
        env!("CARGO_BIN_EXE_harnix-svn-plugin"),
        &["--mock".into()],
        L3Protocol::ProtobufV1,
        "test",
        "harnix.svn",
        1,
        Duration::from_secs(3),
    )
    .unwrap();
    let error = client
        .call(
            "test.commit_crash",
            "{}",
            1000,
            true,
            Some(&AtomicBool::new(true)),
        )
        .unwrap_err();
    assert_eq!(error.code, "CANCELLED");
    client.health_ping(Duration::from_secs(1)).unwrap();
}

#[test]
fn svn_hunk_lines_that_look_like_headers_are_kept() {
    let files = harnixd::plugins::svn::parse_unified_diff(
        "Index: a\n--- a\n+++ a\n@@ -2 +2 @@\n--- old\n+++ new\n",
    );
    assert_eq!(files[0].lines.len(), 2);
    assert_eq!(files[0].lines[1].text, "++ new");
}

#[cfg(unix)]
#[test]
fn l3_rejects_incompatible_handshake_and_out_of_order_chunks() {
    let start = |version: u32| {
        let handshake = json!({"jsonrpc":"2.0","method":"harnix/handshake_resp","params":{
            "accepted":true,"protocol_version":version,"api_version":"1.0.0","interfaces":["svn"],"max_message_bytes":4096,"error":""
        }});
        let script = format!(
            r#"read hello
echo '{handshake}'
read request
id=$(echo "$request" | sed -E 's/.*"id":([0-9]+).*/\1/')
echo '{{"jsonrpc":"2.0","method":"harnix/chunk","params":{{"request_id":'$id',"seq":1,"is_last":true,"payload_hex":"aa"}}}}'
echo '{{"jsonrpc":"2.0","id":'$id',"result":{{"result_json":"{{}}"}}}}'
"#
        );
        L3ProcessClient::spawn_unsandboxed_for_test(
            "/bin/sh",
            &["-c".into(), script],
            L3Protocol::JsonRpc20Ndjson,
            "ws",
            "harnix.svn",
            1,
            Duration::from_secs(2),
        )
    };
    assert!(start(99).is_err());
    let mut client = start(1).unwrap();
    let error = client
        .call("svn.diff", "{}", 1000, false, None)
        .unwrap_err();
    assert_eq!(error.code, "L3_INVALID_CHUNK");
}

#[test]
fn svn_process_honors_handshake_frame_limit() {
    use harnix_plugin::l3::{
        L3_PROTOCOL_VERSION, L3HandshakeReq, L3Message, encode_frame, try_decode_frame,
    };
    use std::io::Write;
    use std::process::{Command, Stdio};
    let ws = TempDir::new("frames");
    let proto = L3Protocol::JsonRpc20Ndjson;
    let hello = L3Message::HandshakeReq(L3HandshakeReq {
        protocol_version: L3_PROTOCOL_VERSION,
        host_api_version: "1.0.0".into(),
        workspace_id: ws.0.to_string_lossy().into(),
        plugin_id: "harnix.svn".into(),
        instance_id: "test".into(),
        generation: 1,
        max_message_bytes: 1024,
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnix-svn-plugin"))
        .args(["--protocol", proto.as_str(), "--mock"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&encode_frame(proto, &hello, 1024).unwrap())
        .unwrap();
    let mut response = child.wait_with_output().unwrap().stdout;
    let Some(L3Message::HandshakeResp(resp)) =
        try_decode_frame(proto, &mut response, 1024).unwrap()
    else {
        panic!("缺少握手响应");
    };
    assert!(resp.accepted);
    assert_eq!(resp.max_message_bytes, 1024);
}

#[cfg(unix)]
#[test]
fn l3_unix_socket_transport_handshake_chunk_and_call() {
    use harnix_plugin::l3::{
        L3_PROTOCOL_VERSION, L3Chunk, L3HandshakeResp, L3Message, L3Response, MAX_L3_MESSAGE_BYTES,
        encode_frame, try_decode_frame,
    };
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    let dir = TempDir::new("p4-uds");
    let sock_path = dir.0.join("l3.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let proto = L3Protocol::ProtobufV1;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut hs_done = false;
        loop {
            let n = match stream.read(&mut tmp) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&tmp[..n]);
            while let Some(msg) = try_decode_frame(proto, &mut buf, MAX_L3_MESSAGE_BYTES).unwrap() {
                if !hs_done {
                    if let L3Message::HandshakeReq(_) = msg {
                        hs_done = true;
                        let resp = L3Message::HandshakeResp(L3HandshakeResp {
                            accepted: true,
                            protocol_version: L3_PROTOCOL_VERSION,
                            api_version: "1.0.0".into(),
                            interfaces: vec!["echo".into()],
                            max_message_bytes: MAX_L3_MESSAGE_BYTES as u32,
                            error: String::new(),
                        });
                        stream
                            .write_all(&encode_frame(proto, &resp, MAX_L3_MESSAGE_BYTES).unwrap())
                            .unwrap();
                    }
                    continue;
                }
                match msg {
                    L3Message::HealthPing(seq) => {
                        stream
                            .write_all(
                                &encode_frame(
                                    proto,
                                    &L3Message::HealthPong(seq),
                                    MAX_L3_MESSAGE_BYTES,
                                )
                                .unwrap(),
                            )
                            .unwrap();
                    }
                    L3Message::Request(req) => {
                        let chunk = L3Message::Chunk(L3Chunk {
                            request_id: req.id,
                            seq: 0,
                            is_last: true,
                            payload: b"hello-uds".to_vec(),
                        });
                        stream
                            .write_all(&encode_frame(proto, &chunk, MAX_L3_MESSAGE_BYTES).unwrap())
                            .unwrap();
                        let resp = L3Message::Response(L3Response {
                            id: req.id,
                            ok: true,
                            result_json: r#"{"via":"unix"}"#.into(),
                            error_code: String::new(),
                            error_message: String::new(),
                        });
                        stream
                            .write_all(&encode_frame(proto, &resp, MAX_L3_MESSAGE_BYTES).unwrap())
                            .unwrap();
                    }
                    _ => {}
                }
            }
        }
    });

    let mut client = L3ProcessClient::connect_unix_socket(
        &sock_path,
        L3Protocol::ProtobufV1,
        "ws",
        "acme.uds",
        1,
        Duration::from_secs(3),
    )
    .unwrap();
    assert!(client.health_ping(Duration::from_secs(2)).unwrap() > 0);
    let res = client.call("echo.test", "{}", 2000, false, None).unwrap();
    assert_eq!(res.result_json, r#"{"via":"unix"}"#);
    assert_eq!(res.chunks, b"hello-uds");
    client.shutdown();
    server.join().unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn l3_supervisor_lifecycle_probe_and_circuit_breaker() {
    use harnixd::plugins::process::L3Supervisor;

    let bin = PathBuf::from(env!("CARGO_BIN_EXE_harnix-svn-plugin"));
    let package = TempDir::new("p4-sup-pkg");
    let copy = package.0.join(bin.file_name().unwrap());
    fs::copy(bin, &copy).unwrap();
    let priv_dir = TempDir::new("p4-sup-priv");
    let ws = TempDir::new("p4-sup-ws");
    let home = TempDir::new("p4-sup-home");
    let policy =
        PluginSandboxPolicy::for_plugin(package.0.clone(), priv_dir.0.clone(), &ws.0, &home.0);
    let args = vec!["--protocol".into(), "protobuf-v1".into(), "--mock".into()];

    let sup = L3Supervisor::new();
    let start = |generation| {
        sup.ensure_running_sandboxed(
            &ws.0,
            "harnix.svn",
            &copy.to_string_lossy(),
            &args,
            &policy,
            L3Protocol::ProtobufV1,
            generation,
            Duration::from_secs(3),
        )
    };
    let id1 = std::thread::scope(|scope| {
        let pending = scope.spawn(|| start(1).unwrap());
        let id = start(1).unwrap();
        assert_eq!(id, pending.join().unwrap());
        id
    });
    assert!(!id1.is_empty());
    let st = sup.status(&ws.0, "harnix.svn");
    assert!(st.running && !st.faulted && st.restart_count == 0);
    let id2 = start(2).unwrap();
    assert_ne!(id1, id2);
    assert_eq!(start(1).unwrap_err().code, "PLUGIN_STALE");
    assert_eq!(id2, start(2).unwrap());

    // 触发 15s 探活
    let probed = sup.probe_all(std::time::Instant::now() + Duration::from_secs(16));
    assert_eq!(probed, 1);

    // 崩溃后保留脱敏日志并进入退避
    let err = sup
        .call_plugin(
            &ws.0,
            "harnix.svn",
            "test.commit_crash",
            "{}",
            2000,
            true,
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, "RESULT_UNKNOWN");
    let st2 = sup.status(&ws.0, "harnix.svn");
    assert!(!st2.running);
    assert!(st2.redacted_log.contains("[REDACTED]"));
    assert!(!st2.redacted_log.contains("super-secret-token"));
    let backoff_err = sup
        .ensure_running_sandboxed(
            &ws.0,
            "harnix.svn",
            &copy.to_string_lossy(),
            &args,
            &policy,
            L3Protocol::ProtobufV1,
            2,
            Duration::from_secs(3),
        )
        .unwrap_err();
    assert_eq!(backoff_err.code, "L3_BACKOFF");
    sup.shutdown_all();
    assert_eq!(start(3).unwrap_err().code, "PLUGIN_STALE");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn first_party_vcs_sandbox_allows_workspace_and_cli_while_blocking_network_and_secrets() {
    let package = TempDir::new("p4-vcs-pkg");
    let priv_dir = TempDir::new("p4-vcs-priv");
    let ws = TempDir::new("p4-vcs-ws");
    let home = TempDir::new("p4-vcs-home");
    let policy = PluginSandboxPolicy::for_first_party_vcs(
        package.0.clone(),
        priv_dir.0.clone(),
        &ws.0,
        &home.0,
    );
    let out = harnixd::plugins::sandbox::PluginSandbox::run(
        &policy,
        "/bin/sh",
        &[
            "-c".into(),
            format!(
                "echo ok > '{}' && cat '{}'",
                ws.0.join("wc.txt").display(),
                ws.0.join("wc.txt").display()
            ),
        ],
        &[],
        None,
    )
    .unwrap();
    assert_eq!(out.exit_code, Some(0), "stderr={}", out.stderr);
    assert_eq!(out.stdout.trim(), "ok");

    // 验证网络仍被拒绝
    let net = harnixd::plugins::sandbox::PluginSandbox::run(
        &policy,
        "/bin/sh",
        &[
            "-c".into(),
            "python3 -c 'import socket; socket.socket().connect((\"127.0.0.1\", 1))'".into(),
        ],
        &[],
        None,
    )
    .unwrap();
    assert_ne!(net.exit_code, Some(0));
}

#[cfg(unix)]
#[test]
fn svn_in_flight_cancel_kills_running_process() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("p4-svn-cancel");
    let ws = TempDir::new("p4-svn-cancel-ws");
    let fake_svn = dir.0.join("fake-svn");
    fs::write(&fake_svn, "#!/bin/sh\nsleep 10\necho should-not-finish\n").unwrap();
    fs::set_permissions(&fake_svn, fs::Permissions::from_mode(0o700)).unwrap();

    let mut client = L3ProcessClient::spawn_unsandboxed_for_test(
        env!("CARGO_BIN_EXE_harnix-svn-plugin"),
        &[
            "--protocol".into(),
            "protobuf-v1".into(),
            "--svn-bin".into(),
            fake_svn.to_string_lossy().into_owned(),
        ],
        L3Protocol::ProtobufV1,
        &ws.0.to_string_lossy(),
        "harnix.svn",
        1,
        Duration::from_secs(3),
    )
    .unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        cancel_bg.store(true, Ordering::Release);
    });
    let t0 = std::time::Instant::now();
    let err = client
        .call("svn.status", "{}", 5000, false, Some(&cancel))
        .unwrap_err();
    assert_eq!(err.code, "RESULT_UNKNOWN");
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "expected fast cancel, took {:?}",
        t0.elapsed()
    );
    client.shutdown();
}

#[test]
fn for_first_party_vcs_rejects_workspace_overlapping_protected_paths() {
    let package = TempDir::new("p4-vcs-ov-pkg");
    let priv_dir = TempDir::new("p4-vcs-ov-priv");
    let ws = TempDir::new("p4-vcs-ov-ws");
    let home = TempDir::new("p4-vcs-ov-home");
    let mut policy = PluginSandboxPolicy::for_first_party_vcs(
        package.0.clone(),
        priv_dir.0.clone(),
        &ws.0,
        &home.0,
    );
    policy.deny_read_paths.push(ws.0.clone());
    assert_eq!(
        harnixd::plugins::sandbox::PluginSandbox::check_isolation(&policy, false)
            .unwrap_err()
            .code,
        "INVALID_SANDBOX_POLICY"
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn l3_supervisor_status_does_not_block_during_inflight_call() {
    use harnixd::plugins::process::L3Supervisor;

    let bin = PathBuf::from(env!("CARGO_BIN_EXE_harnix-svn-plugin"));
    let package = TempDir::new("p4-lock-pkg");
    let copy = package.0.join(bin.file_name().unwrap());
    fs::copy(bin, &copy).unwrap();
    let priv_dir = TempDir::new("p4-lock-priv");
    let ws = TempDir::new("p4-lock-ws");
    let home = TempDir::new("p4-lock-home");
    let policy =
        PluginSandboxPolicy::for_plugin(package.0.clone(), priv_dir.0.clone(), &ws.0, &home.0);
    let args = vec!["--protocol".into(), "protobuf-v1".into(), "--mock".into()];

    let sup = Arc::new(L3Supervisor::new());
    sup.ensure_running_sandboxed(
        &ws.0,
        "harnix.svn",
        &copy.to_string_lossy(),
        &args,
        &policy,
        L3Protocol::ProtobufV1,
        1,
        Duration::from_secs(3),
    )
    .unwrap();

    let sup_bg = Arc::clone(&sup);
    let ws_bg = ws.0.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    let caller = std::thread::spawn(move || {
        let _ = sup_bg.call_plugin(
            &ws_bg,
            "harnix.svn",
            "test.slow",
            "{}",
            3000,
            false,
            Some(&cancel_bg),
        );
    });
    std::thread::sleep(Duration::from_millis(60));
    let t0 = std::time::Instant::now();
    let st = sup.status(&ws.0, "harnix.svn");
    assert!(st.running);
    assert!(
        t0.elapsed() < Duration::from_millis(200),
        "status() blocked for {:?}",
        t0.elapsed()
    );
    cancel.store(true, Ordering::Release);
    caller.join().unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn installed_process_command_needs_grant_restarts_without_replay_and_stops_on_disable() {
    use harnix_agent::{ContributionSource, PluginToolCall};
    use harnix_plugin::ui::{UiAction, UiViewIdentity};
    use harnix_protocol::{PluginApplyReq, PluginInvokeReq, PluginTarget, PluginUiActionReq};
    use harnixd::plugins::{PluginHost, RequestContext, RuntimeCapabilities, current_host_user};
    use std::os::unix::fs::PermissionsExt;
    let home = TempDir::new("process-home");
    let pkg = TempDir::new("process-source");
    let ws = TempDir::new("process-workspace");
    let root = ws.0.canonicalize().unwrap();
    let path = root.display().to_string();
    fs::write(pkg.0.join("harnix-plugin.json"),json!({
        "schema_version":1, "id":"test.worker","name":"worker","version":"1.0.0","api_version":"^1.0.0",
        "capabilities":[
            {"resource":"proc","action":"exec","scope":["worker"]},
            {"resource":"ui","action":"panel","scope":["drawer_tab:counter"]},
            {"resource":"agent","action":"tool.register","scope":["inspect","write"]}
        ],
        "contributions":{
            "palette_commands":[{"id":"count","title":"计数","handler":"process"}],
            "tools":[{"name":"inspect","summary":"检查计数","read_only":true,"handler":"process","input_schema":"args.json"},
                {"name":"write","summary":"更新计数","read_only":false,"handler":"process"}],
            "views":[{"id":"counter","slot":"drawer_tab","title":"计数","handler":"process"}]
        },
        "runtime":{"process":{"entry":"worker","args":[],"protocol":"jsonrpc-2.0:ndjson","transport":"stdio"}}
    }).to_string()).unwrap();
    fs::write(
        pkg.0.join("args.json"),
        json!({"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}})
            .to_string(),
    )
    .unwrap();
    // 只用 shell 内置命令处理握手和请求。每次收到 crash 就追加一行再退出。
    fs::write(pkg.0.join("worker"),r#"#!/bin/sh
read -r hello || exit 1
printf '%s\n' '{"jsonrpc":"2.0","method":"harnix/handshake_resp","params":{"accepted":true,"protocol_version":1,"api_version":"1.0.0","interfaces":["commands","views","tools"],"max_message_bytes":4096,"error":""}}'
while IFS= read -r request; do
    case "$request" in
        *crash*) printf 'x\n' >> crashes; exit 1 ;;
        *commands.run_command*|*views.on_ui_action*|*tools.invoke_tool*) ;;
        *) exit 2 ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    case "$request" in
        *tools.invoke_tool*)
            case "$request" in *inspect*tool-1*|*tool-1*inspect*) ;; *) exit 3 ;; esac
            printf '{"jsonrpc":"2.0","id":%s,"result":{"result_json":"%s"}}\n' "$id" '{\"content\":\"inspected\",\"is_error\":false}'
            continue ;;
    esac
    count=0
    if [ -f crashes ]; then while read -r x; do count=$((count+1)); done < crashes; fi
    printf '{"jsonrpc":"2.0","id":%s,"result":{"result_json":"%s"}}\n' "$id" "$count"
done
"#).unwrap();
    fs::set_permissions(pkg.0.join("worker"), fs::Permissions::from_mode(0o700)).unwrap();
    let host =
        Arc::new(PluginHost::open_with_runtimes(&home.0, RuntimeCapabilities::all()).unwrap());
    let mut ctx = RequestContext {
        user_id: current_host_user(),
        workspace_root: root.clone(),
        client_id: 1,
        catalog_revision: 0,
        control_generation: 1,
    };
    let preview = host.preview(&ctx, &pkg.0).unwrap();
    host.apply(
        &ctx,
        &PluginApplyReq {
            workspace_root: path.clone(),
            request_id: "install".into(),
            ticket: preview.ticket,
            action: "install_enable".into(),
            expected_revision: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let snap = host.snapshot(&root);
    ctx.catalog_revision = snap.revision;
    let id = "test.worker";
    let package = &snap.resources[id].package.package_ref;
    let mut req = PluginInvokeReq {
        workspace_root: path.clone(),
        args: "{}".into(),
        request_id: "test".into(),
        command: Some(PluginTarget {
            full_name: "test.worker:count".into(),
            instance: snap.entries[0].instance.clone(),
        }),
        ..Default::default()
    };
    assert_eq!(
        host.run_palette_command(&ctx, &req).await.unwrap_err().code,
        "CAPABILITY_DENIED"
    );
    let mut grants = host.store().batch(&root).unwrap().grants;
    grants.grants.insert(
        id.into(),
        vec![harnix_plugin::CapabilityGrant {
            user_id: ctx.user_id.clone(),
            workspace: path.clone(),
            source: package.source.clone(),
            content_sha256: package.content_sha256.clone(),
            plugin_id: id.into(),
            resource: "proc".into(),
            action: "exec".into(),
            scope: vec!["worker".into()],
            effect: harnix_plugin::GrantEffect::Allow,
            revoked: false,
        }],
    );
    host.store().write_workspace_grants(&root, &grants).unwrap();
    let source = harnixd::plugins::agent::WorkspaceSource::new(host.clone(), root.clone());
    let call = |args: &str| PluginToolCall {
        full_name: "test.worker:inspect".into(),
        call_id: "tool-1".into(),
        arguments_json: args.into(),
    };
    assert!(source.plugin_tools().is_empty());
    assert!(
        source
            .invoke_plugin_tool(call(r#"{"count":1}"#))
            .await
            .is_err()
    );
    let tool_grant = harnix_plugin::CapabilityGrant {
        resource: "agent".into(),
        action: "tool.register".into(),
        scope: vec!["inspect".into()],
        ..grants.grants[id][0].clone()
    };
    grants.grants.get_mut(id).unwrap().push(tool_grant);
    host.store().write_workspace_grants(&root, &grants).unwrap();
    let tools = source.plugin_tools();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "test.worker:inspect");
    assert!(source.is_plugin_tool(&tools[0].name));
    assert_eq!(
        source
            .invoke_plugin_tool(call("{}"))
            .await
            .unwrap_err()
            .code,
        "INVALID_ARGUMENTS"
    );
    assert!(!host.l3_supervisor().status(&root, id).running);
    // 只有启动授权时，不能把视图操作发给进程。
    let instance = &snap.instances[id].reference;
    let refresh = PluginUiActionReq {
        workspace_root: path.clone(),
        request_id: "refresh-1".into(),
        action_json: serde_json::to_string(&UiAction {
            request_id: "refresh-1".into(),
            identity: UiViewIdentity {
                workspace_id: path.clone(),
                plugin_id: id.into(),
                instance_id: instance.instance_id.clone(),
                generation: instance.generation,
                view_id: "counter".into(),
                client_id: None,
                revision: 1,
            },
            action_id: "refresh".into(),
            form_values: Default::default(),
            selected_ids: vec![],
            readonly_query: false,
        })
        .unwrap(),
    };
    assert_eq!(
        host.handle_ui_action_async(&ctx, &refresh)
            .await
            .unwrap_err()
            .code,
        "CAPABILITY_DENIED"
    );
    assert!(!host.l3_supervisor().status(&root, id).running);
    let panel = harnix_plugin::CapabilityGrant {
        resource: "ui".into(),
        action: "panel".into(),
        scope: vec!["drawer_tab:counter".into()],
        ..grants.grants[id][0].clone()
    };
    grants.grants.get_mut(id).unwrap().push(panel);
    host.store().write_workspace_grants(&root, &grants).unwrap();
    assert!(
        host.handle_ui_action_async(&ctx, &refresh)
            .await
            .unwrap()
            .accepted
    );
    assert!(host.l3_supervisor().status(&root, id).running);
    assert_eq!(host.run_palette_command(&ctx, &req).await.unwrap(), "0");
    assert_eq!(host.l3_supervisor().status(&root, id).restart_count, 0);
    let result = source
        .invoke_plugin_tool(call(r#"{"count":1}"#))
        .await
        .unwrap();
    assert_eq!(result.output, "inspected");
    assert!(!result.is_error);
    grants.grants.get_mut(id).unwrap()[1]
        .scope
        .push("write".into());
    host.store().write_workspace_grants(&root, &grants).unwrap();
    assert_eq!(source.agent_plugin_tools(true).len(), 2);
    let mut readonly = source.agent_plugin_tools(false);
    assert_eq!(readonly.len(), 1);
    let alias = readonly.remove(0).name;
    let write = source
        .agent_plugin_tools(true)
        .into_iter()
        .find(|t| t.name != alias)
        .unwrap();
    assert!(source.plugin_tool_backend(&write.name, false).is_none());
    assert_eq!(
        source.plugin_tool_backend(&write.name, true),
        Some("plugin-process")
    );
    let rt = harnix_agent::runtime::AgentRuntime::open(
        root.clone(),
        home.0.join("state"),
        home.0.join("ckpt"),
        Default::default(),
    )
    .unwrap();
    rt.set_contribution_source(Arc::new(harnixd::plugins::agent::WorkspaceSource::new(
        host.clone(),
        root.clone(),
    )))
    .unwrap();
    plugin_tool_agent::exercise(&rt, &root, &alias, json!({"count":1}), "inspected").await;
    rt.shutdown().await;
    grants.grants.get_mut(id).unwrap()[1].revoked = true;
    host.store().write_workspace_grants(&root, &grants).unwrap();
    assert!(source.plugin_tools().is_empty());
    assert!(
        source
            .invoke_plugin_tool(call(r#"{"count":1}"#))
            .await
            .is_err()
    );
    req.args = r#"{"crash":true}"#.into();
    assert_eq!(
        host.run_palette_command(&ctx, &req).await.unwrap_err().code,
        "RESULT_UNKNOWN"
    );
    assert!(!host.l3_supervisor().status(&root, id).running);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    host.maintain_processes(Instant::now());
    assert_eq!(host.l3_supervisor().status(&root, id).restart_count, 1);
    req.args = "{}".into();
    assert_eq!(host.run_palette_command(&ctx, &req).await.unwrap(), "1");
    host.apply(
        &ctx,
        &PluginApplyReq {
            workspace_root: path,
            action: "disable".into(),
            request_id: "disable".into(),
            package: Some(harnix_protocol::PluginPackageIdentityProto {
                plugin_id: id.into(),
                source: package.source.clone(),
                version: package.version.clone(),
                content_sha256: package.content_sha256.clone(),
            }),
            expected_revision: Some(ctx.catalog_revision),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!host.l3_supervisor().status(&root, id).running);
    assert!(host.snapshot(&root).entries.is_empty());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/plugin_tool_agent.rs"]
mod plugin_tool_agent;

#[test]
fn svn_ui_handles_full_lifecycle_missing_guide_and_unknown_outcome() {
    use harnix_plugin::ui::{UiAction, UiPrimitive, UiViewIdentity, validate_snapshot};
    use harnixd::plugins::svn_ui::{
        SVN_BRANCH_VIEW_ID, SVN_PANEL_VIEW_ID, SVN_PLUGIN_ID, SvnUiSession, handle_command,
        handle_tool, handle_ui_action,
    };
    use std::collections::BTreeMap;

    struct MissingBinaryBackend;
    impl SvnBackend for MissingBinaryBackend {
        fn probe(&self) -> Result<harnixd::plugins::svn::SvnProbeInfo, SvnError> {
            Err(SvnError::BinaryMissing(
                harnixd::plugins::svn::install_guide_message(),
            ))
        }
        fn exec(
            &self,
            _ws: &std::path::Path,
            _args: &[String],
            _timeout: Duration,
        ) -> Result<harnixd::plugins::svn::SvnRawOutput, SvnError> {
            Err(SvnError::BinaryMissing(
                harnixd::plugins::svn::install_guide_message(),
            ))
        }
    }

    let ws = TempDir::new("svn-ui-ws");
    fs::write(ws.0.join("a.txt"), "hello").unwrap();
    let base = UiViewIdentity {
        workspace_id: ws.0.to_string_lossy().into_owned(),
        plugin_id: SVN_PLUGIN_ID.into(),
        instance_id: "inst-1".into(),
        generation: 1,
        view_id: SVN_PANEL_VIEW_ID.into(),
        revision: 1,
        client_id: None,
    };
    let make_action = |rev: u64, act: &str, form: BTreeMap<String, String>| UiAction {
        request_id: format!("req-{act}-{rev}"),
        identity: UiViewIdentity {
            revision: rev,
            ..base.clone()
        },
        action_id: act.into(),
        form_values: form,
        selected_ids: vec![],
        readonly_query: false,
    };

    // 1. 系统缺少 svn 命令时返回结构化分平台安装引导卡片 + SVN 未安装状态栏徽章
    let missing_svc = SvnService::new(MissingBinaryBackend);
    let mut session = SvnUiSession::default();
    let out = handle_ui_action(
        &missing_svc,
        &ws.0,
        &mut session,
        &make_action(1, "refresh", BTreeMap::new()),
        None,
    )
    .unwrap();
    let panel_json = out["snapshot_json"].as_str().unwrap();
    assert!(panel_json.contains("brew install subversion"));
    assert!(panel_json.contains("apt install subversion"));
    assert!(panel_json.contains("winget install Apache.Subversion"));
    let branch_json = out["extra_snapshots_json"][0].as_str().unwrap();
    assert!(branch_json.contains("SVN 未安装"));
    assert!(
        validate_snapshot(&harnix_plugin::ui::parse_snapshot_json(panel_json).unwrap()).is_ok()
    );
    assert!(
        validate_snapshot(&harnix_plugin::ui::parse_snapshot_json(branch_json).unwrap()).is_ok()
    );

    // 2. MockSvnBackend 完整走通 refresh -> diff -> log -> commit -> update -> add -> revert -> resolve -> delete -> move
    let svc = SvnService::new(MockSvnBackend::default());
    let mut session = SvnUiSession::default();
    let out = handle_ui_action(
        &svc,
        &ws.0,
        &mut session,
        &make_action(1, "refresh", BTreeMap::new()),
        None,
    )
    .unwrap();
    let panel =
        harnix_plugin::ui::parse_snapshot_json(out["snapshot_json"].as_str().unwrap()).unwrap();
    assert_eq!(panel.identity.view_id, SVN_PANEL_VIEW_ID);
    assert_eq!(panel.identity.revision, 2);
    let branch =
        harnix_plugin::ui::parse_snapshot_json(out["extra_snapshots_json"][0].as_str().unwrap())
            .unwrap();
    assert_eq!(branch.identity.view_id, SVN_BRANCH_VIEW_ID);
    assert!(
        matches!(branch.root.primitive, UiPrimitive::Badge { ref label, .. } if label == "SVN r42 (1)")
    );

    let diff_out = handle_ui_action(
        &svc,
        &ws.0,
        &mut session,
        &make_action(2, "diff", BTreeMap::new()),
        None,
    )
    .unwrap();
    let diff_json = diff_out["snapshot_json"].as_str().unwrap();
    assert!(diff_json.contains("code_diff"));
    assert!(diff_json.contains("println!(\\\"new\\\")"));
    assert!(diff_json.contains("println!(\\\"old\\\")"));

    let log_out = handle_ui_action(
        &svc,
        &ws.0,
        &mut session,
        &make_action(3, "log", BTreeMap::new()),
        None,
    )
    .unwrap();
    assert!(
        log_out["snapshot_json"]
            .as_str()
            .unwrap()
            .contains("fix & improve")
    );

    let mut form = BTreeMap::new();
    form.insert("target_path".into(), "a.txt".into());
    form.insert("commit_message".into(), "ship it".into());
    let commit_out = handle_ui_action(
        &svc,
        &ws.0,
        &mut session,
        &make_action(4, "commit", form),
        None,
    )
    .unwrap();
    assert!(session.commit_message.is_empty());
    assert!(
        commit_out["snapshot_json"]
            .as_str()
            .unwrap()
            .contains("提交 已完成并核对状态")
    );

    let cmd_res = handle_command(&svc, &ws.0, "svn.status", &json!({}), None).unwrap();
    assert!(cmd_res.0.contains("src/lib.rs"));

    let tool_res = handle_tool(&svc, &ws.0, "svn_status", "{}", None);
    assert_eq!(tool_res["is_error"], false);
    assert!(tool_res["content"].as_str().unwrap().contains("src/lib.rs"));

    // 3. 写操作结果未知时标红提示禁止自动重试，状态栏显示 SVN 未知
    let unknown_svc = SvnService::new(MockSvnBackend {
        fail_next_write_unknown: true,
        corrupt_status_xml: false,
    });
    let mut form = BTreeMap::new();
    form.insert("commit_message".into(), "try commit".into());
    let unk_out = handle_ui_action(
        &unknown_svc,
        &ws.0,
        &mut session,
        &make_action(5, "commit", form),
        None,
    )
    .unwrap();
    assert!(session.last_outcome_unknown);
    assert!(
        unk_out["snapshot_json"]
            .as_str()
            .unwrap()
            .contains("禁止自动重试")
    );
    assert!(
        unk_out["extra_snapshots_json"][0]
            .as_str()
            .unwrap()
            .contains("SVN 未知")
    );

    // 4. 超长 300 KiB 单行 diff 被安全截断，快照仍通过 256 KiB 帧上限校验
    struct HugeDiffBackend;
    impl SvnBackend for HugeDiffBackend {
        fn probe(&self) -> Result<harnixd::plugins::svn::SvnProbeInfo, SvnError> {
            Ok(harnixd::plugins::svn::SvnProbeInfo {
                binary: "mock-svn".into(),
                version_line: "1.14".into(),
            })
        }
        fn exec(
            &self,
            _ws: &std::path::Path,
            _args: &[String],
            _timeout: Duration,
        ) -> Result<harnixd::plugins::svn::SvnRawOutput, SvnError> {
            let huge = "x".repeat(300 * 1024);
            Ok(harnixd::plugins::svn::SvnRawOutput {
                exit_code: 0,
                stdout: format!("Index: app.min.js\n@@ -1,1 +1,1 @@\n+{huge}\n"),
                stderr: String::new(),
            })
        }
    }
    let huge_svc = SvnService::new(HugeDiffBackend);
    let huge_out = handle_ui_action(
        &huge_svc,
        &ws.0,
        &mut session,
        &make_action(6, "diff", BTreeMap::new()),
        None,
    )
    .unwrap();
    let huge_snap_json = huge_out["snapshot_json"].as_str().unwrap();
    assert!(huge_snap_json.len() < harnix_plugin::ui::MAX_UI_FRAME_BYTES);
    assert!(huge_snap_json.contains('…'));
    assert!(
        validate_snapshot(&harnix_plugin::ui::parse_snapshot_json(huge_snap_json).unwrap()).is_ok()
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn first_party_signed_svn_plugin_runs_full_l3_ui_command_tool_and_cancel_flow() {
    use harnix_agent::{ContributionSource, PluginToolCall};
    use harnix_plugin::ui::{UiAction, UiViewIdentity};
    use harnix_protocol::{
        ChangeOp, ManageOp, PluginApplyReq, PluginInvokeReq, PluginManageReq, PluginTarget,
        PluginUiActionReq, PluginUiSnapshotReq,
    };
    use harnixd::plugins::process::is_verified_first_party_vcs;
    use harnixd::plugins::verify::{
        SIGNATURE_FILE, SignatureEnvelope, VerifyPolicy, content_digest, signature_payload,
        verify_package,
    };
    use harnixd::plugins::{PluginHost, RequestContext, RuntimeCapabilities, current_host_user};
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new("svn-fp-home");
    let pkg = TempDir::new("svn-fp-pkg");
    let ws = TempDir::new("svn-fp-ws");
    let root = ws.0.canonicalize().unwrap();
    let ws_str = root.display().to_string();
    fs::create_dir_all(root.join(".svn")).unwrap();
    fs::write(root.join("src_a.rs"), "fn main() { println!(\"new\"); }\n").unwrap();

    // 生成官方签名密钥并写入宿主 plugins/trust.json
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let mut publishers = BTreeMap::new();
    publishers.insert(
        "official-harnix".to_owned(),
        key_pair.public_key().as_ref().to_vec(),
    );
    let mut required_publishers = BTreeMap::new();
    required_publishers.insert("harnix.svn".to_owned(), "official-harnix".to_owned());
    fs::create_dir_all(home.0.join("plugins")).unwrap();
    fs::write(
        home.0.join("plugins/trust.json"),
        serde_json::to_vec_pretty(&json!({
            "publishers": publishers,
            "required_publishers": required_publishers,
            "require_signature": true,
        }))
        .unwrap(),
    )
    .unwrap();

    // 构造官方签名 harnix.svn 插件包（POSIX 包装脚本 + 真实 harnix-svn-plugin + 模拟 svn 脚本）
    let svn_bin_src = env!("CARGO_BIN_EXE_harnix-svn-plugin");
    fs::copy(svn_bin_src, pkg.0.join("harnix-svn-plugin")).unwrap();
    fs::set_permissions(
        pkg.0.join("harnix-svn-plugin"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    fs::write(
        pkg.0.join("svn-entry"),
        "#!/bin/sh\nDIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\nexec \"$DIR/harnix-svn-plugin\" --protocol protobuf-v1 --svn-bin \"$DIR/fake-svn\"\n",
    )
    .unwrap();
    fs::set_permissions(pkg.0.join("svn-entry"), fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        pkg.0.join("fake-svn"),
        r#"#!/bin/sh
STATE=".svn-state"
mkdir -p "$STATE" 2>/dev/null || true
if [ ! -f "$STATE/rev" ]; then printf '10\n' > "$STATE/rev"; fi
if [ ! -f "$STATE/status" ]; then printf 'modified:src_a.rs\n' > "$STATE/status"; fi

if [ "$1" = "--version" ]; then
    printf '1.14.3-fake\n'
    exit 0
fi
if [ "$1" = "--non-interactive" ]; then
    shift
fi
if [ -f ".svn-slow" ]; then
    sleep 10
fi
cmd="$1"
shift
case "$cmd" in
    status)
        rev=$(cat "$STATE/rev")
        printf '<?xml version="1.0" encoding="UTF-8"?><status><target path=".">'
        while IFS=: read -r st p; do
            [ -n "$p" ] && printf '<entry path="%s"><wc-status item="%s" props="none" revision="%s"/></entry>' "$p" "$st" "$rev"
        done < "$STATE/status"
        printf '</target></status>\n'
        ;;
    info)
        rev=$(cat "$STATE/rev")
        printf '<?xml version="1.0" encoding="UTF-8"?><info><entry kind="dir" path="." revision="%s"><url>https://svn.local/trunk</url><repository><root>https://svn.local</root></repository></entry></info>\n' "$rev"
        ;;
    diff)
        printf 'Index: src_a.rs\n@@ -1,1 +1,1 @@\n-fn main() { println!("old"); }\n+fn main() { println!("new"); }\n'
        ;;
    log)
        rev=$(cat "$STATE/rev")
        printf '<?xml version="1.0" encoding="UTF-8"?><log><logentry revision="%s"><author>dev</author><date>2026-12-30T00:00:00Z</date><msg>initial commit</msg></logentry></log>\n' "$rev"
        ;;
    add)
        for a in "$@"; do
            [ "$a" = "--" ] && continue
            printf 'added:%s\n' "$a" >> "$STATE/status"
        done
        ;;
    revert|resolve|delete)
        : > "$STATE/status"
        ;;
    move)
        : > "$STATE/status"
        printf 'added:moved.rs\n' >> "$STATE/status"
        ;;
    update)
        rev=$(cat "$STATE/rev")
        echo $((rev + 1)) > "$STATE/rev"
        ;;
    commit)
        rev=$(cat "$STATE/rev")
        echo $((rev + 1)) > "$STATE/rev"
        : > "$STATE/status"
        printf 'committed\n' > "$STATE/committed"
        ;;
    *)
        printf 'unknown command %s\n' "$cmd" >&2
        exit 1
        ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(pkg.0.join("fake-svn"), fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        pkg.0.join("harnix-plugin.json"),
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "id": "harnix.svn",
            "name": "SVN",
            "version": "1.0.0",
            "api_version": "^1.0.0",
            "capabilities": [
                { "resource": "proc", "action": "exec", "scope": ["svn-entry"] },
                { "resource": "vcs", "action": "read", "scope": ["status", "diff", "log", "info"] },
                { "resource": "vcs", "action": "write", "scope": ["commit", "update", "add", "revert", "resolve", "delete", "move"] },
                { "resource": "ui", "action": "panel", "scope": ["drawer_tab:svn.panel"] },
                { "resource": "ui", "action": "statusbar", "scope": ["statusbar_item:svn.branch"] },
                { "resource": "agent", "action": "tool.register", "scope": ["svn_status"] }
            ],
            "contributions": {
                "palette_commands": [
                    { "id": "svn.status", "title": "SVN 状态", "handler": "process" }
                ],
                "tools": [
                    { "name": "svn_status", "summary": "读取 SVN 状态", "read_only": true, "handler": "process" }
                ],
                "views": [
                    { "id": "svn.panel", "slot": "drawer_tab", "title": "SVN", "handler": "process" },
                    { "id": "svn.branch", "slot": "statusbar_item", "title": "SVN", "handler": "process" }
                ]
            },
            "runtime": {
                "process": {
                    "entry": "svn-entry",
                    "args": [],
                    "protocol": "protobuf-v1",
                    "transport": "stdio"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 签名插件目录（使用公开 verify_package 读取规范文件列表并计算摘要）
    let mut unsigned_pol = VerifyPolicy::third_party("local");
    unsigned_pol.require_signature = false;
    let unsigned_verified = verify_package(&pkg.0, &unsigned_pol).unwrap();
    let digest = content_digest(&unsigned_verified.files);
    let payload = signature_payload("harnix.svn", "1.0.0", &digest);
    let sig_hex: String = key_pair
        .sign(&payload)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    fs::write(
        pkg.0.join(SIGNATURE_FILE),
        serde_json::to_vec_pretty(&SignatureEnvelope {
            publisher: "official-harnix".into(),
            signature_hex: sig_hex,
        })
        .unwrap(),
    )
    .unwrap();

    let host =
        Arc::new(PluginHost::open_with_runtimes(&home.0, RuntimeCapabilities::all()).unwrap());
    host.set_import_proof("test-proof".into());
    let mut ctx = RequestContext {
        user_id: current_host_user(),
        client_id: 1,
        workspace_root: root.clone(),
        catalog_revision: 0,
        control_generation: 1,
    };
    let preview_resp = host
        .manage(
            &ctx,
            &PluginManageReq {
                workspace_root: ws_str.clone(),
                op: ManageOp::Preview as i32,
                change: ChangeOp::Install as i32,
                source: pkg.0.canonicalize().unwrap().to_string_lossy().into_owned(),
                target: "harnix.svn".into(),
                expected_revision: Some(0),
                local_proof: "test-proof".into(),
                ..Default::default()
            },
        )
        .unwrap();
    host.manage(
        &ctx,
        &PluginManageReq {
            workspace_root: ws_str.clone(),
            op: ManageOp::Confirm as i32,
            ticket: preview_resp.ticket,
            digest: preview_resp.digest,
            request_id: "svn-inst-1".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let snap_after_install = host.snapshot(&root);
    let installed_ref = &snap_after_install.resources["harnix.svn"]
        .package
        .package_ref;
    host.apply(
        &ctx,
        &PluginApplyReq {
            workspace_root: ws_str.clone(),
            request_id: "svn-en-1".into(),
            action: "enable".into(),
            package: Some(harnix_protocol::PluginPackageIdentityProto {
                plugin_id: installed_ref.id.clone(),
                source: installed_ref.source.clone(),
                version: installed_ref.version.clone(),
                content_sha256: installed_ref.content_sha256.clone(),
            }),
            expected_revision: Some(snap_after_install.revision),
            ..Default::default()
        },
    )
    .unwrap();

    let snap = host.snapshot(&root);
    ctx.catalog_revision = snap.revision;
    let pkg_ref = &snap.resources["harnix.svn"].package.package_ref;
    let inst_ref = &snap.instances["harnix.svn"].reference;

    // 核验：未授予 vcs 权限前绝不放行第一方 VCS 沙箱
    let verify_pol = host
        .store()
        .policy
        .verification("harnix.svn", &pkg_ref.source);
    let batch = host.store().batch(&root).unwrap();
    let ledger = host.store().read_ledger().unwrap();
    let rec = ledger.records.get(&batch.selected["harnix.svn"]).unwrap();
    let verified = host.store().verify_record(rec, 0).unwrap();
    assert!(!is_verified_first_party_vcs(
        &verify_pol,
        &verified,
        &ctx.user_id,
        &ws_str,
        &[]
    ));

    // 核验：第三方策略即使伪造 id 也绝不放行第一方 VCS 沙箱
    let third_party_pol = harnixd::plugins::verify::VerifyPolicy::third_party(&pkg_ref.source);
    let make_grant =
        |resource: &str, action: &str, scope: Vec<&str>| harnix_plugin::CapabilityGrant {
            user_id: ctx.user_id.clone(),
            workspace: ws_str.clone(),
            source: pkg_ref.source.clone(),
            content_sha256: pkg_ref.content_sha256.clone(),
            plugin_id: "harnix.svn".into(),
            resource: resource.into(),
            action: action.into(),
            scope: scope.into_iter().map(str::to_owned).collect(),
            effect: harnix_plugin::GrantEffect::Allow,
            revoked: false,
        };
    let all_grants = vec![
        make_grant("proc", "exec", vec!["svn-entry"]),
        make_grant("vcs", "read", vec!["status", "diff", "log", "info"]),
        make_grant(
            "vcs",
            "write",
            vec![
                "commit", "update", "add", "revert", "resolve", "delete", "move",
            ],
        ),
        make_grant("ui", "panel", vec!["drawer_tab:svn.panel"]),
        make_grant("ui", "statusbar", vec!["statusbar_item:svn.branch"]),
        make_grant("agent", "tool.register", vec!["svn_status"]),
    ];
    assert!(!is_verified_first_party_vcs(
        &third_party_pol,
        &verified,
        &ctx.user_id,
        &ws_str,
        &all_grants
    ));
    assert!(is_verified_first_party_vcs(
        &verify_pol,
        &verified,
        &ctx.user_id,
        &ws_str,
        &all_grants
    ));
    // 跨用户 / 跨工作区授权不得放行；显式 Deny 覆盖 Allow 不得放行
    assert!(!is_verified_first_party_vcs(
        &verify_pol,
        &verified,
        "other-user",
        &ws_str,
        &all_grants
    ));
    assert!(!is_verified_first_party_vcs(
        &verify_pol,
        &verified,
        &ctx.user_id,
        "/other-workspace",
        &all_grants
    ));
    let mut denied_grants = all_grants.clone();
    denied_grants.push(harnix_plugin::CapabilityGrant {
        effect: harnix_plugin::GrantEffect::Deny,
        ..make_grant("vcs", "read", vec!["*"])
    });
    denied_grants.push(harnix_plugin::CapabilityGrant {
        effect: harnix_plugin::GrantEffect::Deny,
        ..make_grant("vcs", "write", vec!["*"])
    });
    assert!(!is_verified_first_party_vcs(
        &verify_pol,
        &verified,
        &ctx.user_id,
        &ws_str,
        &denied_grants
    ));

    // 只授 vcs.read + ui.panel（无 vcs.write、无 ui.statusbar）：
    // refresh 允许且跳过无授权的附属状态栏快照，commit 必须返回 CAPABILITY_DENIED。
    let read_only_grants = vec![
        make_grant("proc", "exec", vec!["svn-entry"]),
        make_grant("vcs", "read", vec!["status", "diff", "log", "info"]),
        make_grant("ui", "panel", vec!["drawer_tab:svn.panel"]),
    ];
    let mut grants = batch.grants;
    grants.grants.insert("harnix.svn".into(), read_only_grants);
    host.store().write_workspace_grants(&root, &grants).unwrap();

    // 1. 首次查询返回带刷新按钮的占位快照
    let init_snaps = host
        .ui()
        .query_snapshots(
            &ctx,
            &PluginUiSnapshotReq {
                workspace_root: ws_str.clone(),
                plugin_id: "harnix.svn".into(),
                view_id: "svn.panel".into(),
                known_revision: None,
            },
            &snap,
        )
        .unwrap();
    assert_eq!(init_snaps.snapshots_json.len(), 1);
    assert!(init_snaps.snapshots_json[0].contains("\"action_id\":\"refresh\""));

    let send_ui = |rev: u64, act: &str, form: BTreeMap<String, String>| {
        let host = Arc::clone(&host);
        let ctx = ctx.clone();
        let ws_str = ws_str.clone();
        let inst_id = inst_ref.instance_id.clone();
        let generation = inst_ref.generation;
        let act = act.to_owned();
        async move {
            host.handle_ui_action_async(
                &ctx,
                &PluginUiActionReq {
                    workspace_root: ws_str.clone(),
                    request_id: format!("svn-ui-{act}-{rev}"),
                    action_json: serde_json::to_string(&UiAction {
                        request_id: format!("svn-ui-{act}-{rev}"),
                        identity: UiViewIdentity {
                            workspace_id: ws_str,
                            plugin_id: "harnix.svn".into(),
                            instance_id: inst_id,
                            generation,
                            view_id: "svn.panel".into(),
                            revision: rev,
                            client_id: None,
                        },
                        action_id: act,
                        form_values: form,
                        selected_ids: vec![],
                        readonly_query: false,
                    })
                    .unwrap(),
                },
            )
            .await
        }
    };

    // 2. 先在只读权限下验证：refresh 放行且跳过未授权的附属状态栏，commit 被 CAPABILITY_DENIED 拦截
    let r_ro = send_ui(1, "refresh", BTreeMap::new()).await.unwrap();
    assert!(r_ro.snapshot_json.contains("src_a.rs"));
    assert!(
        host.ui()
            .get_shared_snapshot(&root, "harnix.svn", "svn.branch")
            .is_none(),
        "without ui.statusbar grant, extra snapshot must not be registered"
    );
    let mut ro_form = BTreeMap::new();
    ro_form.insert("commit_message".into(), "should fail".into());
    assert_eq!(
        send_ui(2, "commit", ro_form).await.unwrap_err().code,
        "CAPABILITY_DENIED"
    );

    // 补充完整授权后继续真实走通 refresh -> diff -> log -> commit -> update
    grants.grants.insert("harnix.svn".into(), all_grants);
    host.store().write_workspace_grants(&root, &grants).unwrap();
    let r1 = send_ui(2, "refresh", BTreeMap::new()).await.unwrap();
    assert!(r1.snapshot_json.contains("src_a.rs"));
    assert!(r1.snapshot_json.contains("r10"));
    let branch_1 = host
        .ui()
        .get_shared_snapshot(&root, "harnix.svn", "svn.branch")
        .unwrap();
    assert!(format!("{branch_1:?}").contains("SVN r10 (1)"));

    let r2 = send_ui(3, "diff", BTreeMap::new()).await.unwrap();
    assert!(r2.snapshot_json.contains("println!(\\\"new\\\")"));
    assert!(r2.snapshot_json.contains("println!(\\\"old\\\")"));

    let r3 = send_ui(4, "log", BTreeMap::new()).await.unwrap();
    assert!(r3.snapshot_json.contains("initial commit"));

    let mut form = BTreeMap::new();
    form.insert("commit_message".into(), "first real commit".into());
    let r4 = send_ui(5, "commit", form).await.unwrap();
    assert!(r4.snapshot_json.contains("r11"));
    assert!(root.join(".svn-state/committed").is_file());
    let branch_2 = host
        .ui()
        .get_shared_snapshot(&root, "harnix.svn", "svn.branch")
        .unwrap();
    assert!(format!("{branch_2:?}").contains("SVN r11"));

    let r5 = send_ui(6, "update", BTreeMap::new()).await.unwrap();
    assert!(r5.snapshot_json.contains("r12"));

    // 3. 面板命令和 Agent 只读工具均可正常走通
    let cmd_out = host
        .run_palette_command(
            &ctx,
            &PluginInvokeReq {
                workspace_root: ws_str.clone(),
                args: "{}".into(),
                request_id: "svn-cmd-1".into(),
                command: Some(PluginTarget {
                    full_name: "harnix.svn:svn.status".into(),
                    instance: snap.entries[0].instance.clone(),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(cmd_out.contains("entries"));

    let source = harnixd::plugins::agent::WorkspaceSource::new(host.clone(), root.clone());
    let tool_out = source
        .invoke_plugin_tool(PluginToolCall {
            full_name: "harnix.svn:svn_status".into(),
            call_id: "svn-tool-1".into(),
            arguments_json: "{}".into(),
        })
        .await
        .unwrap();
    assert!(!tool_out.is_error);
    assert!(tool_out.output.contains("entries"));

    // 过时代次 cancel 快路径必须返回 PLUGIN_STALE，而不是静默返回 accepted=false
    let stale_cancel_err = host
        .handle_ui_action_async(
            &ctx,
            &PluginUiActionReq {
                workspace_root: ws_str.clone(),
                request_id: "stale-cancel".into(),
                action_json: serde_json::to_string(&UiAction {
                    request_id: "stale-cancel".into(),
                    identity: UiViewIdentity {
                        workspace_id: ws_str.clone(),
                        plugin_id: "harnix.svn".into(),
                        instance_id: "wrong-instance".into(),
                        generation: inst_ref.generation,
                        view_id: "svn.panel".into(),
                        revision: 7,
                        client_id: None,
                    },
                    action_id: "cancel".into(),
                    form_values: BTreeMap::new(),
                    selected_ids: vec![],
                    readonly_query: false,
                })
                .unwrap(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(stale_cancel_err.code, "PLUGIN_STALE");

    // 4. 在途取消快路径：慢 SVN 操作运行期间发 cancel 动作能立即中止且不阻塞
    fs::write(root.join(".svn-slow"), "1").unwrap();
    let slow_task = tokio::spawn(send_ui(7, "refresh", BTreeMap::new()));
    tokio::time::sleep(Duration::from_millis(120)).await;
    let cancel_t0 = Instant::now();
    let cancel_resp = send_ui(7, "cancel", BTreeMap::new()).await.unwrap();
    assert!(cancel_resp.accepted);
    assert!(cancel_t0.elapsed() < Duration::from_secs(2));
    let slow_res = slow_task.await.unwrap().unwrap();
    assert!(
        slow_res.snapshot_json.contains("禁止自动重试") || slow_res.snapshot_json.contains("取消"),
        "expected cancelled outcome notice, got: {}",
        slow_res.snapshot_json
    );
    let _ = fs::remove_file(root.join(".svn-slow"));

    // 5. 撤销全部 vcs 权限后，旧的受控沙箱进程必须被替换，再调用 vcs 操作被拒
    grants.grants.insert(
        "harnix.svn".into(),
        vec![
            make_grant("proc", "exec", vec!["svn-entry"]),
            make_grant("ui", "panel", vec!["drawer_tab:svn.panel"]),
        ],
    );
    host.store().write_workspace_grants(&root, &grants).unwrap();
    assert_eq!(
        send_ui(8, "refresh", BTreeMap::new())
            .await
            .unwrap_err()
            .code,
        "CAPABILITY_DENIED"
    );
    // 仍能走 cancel（无需 vcs 权限），且此时进程重启会落回普通插件沙箱（不再是 first_party_vcs）
    assert!(!is_verified_first_party_vcs(
        &verify_pol,
        &verified,
        &ctx.user_id,
        &ws_str,
        &grants.grants["harnix.svn"]
    ));
    let _ = send_ui(8, "cancel", BTreeMap::new()).await.unwrap();

    // 验证同代次沙箱策略从 first_party_vcs 降级为普通插件沙箱时会立刻换新进程实例
    let old_dir = host.store().object_dir(&pkg_ref.content_sha256);
    let old_entry = old_dir.join("svn-entry");
    let old_priv = harnixd::plugins::sandbox::plugin_private_dir(
        host.store().home(),
        &ctx.user_id,
        &root,
        "harnix.svn",
        &pkg_ref.source,
    )
    .unwrap();
    let fp_pol = harnixd::plugins::sandbox::PluginSandboxPolicy::for_first_party_vcs(
        old_dir.clone(),
        old_priv.clone(),
        &root,
        host.store().home(),
    );
    let plain_pol = harnixd::plugins::sandbox::PluginSandboxPolicy::for_plugin(
        old_dir.clone(),
        old_priv,
        &root,
        host.store().home(),
    );
    let direct_bin = old_dir.join("harnix-svn-plugin");
    let direct_args = vec![
        "--protocol".to_owned(),
        "protobuf-v1".to_owned(),
        "--mock".to_owned(),
    ];
    let id_fp = host
        .l3_supervisor()
        .ensure_running_sandboxed(
            &root,
            "harnix.svn",
            direct_bin.to_str().unwrap(),
            &direct_args,
            &fp_pol,
            L3Protocol::ProtobufV1,
            inst_ref.generation,
            Duration::from_secs(5),
        )
        .unwrap();
    let id_plain = host
        .l3_supervisor()
        .ensure_running_sandboxed(
            &root,
            "harnix.svn",
            direct_bin.to_str().unwrap(),
            &direct_args,
            &plain_pol,
            L3Protocol::ProtobufV1,
            inst_ref.generation,
            Duration::from_secs(5),
        )
        .unwrap();
    assert_ne!(id_fp, id_plain);
    // 降级回普通插件沙箱后，依赖子进程 fork 的 svn-entry 包装脚本也必须被隔离拦截
    let fork_err = host
        .l3_supervisor()
        .ensure_running_sandboxed(
            &root,
            "harnix.svn",
            old_entry.to_str().unwrap(),
            &[],
            &plain_pol,
            L3Protocol::ProtobufV1,
            inst_ref.generation.saturating_add(1),
            Duration::from_secs(5),
        )
        .unwrap_err();
    assert_eq!(fork_err.code, "L3_HANDSHAKE_FAILED");
}
