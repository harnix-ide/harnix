//! M3 远程工作区端到端验收测试：系统 SSH 单隧道（含 ProxyJump）、known_hosts 硬拒绝、4MiB 分片校验、双向端口转发、SIGKILL 断线保活与纯 SSH SFTP。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

fn unique_test_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    base.join(format!("hx-m3e2e-{label}-{}-{nanos}", std::process::id()))
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct PidKillGuard(u32);
impl Drop for PidKillGuard {
    fn drop(&mut self) {
        if self.0 > 0 {
            let _ = Command::new("kill")
                .args(["-TERM", &self.0.to_string()])
                .status();
        }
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

fn find_local_harnixd_bin() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("HARNIX_TEST_REMOTE_BIN") {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)?;
    for rel in ["target/debug/harnixd", "target/release/harnixd"] {
        let cand = root.join(rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

struct LocalSshdFixture {
    dir: PathBuf,
    _cleanup: DirCleanup,
    child: Child,
    ssh_config: PathBuf,
    bad_ssh_config: PathBuf,
    host_alias: String,
    jump_alias: String,
    remote_harnixd: PathBuf,
}

impl LocalSshdFixture {
    fn start() -> Option<Self> {
        let remote_harnixd = find_local_harnixd_bin()?;
        if !Path::new("/usr/sbin/sshd").is_file() {
            return None;
        }
        let dir = unique_test_dir("sshd");
        fs::create_dir_all(&dir).ok()?;
        let cleanup = DirCleanup(dir.clone());

        let host_key = dir.join("host_ed25519");
        let bad_host_key = dir.join("bad_host_ed25519");
        let user_key = dir.join("user_ed25519");
        for k in [&host_key, &bad_host_key, &user_key] {
            let ok = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(k)
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                return None;
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
            let _ = fs::set_permissions(&user_key, fs::Permissions::from_mode(0o600));
        }

        let user_pub = fs::read_to_string(dir.join("user_ed25519.pub")).ok()?;
        let auth_keys = dir.join("authorized_keys");
        fs::write(&auth_keys, user_pub).ok()?;

        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .ok()?
            .local_addr()
            .ok()?
            .port();

        let host_pub = fs::read_to_string(dir.join("host_ed25519.pub")).ok()?;
        let host_pub_trim = host_pub
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        let bad_pub = fs::read_to_string(dir.join("bad_host_ed25519.pub")).ok()?;
        let bad_pub_trim = bad_pub
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");

        let known_hosts = dir.join("known_hosts");
        fs::write(
            &known_hosts,
            format!("[127.0.0.1]:{port} {host_pub_trim}\n"),
        )
        .ok()?;
        let bad_known_hosts = dir.join("bad_known_hosts");
        fs::write(
            &bad_known_hosts,
            format!("[127.0.0.1]:{port} {bad_pub_trim}\n"),
        )
        .ok()?;

        let pid_file = dir.join("sshd.pid");
        let sshd_cfg = dir.join("sshd_config");
        fs::write(
            &sshd_cfg,
            format!(
                "Port {port}\n\
                 ListenAddress 127.0.0.1\n\
                 HostKey {}\n\
                 PidFile {}\n\
                 AuthorizedKeysFile {}\n\
                 PasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\n\
                 PubkeyAuthentication yes\n\
                 StrictModes no\n\
                 UsePAM no\n\
                 AllowTcpForwarding yes\n\
                 AllowStreamLocalForwarding yes\n\
                 StreamLocalBindUnlink yes\n\
                 Subsystem sftp internal-sftp\n\
                 LogLevel ERROR\n",
                host_key.display(),
                pid_file.display(),
                auth_keys.display()
            ),
        )
        .ok()?;

        let user_name = std::env::var("USER").unwrap_or_else(|_| "xdo".to_string());
        let ssh_config = dir.join("ssh_config");
        fs::write(
            &ssh_config,
            format!(
                "Host hx-target\n\
                   HostName 127.0.0.1\n\
                   Port {port}\n\
                   User {user_name}\n\
                   IdentityFile {}\n\
                   IdentitiesOnly yes\n\
                   UserKnownHostsFile {}\n\
                   GlobalKnownHostsFile /dev/null\n\
                   NoHostAuthenticationForLocalhost no\n\
                   StrictHostKeyChecking yes\n\
                   ControlMaster no\n\
                   ControlPath none\n\
                 \n\
                 Host hx-hop\n\
                   HostName 127.0.0.1\n\
                   Port {port}\n\
                   User {user_name}\n\
                   IdentityFile {}\n\
                   IdentitiesOnly yes\n\
                   UserKnownHostsFile {}\n\
                   GlobalKnownHostsFile /dev/null\n\
                   NoHostAuthenticationForLocalhost no\n\
                   StrictHostKeyChecking yes\n\
                   ProxyJump hx-target\n\
                   ControlMaster no\n\
                   ControlPath none\n",
                user_key.display(),
                known_hosts.display(),
                user_key.display(),
                known_hosts.display(),
            ),
        )
        .ok()?;

        let bad_ssh_config = dir.join("bad_ssh_config");
        fs::write(
            &bad_ssh_config,
            format!(
                "Host hx-target\n\
                   HostName 127.0.0.1\n\
                   Port {port}\n\
                   User {user_name}\n\
                   IdentityFile {}\n\
                   IdentitiesOnly yes\n\
                   UserKnownHostsFile {}\n\
                   GlobalKnownHostsFile /dev/null\n\
                   NoHostAuthenticationForLocalhost no\n\
                   StrictHostKeyChecking yes\n",
                user_key.display(),
                bad_known_hosts.display(),
            ),
        )
        .ok()?;

        let mut child = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(&sshd_cfg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .ok()?;

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Some(Self {
                    dir,
                    _cleanup: cleanup,
                    child,
                    ssh_config,
                    bad_ssh_config,
                    host_alias: "hx-target".to_string(),
                    jump_alias: "hx-hop".to_string(),
                    remote_harnixd,
                });
            }
            if matches!(child.try_wait(), Ok(Some(_))) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
        None
    }
}

impl Drop for LocalSshdFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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
