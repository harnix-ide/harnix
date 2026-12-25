//! M3 服务端能力集成测试：工作区文件读写、分片续传校验、流优先级抗队头阻塞、双向端口转发、事件游标与 TS/Python LSP。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use harnix_protocol::{
    ControlEnvelope, EndpointKind, EventPollReq, FileTransferChunk, FileTransferDone,
    FileTransferInitReq, FileTransferInitResp, FsListReq, FsReadReq, FsWriteReq, LspDocSyncReq,
    LspEnsureReq, LspQueryReq, MuxClient, MuxStream, PingReq, PortForwardOpenReq,
    PortForwardOpenResp, PortForwardReq, PtyFrame, PtyOpenReq, PtyOpenResp, RuntimeInfo,
    StreamHeader, StreamKind, TOKEN_FILENAME, control_envelope, pty_frame, read_frame, write_frame,
};
use harnixd::{DaemonConfig, run_daemon_until};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

fn toml_path(path: &Path) -> String {
    format!(
        "\"{}\"",
        path.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    )
}

fn unique_test_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    base.join(format!("hx-m3-{label}-{}-{nanos}", std::process::id()))
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

async fn spawn_daemon_with_inbound<F, Fut>(
    runtime_dir: &Path,
    on_inbound: F,
) -> (
    MuxClient,
    MuxStream,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
)
where
    F: FnMut(MuxStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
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
                MuxClient::connect_with_inbound(stream, on_inbound)
            }
            #[cfg(not(unix))]
            panic!("unix socket unsupported");
        }
        EndpointKind::TcpLoopback => {
            let stream = TcpStream::connect(&info.endpoint)
                .await
                .expect("connect tcp");
            MuxClient::connect_with_inbound(stream, on_inbound)
        }
    };

    let (ctrl, hello) = mux
        .open_control_and_hello("m3-test", env!("CARGO_PKG_VERSION"), &token)
        .await
        .expect("hello");
    assert!(hello.accepted);
    (mux, ctrl, shutdown_tx, server)
}

async fn rpc(
    ctrl: &mut MuxStream,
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
        .expect("reply present");
    assert_eq!(reply.id, req_id);
    reply.payload.expect("payload")
}

#[tokio::test]
async fn fs_list_read_write_conflict_and_escape_rejection() {
    let rt_dir = unique_test_dir("fs-rt");
    let ws_dir = unique_test_dir("fs-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_dir.clone());
    fs::create_dir_all(ws_dir.join("sub")).expect("mkdir");
    fs::write(ws_dir.join("sub/hello.txt"), "v1 content").expect("write initial");

    let (_mux, mut ctrl, shutdown_tx, server) =
        spawn_daemon_with_inbound(&rt_dir, |_| async {}).await;
    let mut id = 0u64;

    let list = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::FsListReq(FsListReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: String::new(),
            show_hidden: false,
        }),
    )
    .await
    {
        control_envelope::Payload::FsListResp(r) => r,
        other => panic!("fs list: {other:?}"),
    };
    assert!(list.entries.iter().any(|e| e.name == "sub" && e.is_dir));

    let read = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::FsReadReq(FsReadReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: "sub/hello.txt".into(),
            max_bytes: 0,
        }),
    )
    .await
    {
        control_envelope::Payload::FsReadResp(r) => r,
        other => panic!("fs read: {other:?}"),
    };
    assert_eq!(read.content, b"v1 content");
    assert_eq!(read.sha256, sha256_hex(b"v1 content"));

    // 越界访问必须拒绝
    let escape = rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::FsReadReq(FsReadReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: "../etc/passwd".into(),
            max_bytes: 0,
        }),
    )
    .await;
    assert!(matches!(escape, control_envelope::Payload::Error(_)));

    // 冲突检测：expected_modified_ms 不匹配时禁止静默覆盖
    let conflict = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::FsWriteReq(FsWriteReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: "sub/hello.txt".into(),
            content: b"v2 stale".to_vec(),
            expected_modified_ms: read.modified_ms.saturating_sub(5000).max(1),
            force: false,
        }),
    )
    .await
    {
        control_envelope::Payload::FsWriteResp(r) => r,
        other => panic!("fs write conflict: {other:?}"),
    };
    assert!(conflict.conflict);
    assert!(!conflict.ok);

    // 正确期望时间戳时原子写入成功
    let ok_write = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::FsWriteReq(FsWriteReq {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: "sub/hello.txt".into(),
            content: b"v2 fresh".to_vec(),
            expected_modified_ms: read.modified_ms,
            force: false,
        }),
    )
    .await
    {
        control_envelope::Payload::FsWriteResp(r) => r,
        other => panic!("fs write ok: {other:?}"),
    };
    assert!(ok_write.ok);
    assert_eq!(
        fs::read_to_string(ws_dir.join("sub/hello.txt")).expect("read disk"),
        "v2 fresh"
    );

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn file_transfer_upload_resume_cancel_and_download() {
    let rt_dir = unique_test_dir("xfer-rt");
    let ws_dir = unique_test_dir("xfer-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_dir.clone());
    fs::create_dir_all(&ws_dir).expect("mkdir");

    let payload: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
    let expected_sha = sha256_hex(&payload);

    let (mux, ctrl, shutdown_tx, server) = spawn_daemon_with_inbound(&rt_dir, |_| async {}).await;
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();

    // 1. 传前 128KiB 后故意断流，验证不产生半截目标文件
    let mut s1 = mux
        .open_stream(StreamKind::FileTransfer, 1)
        .await
        .expect("open xfer 1");
    write_frame(
        &mut s1,
        &FileTransferInitReq {
            direction: "upload".into(),
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: "artifacts/big.bin".into(),
            total_bytes: payload.len() as u64,
            resume_offset: 0,
            expected_sha256: expected_sha.clone(),
            chunk_size: 65536,
            transfer_id: "tx-resume-01".into(),
        },
        &mut wbuf,
    )
    .await
    .expect("init1");
    let resp1: FileTransferInitResp = read_frame(&mut s1, &mut rbuf)
        .await
        .expect("resp1")
        .expect("resp1");
    assert!(resp1.accepted);
    assert_eq!(resp1.resume_offset, 0);

    for off in [0usize, 65536] {
        write_frame(
            &mut s1,
            &FileTransferChunk {
                offset: off as u64,
                data: payload[off..off + 65536].to_vec(),
                eof: false,
                cancel: false,
            },
            &mut wbuf,
        )
        .await
        .expect("chunk");
    }
    drop(s1);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!ws_dir.join("artifacts/big.bin").exists());

    // 2. 用同一 transfer_id 续传剩余 128KiB，服务端应返回 resume_offset = 131072
    let mut s2 = mux
        .open_stream(StreamKind::FileTransfer, 2)
        .await
        .expect("open xfer 2");
    write_frame(
        &mut s2,
        &FileTransferInitReq {
            direction: "upload".into(),
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: "artifacts/big.bin".into(),
            total_bytes: payload.len() as u64,
            resume_offset: 0,
            expected_sha256: expected_sha.clone(),
            chunk_size: 65536,
            transfer_id: "tx-resume-01".into(),
        },
        &mut wbuf,
    )
    .await
    .expect("init2");
    let resp2: FileTransferInitResp = read_frame(&mut s2, &mut rbuf)
        .await
        .expect("resp2")
        .expect("resp2");
    assert!(resp2.accepted);
    assert_eq!(resp2.resume_offset, 131_072);

    let mut off = resp2.resume_offset as usize;
    while off < payload.len() {
        let end = (off + 65536).min(payload.len());
        write_frame(
            &mut s2,
            &FileTransferChunk {
                offset: off as u64,
                data: payload[off..end].to_vec(),
                eof: end == payload.len(),
                cancel: false,
            },
            &mut wbuf,
        )
        .await
        .expect("chunk2");
        off = end;
    }
    let done: FileTransferDone = read_frame(&mut s2, &mut rbuf)
        .await
        .expect("done")
        .expect("done");
    assert!(done.ok, "{}", done.message);
    assert_eq!(done.sha256, expected_sha);
    assert_eq!(
        fs::read(ws_dir.join("artifacts/big.bin")).expect("target"),
        payload
    );

    // 3. 测试中途取消上传：清理 .part 且不留目标文件
    let mut s3 = mux
        .open_stream(StreamKind::FileTransfer, 3)
        .await
        .expect("open xfer 3");
    write_frame(
        &mut s3,
        &FileTransferInitReq {
            direction: "upload".into(),
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: "artifacts/cancelled.bin".into(),
            total_bytes: 128,
            resume_offset: 0,
            expected_sha256: String::new(),
            chunk_size: 64,
            transfer_id: "tx-cancel-01".into(),
        },
        &mut wbuf,
    )
    .await
    .expect("init3");
    let _resp3: FileTransferInitResp = read_frame(&mut s3, &mut rbuf)
        .await
        .expect("resp3")
        .expect("resp3");
    write_frame(
        &mut s3,
        &FileTransferChunk {
            offset: 0,
            data: Vec::new(),
            eof: false,
            cancel: true,
        },
        &mut wbuf,
    )
    .await
    .expect("cancel");
    let cancel_done: FileTransferDone = read_frame(&mut s3, &mut rbuf)
        .await
        .expect("cancel done")
        .expect("cancel done");
    assert!(!cancel_done.ok);
    assert!(!ws_dir.join("artifacts/cancelled.bin").exists());

    // 4. 分片下载断点校验（从 131072 起始续传下载后半段）
    let mut s4 = mux
        .open_stream(StreamKind::FileTransfer, 4)
        .await
        .expect("open download");
    write_frame(
        &mut s4,
        &FileTransferInitReq {
            direction: "download".into(),
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            rel_path: "artifacts/big.bin".into(),
            total_bytes: 0,
            resume_offset: 131_072,
            expected_sha256: String::new(),
            chunk_size: 65536,
            transfer_id: String::new(),
        },
        &mut wbuf,
    )
    .await
    .expect("init4");
    let dl_init: FileTransferInitResp = read_frame(&mut s4, &mut rbuf)
        .await
        .expect("dl init")
        .expect("dl init");
    assert!(dl_init.accepted);
    assert_eq!(dl_init.total_bytes, payload.len() as u64);
    assert_eq!(dl_init.sha256, expected_sha);

    let mut received = Vec::new();
    loop {
        let ch: FileTransferChunk = read_frame(&mut s4, &mut rbuf)
            .await
            .expect("dl chunk")
            .expect("dl chunk");
        received.extend_from_slice(&ch.data);
        if ch.eof {
            break;
        }
    }
    let dl_done: FileTransferDone = read_frame(&mut s4, &mut rbuf)
        .await
        .expect("dl done")
        .expect("dl done");
    assert!(dl_done.ok);
    assert_eq!(received, payload[131_072..]);

    drop(ctrl);
    drop(mux);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn stream_priority_prevents_control_head_of_line_blocking() {
    let rt_dir = unique_test_dir("prio-rt");
    let ws_dir = unique_test_dir("prio-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_dir.clone());
    fs::create_dir_all(&ws_dir).expect("mkdir");

    let blob = vec![0x5Au8; 4 * 1024 * 1024];
    fs::write(ws_dir.join("flood.bin"), &blob).expect("write 4MiB");

    let (mux, mut ctrl, shutdown_tx, server) =
        spawn_daemon_with_inbound(&rt_dir, |_| async {}).await;

    // 低优 1：4MiB 连续下载流
    let dl_mux = mux.clone();
    let ws_str = ws_dir.to_string_lossy().into_owned();
    let dl_task = tokio::spawn(async move {
        let mut s = dl_mux
            .open_stream(StreamKind::FileTransfer, 10)
            .await
            .expect("dl");
        let mut wbuf = Vec::new();
        let mut rbuf = Vec::new();
        write_frame(
            &mut s,
            &FileTransferInitReq {
                direction: "download".into(),
                workspace_root: ws_str,
                rel_path: "flood.bin".into(),
                total_bytes: 0,
                resume_offset: 0,
                expected_sha256: String::new(),
                chunk_size: 65536,
                transfer_id: String::new(),
            },
            &mut wbuf,
        )
        .await
        .expect("init");
        let _resp: FileTransferInitResp = read_frame(&mut s, &mut rbuf)
            .await
            .expect("resp")
            .expect("resp");
        loop {
            let ch: FileTransferChunk = read_frame(&mut s, &mut rbuf)
                .await
                .expect("ch")
                .expect("ch");
            if ch.eof {
                break;
            }
        }
        let _done: FileTransferDone = read_frame(&mut s, &mut rbuf)
            .await
            .expect("done")
            .expect("done");
    });

    // 低优 2：同时开 PTY 输出刷屏
    let mut pty = mux.open_stream(StreamKind::Pty, 0).await.expect("open pty");
    let mut pwbuf = Vec::new();
    let mut prbuf = Vec::new();
    write_frame(
        &mut pty,
        &PtyOpenReq {
            session_id: 0,
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            cols: 80,
            rows: 24,
            shell: String::new(),
        },
        &mut pwbuf,
    )
    .await
    .expect("pty open");
    let pty_resp: PtyOpenResp = read_frame(&mut pty, &mut prbuf)
        .await
        .expect("pty resp")
        .expect("pty resp");
    assert!(
        pty_resp.accepted,
        "PTY 打开失败: {:?}",
        pty_resp.error_message
    );
    let flood_cmd = if cfg!(windows) {
        b"for /L %i in (1,1,200) do @echo FLOOD_LINE_%i\r\n".to_vec()
    } else {
        b"for i in $(seq 1 200); do echo FLOOD_LINE_$i; done\n".to_vec()
    };
    write_frame(
        &mut pty,
        &PtyFrame {
            payload: Some(pty_frame::Payload::Input(flood_cmd)),
        },
        &mut pwbuf,
    )
    .await
    .expect("pty flood");

    // 并发高压低优流期间测量 20 次高优控制面 Ping RTT，并确认刷屏命令真的跑出输出。
    let ping_fut = async {
        let mut samples = Vec::with_capacity(20);
        let mut id = 0u64;
        for seq in 1..=20u64 {
            let t0 = Instant::now();
            let reply = rpc(
                &mut ctrl,
                &mut id,
                control_envelope::Payload::Ping(PingReq {
                    seq,
                    client_time_ms: seq,
                }),
            )
            .await;
            assert!(matches!(reply, control_envelope::Payload::Pong(_)));
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        samples
    };
    let flood_fut = async {
        let mut text = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !text.contains("FLOOD_LINE_200") {
            match timeout(
                Duration::from_millis(250),
                read_frame::<_, PtyFrame>(&mut pty, &mut prbuf),
            )
            .await
            {
                Ok(Ok(Some(frame))) => {
                    if let Some(pty_frame::Payload::Output(bytes)) = frame.payload {
                        text.push_str(&String::from_utf8_lossy(&bytes));
                    }
                }
                Ok(Ok(None)) | Ok(Err(_)) => break,
                Err(_) => {}
            }
        }
        (text.contains("FLOOD_LINE_200"), text)
    };
    let (mut samples, (saw_flood, flood_text)) = tokio::join!(ping_fut, flood_fut);
    assert!(
        saw_flood,
        "PTY 刷屏命令没有产出 FLOOD_LINE_200，命令没有真正执行"
    );
    assert!(
        !flood_text.contains("\x1b[6n"),
        "初始化光标查询不应转发给客户端: {flood_text:?}"
    );
    samples.sort_by(|a, b| a.total_cmp(b));
    let p95 = samples[(samples.len() as f64 * 0.95).floor() as usize];
    println!("M3_PRIORITY_CONTROL_UNDER_FLOOD p95_ms={p95:.2}");
    assert!(p95 < 50.0, "control P95 under flood too slow: {p95:.2}ms");

    dl_task.await.expect("dl task");
    drop(pty);
    drop(ctrl);
    drop(mux);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn bidirectional_port_forward_and_event_poll() {
    let rt_dir = unique_test_dir("pf-rt");
    let ws_dir = unique_test_dir("pf-ws");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_dir.clone());
    fs::create_dir_all(&ws_dir).expect("mkdir");

    // 远端目标 echo（供 local 正向转发连接）
    let remote_echo_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let remote_echo_port = remote_echo_listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = remote_echo_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 64];
                if let Ok(n) = s.read(&mut buf).await {
                    let _ = s.write_all(b"ECHO_LOCAL:").await;
                    let _ = s.write_all(&buf[..n]).await;
                }
            });
        }
    });

    // 本地客户端目标 echo（供 remote 反向转发经 yamux 入站连接）
    let local_echo_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let local_echo_port = local_echo_listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = local_echo_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 64];
                if let Ok(n) = s.read(&mut buf).await {
                    let _ = s.write_all(b"ECHO_REMOTE:").await;
                    let _ = s.write_all(&buf[..n]).await;
                }
            });
        }
    });

    // 客户端接收服务端反开的 PortForward 子流并桥接到 local_echo_port
    let (mux, mut ctrl, shutdown_tx, server) =
        spawn_daemon_with_inbound(&rt_dir, move |mut inbound| async move {
            let mut rbuf = Vec::new();
            let mut wbuf = Vec::new();
            let Ok(Some(hdr)) = read_frame::<_, StreamHeader>(&mut inbound, &mut rbuf).await else {
                return;
            };
            if hdr.kind != StreamKind::PortForward.as_u32() {
                return;
            }
            let Ok(Some(req)) = read_frame::<_, PortForwardOpenReq>(&mut inbound, &mut rbuf).await
            else {
                return;
            };
            let addr = format!("{}:{}", req.target_host, req.target_port);
            match TcpStream::connect(&addr).await {
                Ok(mut tcp) => {
                    let _ = write_frame(
                        &mut inbound,
                        &PortForwardOpenResp {
                            accepted: true,
                            error_message: String::new(),
                        },
                        &mut wbuf,
                    )
                    .await;
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut tcp).await;
                }
                Err(err) => {
                    let _ = write_frame(
                        &mut inbound,
                        &PortForwardOpenResp {
                            accepted: false,
                            error_message: err.to_string(),
                        },
                        &mut wbuf,
                    )
                    .await;
                }
            }
        })
        .await;

    let mut id = 0u64;
    // 1. 验证 local 正向转发
    let local_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::PortForwardReq(PortForwardReq {
            action: "add".into(),
            direction: "local".into(),
            bind_host: "127.0.0.1".into(),
            bind_port: 0,
            target_host: "127.0.0.1".into(),
            target_port: u32::from(remote_echo_port),
            id: "fwd-local".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::PortForwardResp(r) => r,
        other => panic!("local pf: {other:?}"),
    };
    assert!(local_resp.ok);

    let mut pf_stream = mux
        .open_stream(StreamKind::PortForward, 1)
        .await
        .expect("open pf");
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        &mut pf_stream,
        &PortForwardOpenReq {
            forward_id: "fwd-local".into(),
            target_host: "127.0.0.1".into(),
            target_port: u32::from(remote_echo_port),
        },
        &mut wbuf,
    )
    .await
    .expect("pf open");
    let pf_ack: PortForwardOpenResp = read_frame(&mut pf_stream, &mut rbuf)
        .await
        .expect("pf ack")
        .expect("pf ack");
    assert!(pf_ack.accepted);
    pf_stream.write_all(b"ping").await.expect("write");
    pf_stream.flush().await.expect("flush");
    let mut got = [0u8; 15];
    pf_stream
        .read_exact(&mut got)
        .await
        .expect("read local echo");
    assert_eq!(&got, b"ECHO_LOCAL:ping");

    // 2. 验证 remote 反向转发：服务端监听 -> 经 yamux 反开回本地
    let remote_resp = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::PortForwardReq(PortForwardReq {
            action: "add".into(),
            direction: "remote".into(),
            bind_host: "127.0.0.1".into(),
            bind_port: 0,
            target_host: "127.0.0.1".into(),
            target_port: u32::from(local_echo_port),
            id: "fwd-remote".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::PortForwardResp(r) => r,
        other => panic!("remote pf: {other:?}"),
    };
    assert!(remote_resp.ok);
    let remote_spec = remote_resp
        .forwards
        .iter()
        .find(|f| f.id == "fwd-remote")
        .expect("remote spec");
    assert!(remote_spec.bind_port > 0);

    let mut caller = TcpStream::connect(format!("127.0.0.1:{}", remote_spec.bind_port))
        .await
        .expect("connect server remote forward listener");
    caller.write_all(b"pong").await.expect("write");
    let mut got_rev = [0u8; 16];
    caller
        .read_exact(&mut got_rev)
        .await
        .expect("read remote echo");
    assert_eq!(&got_rev, b"ECHO_REMOTE:pong");

    // 3. 验证 EventPoll 按游标回放
    let ev_resp = match rpc(
        &mut ctrl,
        &mut id,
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
    assert!(ev_resp.latest_seq >= 2);
    assert!(ev_resp.events.iter().any(|e| e.kind == "port_forward_add"));

    let delta = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::EventPollReq(EventPollReq {
            since_seq: ev_resp.latest_seq,
            limit: 50,
        }),
    )
    .await
    {
        control_envelope::Payload::EventPollResp(r) => r,
        other => panic!("event poll delta: {other:?}"),
    };
    assert!(delta.events.is_empty());

    drop(ctrl);
    drop(mux);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}

#[tokio::test]
async fn lsp_batch2_ts_and_python_isolation_and_d65() {
    let rt_dir = unique_test_dir("lsp2-rt");
    let ws_ts = unique_test_dir("lsp2-ts");
    let ws_py = unique_test_dir("lsp2-py");
    let _c1 = DirCleanup(rt_dir.clone());
    let _c2 = DirCleanup(ws_ts.clone());
    let _c3 = DirCleanup(ws_py.clone());
    fs::create_dir_all(ws_ts.join(".harnix")).expect("ts dir");
    fs::create_dir_all(ws_py.join(".harnix")).expect("py dir");

    let mock_py = rt_dir.join("mock_lsp_batch2.py");
    fs::create_dir_all(&rt_dir).expect("rt dir");
    fs::write(
        &mock_py,
        r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

def read_msg():
    cl = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode("utf-8").strip()
        if s == "":
            break
        if s.lower().startswith("content-length:"):
            cl = int(s.split(":", 1)[1].strip())
    if cl is None:
        return None
    return json.loads(sys.stdin.buffer.read(cl).decode("utf-8"))

def send_msg(obj):
    data = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode("utf-8") + data)
    sys.stdout.buffer.flush()

last_uri = ""
while True:
    msg = read_msg()
    if msg is None:
        break
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "initialize":
        root = Path.cwd()
        (root / ".harnix" / "init_b2.json").write_text(json.dumps({
            "pid": os.getpid(),
            "init": params.get("initializationOptions", {})
        }))
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"definitionProvider": True}}})
    elif method == "textDocument/didOpen":
        last_uri = (params.get("textDocument") or {}).get("uri", "")
    elif method == "textDocument/definition":
        uri = (params.get("textDocument") or {}).get("uri", last_uri)
        send_msg({"jsonrpc": "2.0", "id": mid, "result": [{"uri": uri, "range": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 8}}}]})
    elif method == "textDocument/hover":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"contents": {"kind": "markdown", "value": "batch2 hover"}}})
    elif method == "workspace/symbol":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": [{"name": "RemoteSym", "kind": 12, "containerName": "mod", "location": {"uri": last_uri, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}}}}]})
    elif method == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": None})
"#,
    )
    .expect("write mock");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&mock_py, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let mock_script = if cfg!(windows) {
        let cmd = rt_dir.join("mock_lsp_batch2.cmd");
        fs::write(
            &cmd,
            "@echo off\r\npython \"%~dp0mock_lsp_batch2.py\" %*\r\n",
        )
        .expect("write mock wrapper");
        cmd
    } else {
        mock_py
    };

    // TS 默认未信任（D65），Python 显式信任
    fs::write(
        ws_ts.join(".harnix/config.toml"),
        format!("[lsp]\nts_server_path = {}\n", toml_path(&mock_script)),
    )
    .expect("cfg ts");
    fs::write(
        ws_py.join(".harnix/workspace.toml"),
        format!(
            "[lsp]\npython_server_path = {}\n[workspace]\ntrusted = true\n",
            toml_path(&mock_script)
        ),
    )
    .expect("cfg py");
    fs::write(ws_ts.join("app.ts"), "export const x = 1;\n").expect("app.ts");
    fs::write(ws_py.join("app.py"), "def greet():\n    return 1\n").expect("app.py");

    let (_mux, mut ctrl, shutdown_tx, server) =
        spawn_daemon_with_inbound(&rt_dir, |_| async {}).await;
    let mut id = 0u64;

    let ts_ens = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspEnsureReq(LspEnsureReq {
            workspace_root: ws_ts.to_string_lossy().into_owned(),
            language: "typescript".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspEnsureResp(r) => r,
        other => panic!("ts ensure: {other:?}"),
    };
    assert!(ts_ens.running);
    assert!(!ts_ens.trusted);

    let py_ens = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspEnsureReq(LspEnsureReq {
            workspace_root: ws_py.to_string_lossy().into_owned(),
            language: "python".into(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspEnsureResp(r) => r,
        other => panic!("py ensure: {other:?}"),
    };
    assert!(py_ens.running);
    assert!(py_ens.trusted);

    let ts_init: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(ws_ts.join(".harnix/init_b2.json")).expect("ts init"),
    )
    .expect("json");
    let py_init: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(ws_py.join(".harnix/init_b2.json")).expect("py init"),
    )
    .expect("json");
    assert_ne!(ts_init["pid"], py_init["pid"]);
    assert_eq!(ts_init["init"]["preferences"]["disableSuggestions"], true);
    assert_eq!(
        py_init["init"]["python"]["analysis"]["diagnosticMode"],
        "workspace"
    );

    let _ = rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspDocSyncReq(LspDocSyncReq {
            workspace_root: ws_ts.to_string_lossy().into_owned(),
            language: "ts".into(),
            file_path: "app.ts".into(),
            action: "open".into(),
            version: 1,
            text: "export const x = 1;\n".into(),
        }),
    )
    .await;

    let def = match rpc(
        &mut ctrl,
        &mut id,
        control_envelope::Payload::LspQueryReq(LspQueryReq {
            workspace_root: ws_ts.to_string_lossy().into_owned(),
            language: "ts".into(),
            kind: "definition".into(),
            file_path: "app.ts".into(),
            line: 0,
            col_utf16: 0,
            query: String::new(),
        }),
    )
    .await
    {
        control_envelope::Payload::LspQueryResp(r) => r,
        other => panic!("ts def: {other:?}"),
    };
    assert_eq!(def.locations[0].line, 2);

    drop(ctrl);
    let _ = shutdown_tx.send(());
    let _ = server.await;
}
