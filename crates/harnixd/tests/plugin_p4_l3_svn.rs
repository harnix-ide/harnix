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
        let mut client = L3ProcessClient::spawn_and_handshake(
            bin,
            &args,
            None,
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
        let mut client_v2 = L3ProcessClient::spawn_and_handshake(
            bin,
            &args,
            None,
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
    let policy = PluginSandboxPolicy {
        plugin_root: package.0.clone(),
        private_dir: private_dir.0.clone(),
        deny_read_paths: vec![ws.0.clone()],
        allow_network: false,
        allow_subprocess: false,
        timeout: Duration::from_secs(5),
    };
    let args = vec!["--protocol".into(), "protobuf-v1".into(), "--mock".into()];
    let mut client = L3ProcessClient::spawn_and_handshake(
        &bin.to_string_lossy(),
        &args,
        Some(&policy),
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
    let mut client = L3ProcessClient::spawn_and_handshake(
        env!("CARGO_BIN_EXE_harnix-svn-plugin"),
        &["--mock".into()],
        None,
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
        L3ProcessClient::spawn_and_handshake(
            "/bin/sh",
            &["-c".into(), script],
            None,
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
