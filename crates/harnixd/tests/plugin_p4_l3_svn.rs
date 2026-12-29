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

#[cfg(target_os = "macos")]
#[test]
fn l3_svn_plugin_starts_inside_macos_seatbelt_sandbox() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_harnix-svn-plugin"));
    let bin_dir = bin.parent().unwrap().to_path_buf();
    let private_dir = TempDir::new("p4-sb-priv");
    let ws = TempDir::new("p4-sb-ws");
    let policy = PluginSandboxPolicy {
        plugin_root: bin_dir,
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
