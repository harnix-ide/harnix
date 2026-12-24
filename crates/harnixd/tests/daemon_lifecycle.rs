//! `harnixd` 服务端集成测试：校验目录/令牌/端点权限、错误令牌拒绝以及 `exit-with-clients` 清理。

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    EndpointKind, MuxClient, RUNTIME_INFO_FILENAME, RuntimeInfo, TOKEN_FILENAME, read_runtime_info,
};
use harnixd::{DaemonConfig, run_daemon_until, run_health_check};

fn unique_test_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    base.join(format!("hx-{label}-{}-{nanos}", std::process::id()))
}

async fn connect_raw_client(info: &RuntimeInfo) -> MuxClient {
    match info.endpoint_kind {
        EndpointKind::UnixSocket => {
            #[cfg(unix)]
            {
                let stream = tokio::net::UnixStream::connect(&info.endpoint)
                    .await
                    .expect("connect uds");
                MuxClient::connect(stream)
            }
            #[cfg(not(unix))]
            panic!("unix socket endpoint on non-unix host")
        }
        EndpointKind::TcpLoopback => {
            let stream = tokio::net::TcpStream::connect(&info.endpoint)
                .await
                .expect("connect tcp");
            MuxClient::connect(stream)
        }
    }
}

#[tokio::test]
async fn daemon_starts_checks_health_rejects_bad_token_and_cleans_up() {
    let dir = unique_test_dir("auth");
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();

    let dir_clone = dir.clone();
    let server = tokio::spawn(async move {
        run_daemon_until(
            DaemonConfig {
                runtime_dir: dir_clone,
                exit_with_clients: false,
            },
            Some(ready_tx),
            Some(shutdown_rx),
        )
        .await
    });

    let info = ready_rx.await.expect("daemon ready");
    assert_eq!(info.pid, std::process::id());
    assert!(dir.join(RUNTIME_INFO_FILENAME).exists());
    assert!(dir.join(TOKEN_FILENAME).exists());

    #[cfg(unix)]
    {
        use harnix_protocol::SOCKET_FILENAME;
        use std::os::unix::fs::PermissionsExt;

        let dir_mode = fs::metadata(&dir)
            .expect("dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);

        let token_mode = fs::metadata(dir.join(TOKEN_FILENAME))
            .expect("token metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(token_mode, 0o600);

        let sock_mode = fs::metadata(dir.join(SOCKET_FILENAME))
            .expect("sock metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(sock_mode, 0o600);
    }

    let bad_client = connect_raw_client(&info).await;
    let err = bad_client
        .open_control_and_hello("bad-client", "0.1.0", "wrong-token")
        .await
        .expect_err("wrong token must be rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

    let health = run_health_check(&dir).await.expect("health check passes");
    assert_eq!(health.pid, std::process::id());
    assert_eq!(health.protocol_version, 2);

    let loaded = read_runtime_info(&dir.join(RUNTIME_INFO_FILENAME)).expect("read harnix.json");
    assert_eq!(loaded, info);

    let _ = shutdown_tx.send(());
    server
        .await
        .expect("join daemon")
        .expect("daemon exits cleanly");

    assert!(!dir.join(RUNTIME_INFO_FILENAME).exists());
    assert!(!dir.join(TOKEN_FILENAME).exists());
    #[cfg(unix)]
    assert!(!dir.join(harnix_protocol::SOCKET_FILENAME).exists());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn daemon_exits_when_last_client_disconnects() {
    let dir = unique_test_dir("ewc");
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();

    let dir_clone = dir.clone();
    let server = tokio::spawn(async move {
        run_daemon_until(
            DaemonConfig {
                runtime_dir: dir_clone,
                exit_with_clients: true,
            },
            Some(ready_tx),
            None,
        )
        .await
    });

    let _info = ready_rx.await.expect("daemon ready");
    let health = run_health_check(&dir).await.expect("health check passes");
    assert_eq!(health.pid, std::process::id());

    server
        .await
        .expect("join daemon")
        .expect("daemon auto exits when last client drops");

    assert!(!dir.join(RUNTIME_INFO_FILENAME).exists());
    let _ = fs::remove_dir_all(&dir);
}
