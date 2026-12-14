//! Track 3 客户端自动化验证基准（运行在宿主机，驱动系统 `ssh` 单隧道连远端 UDS）。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use futures::future::poll_fn;
use sha2::{Digest, Sha256};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};
use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use yamux::{Connection, Mode, Stream};

use crate::proto::{
    read_proto, write_proto, yamux_config, ControlReq, ControlResp, FileUpload, FileUploadAck,
    Hello, HelloAck, PtyInput, PtyOutput, StreamHeader, STREAM_CONTROL, STREAM_FILE_TRANSFER,
    STREAM_PTY,
};

pub struct BenchConfig {
    pub ssh_config: PathBuf,
    pub host: String,
    pub remote_socket: String,
    pub identity: PathBuf,
}

struct SshTunnelGuard {
    child: Child,
    local_sock: PathBuf,
}

impl SshTunnelGuard {
    async fn start(
        ssh_config: &Path,
        host: &str,
        remote_socket: &str,
        local_sock: &Path,
        extra_args: &[&str],
        extra_env: &[(&str, &str)],
        remove_env: &[&str],
    ) -> io::Result<Self> {
        if local_sock.exists() {
            let _ = fs::remove_file(local_sock);
        }
        let forward = format!("{}:{}", local_sock.display(), remote_socket);
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-N",
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
        ])
        .args(extra_args)
        .arg("-F")
        .arg(ssh_config)
        .arg("-L")
        .arg(&forward)
        .arg(host)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        for k in remove_env {
            cmd.env_remove(k);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }

        let child = cmd.spawn()?;
        let mut guard = Self {
            child,
            local_sock: local_sock.to_path_buf(),
        };

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = guard.child.try_wait()? {
                let mut err_buf = String::new();
                if let Some(mut se) = guard.child.stderr.take() {
                    use std::io::Read;
                    let _ = se.read_to_string(&mut err_buf);
                }
                return Err(io::Error::other(format!(
                    "ssh exited early ({status}): {}",
                    err_buf.trim()
                )));
            }
            if guard.local_sock.exists() && UnixStream::connect(&guard.local_sock).await.is_ok() {
                return Ok(guard);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for forwarded local UDS",
                ));
            }
            sleep(Duration::from_millis(2)).await;
        }
    }

    fn kill_and_cleanup(&mut self) {
        self.close_with_signal("-TERM");
    }

    fn force_kill_sigkill(&mut self) {
        self.close_with_signal("-KILL");
    }

    fn close_with_signal(&mut self, sig: &str) {
        if self.child.try_wait().ok().flatten().is_none() {
            let pid = self.child.id().to_string();
            let _ = Command::new("kill").args([sig, &pid]).status();
            let _ = self.child.wait();
        }
        if self.local_sock.exists() {
            let _ = fs::remove_file(&self.local_sock);
        }
    }
}

impl Drop for SshTunnelGuard {
    fn drop(&mut self) {
        self.kill_and_cleanup();
    }
}

struct YamuxClient {
    open_tx: mpsc::Sender<oneshot::Sender<yamux::Result<Stream>>>,
}

impl YamuxClient {
    async fn connect_uds(path: &Path) -> io::Result<Self> {
        let sock = UnixStream::connect(path).await?;
        let mut conn = Connection::new(sock.compat(), yamux_config(), Mode::Client);
        let (open_tx, mut open_rx) = mpsc::channel::<oneshot::Sender<yamux::Result<Stream>>>(32);

        tokio::spawn(async move {
            let mut pending: Vec<oneshot::Sender<yamux::Result<Stream>>> = Vec::new();
            let _ = poll_fn(|cx| {
                while let std::task::Poll::Ready(Some(reply)) = open_rx.poll_recv(cx) {
                    pending.push(reply);
                }
                while !pending.is_empty() {
                    match conn.poll_new_outbound(cx) {
                        std::task::Poll::Ready(res) => {
                            let reply = pending.remove(0);
                            let _ = reply.send(res);
                        }
                        std::task::Poll::Pending => break,
                    }
                }
                match conn.poll_next_inbound(cx) {
                    std::task::Poll::Ready(None) | std::task::Poll::Ready(Some(Err(_))) => {
                        std::task::Poll::Ready(())
                    }
                    _ => std::task::Poll::Pending,
                }
            })
            .await;
        });

        Ok(Self { open_tx })
    }

    async fn open_stream(
        &self,
        kind: u32,
        session_id: u64,
    ) -> io::Result<tokio_util::compat::Compat<Stream>> {
        let (tx, rx) = oneshot::channel();
        self.open_tx
            .send(tx)
            .await
            .map_err(|_| io::Error::other("yamux driver stopped"))?;
        let raw = rx
            .await
            .map_err(|_| io::Error::other("yamux open cancelled"))?
            .map_err(|e| io::Error::other(e.to_string()))?;
        let mut stream = raw.compat();
        let mut wbuf = Vec::with_capacity(64);
        write_proto(&mut stream, &StreamHeader { kind, session_id }, &mut wbuf).await?;
        Ok(stream)
    }
}

async fn do_control_hello_and_ping(
    client: &YamuxClient,
    client_id: &str,
    inspect_sshd: bool,
) -> io::Result<(HelloAck, ControlResp)> {
    let mut ctrl = client.open_stream(STREAM_CONTROL, 0).await?;
    let mut wbuf = Vec::with_capacity(256);
    let mut rbuf = Vec::with_capacity(1024);

    write_proto(
        &mut ctrl,
        &Hello {
            min_version: 1,
            max_version: 1,
            client_id: client_id.to_string(),
        },
        &mut wbuf,
    )
    .await?;
    let ack: HelloAck = read_proto(&mut ctrl, &mut rbuf)
        .await?
        .ok_or_else(|| io::Error::other("missing HelloAck"))?;
    if ack.chosen_version != 1 {
        return Err(io::Error::other(format!(
            "unexpected negotiated version: {}",
            ack.chosen_version
        )));
    }

    write_proto(
        &mut ctrl,
        &ControlReq {
            seq: 1,
            inspect_sshd,
        },
        &mut wbuf,
    )
    .await?;
    let resp: ControlResp = read_proto(&mut ctrl, &mut rbuf)
        .await?
        .ok_or_else(|| io::Error::other("missing ControlResp"))?;
    Ok((ack, resp))
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    let n = sorted.len();
    let idx = ((n as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(n - 1)]
}

async fn run_test1_connect_latency(cfg: &BenchConfig, tmp_dir: &Path) -> io::Result<()> {
    println!(
        "=== Test 1: Cold ssh UDS tunnel + yamux connect latency (10 runs, NFR-P4 < 2000ms) ==="
    );
    let mut samples = Vec::with_capacity(10);
    for i in 0..10 {
        let local_sock = tmp_dir.join(format!("t1-{i}.sock"));
        let t0 = Instant::now();
        let mut tunnel = SshTunnelGuard::start(
            &cfg.ssh_config,
            &cfg.host,
            &cfg.remote_socket,
            &local_sock,
            &["-o", "StrictHostKeyChecking=yes"],
            &[],
            &[],
        )
        .await?;
        let client = YamuxClient::connect_uds(&local_sock).await?;
        let (ack, _resp) = do_control_hello_and_ping(&client, "t1-cold", false).await?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "  run {:02}: {:7.2} ms (remote_server_pid={})",
            i + 1,
            ms,
            ack.server_pid
        );
        samples.push(ms);
        tunnel.kill_and_cleanup();
        sleep(Duration::from_millis(80)).await;
    }

    let mut sorted = samples.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = percentile_ms(&sorted, 0.50);
    let p95 = percentile_ms(&sorted, 0.95);
    println!(
        "  Summary: min={:.2}ms  median={:.2}ms  P95={:.2}ms  max={:.2}ms",
        sorted[0],
        median,
        p95,
        sorted[sorted.len() - 1]
    );
    if p95 >= 2000.0 {
        return Err(io::Error::other(format!(
            "Test 1 failed: P95={p95:.2}ms >= 2000ms"
        )));
    }
    Ok(())
}

async fn run_test2_multiplex_and_sshd(cfg: &BenchConfig, tmp_dir: &Path) -> io::Result<()> {
    println!("\n=== Test 2: Single ssh tunnel carrying Control + PTY + 4MiB FileTransfer ===");
    let local_sock = tmp_dir.join("t2-multiplex.sock");
    let mut tunnel = SshTunnelGuard::start(
        &cfg.ssh_config,
        &cfg.host,
        &cfg.remote_socket,
        &local_sock,
        &["-o", "StrictHostKeyChecking=yes"],
        &[],
        &[],
    )
    .await?;

    let client = YamuxClient::connect_uds(&local_sock).await?;
    let mut ctrl = client.open_stream(STREAM_CONTROL, 0).await?;
    let mut wbuf = Vec::with_capacity(256);
    let mut rbuf = Vec::with_capacity(4096);
    write_proto(
        &mut ctrl,
        &Hello {
            min_version: 1,
            max_version: 1,
            client_id: "t2-multiplex".to_string(),
        },
        &mut wbuf,
    )
    .await?;
    let _ack: HelloAck = read_proto(&mut ctrl, &mut rbuf)
        .await?
        .ok_or_else(|| io::Error::other("missing HelloAck"))?;

    let mut pty_stream = client.open_stream(STREAM_PTY, 10).await?;
    let mut file_stream = client.open_stream(STREAM_FILE_TRANSFER, 0).await?;

    let payload = vec![0x5Au8; 4 * 1024 * 1024];
    let mut hasher = Sha256::new();
    hasher.update(&payload);
    let expected_sha = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();

    let file_fut = async {
        let t0 = Instant::now();
        let mut fw = Vec::with_capacity(payload.len() + 64);
        let mut fr = Vec::with_capacity(256);
        write_proto(
            &mut file_stream,
            &FileUpload {
                name: "blob-4mib.bin".to_string(),
                data: payload,
            },
            &mut fw,
        )
        .await?;
        let ack: FileUploadAck = read_proto(&mut file_stream, &mut fr)
            .await?
            .ok_or_else(|| io::Error::other("missing FileUploadAck"))?;
        Ok::<_, io::Error>((ack, t0.elapsed().as_secs_f64() * 1000.0))
    };

    let pty_fut = async {
        let mut pw = Vec::with_capacity(256);
        let mut pr = Vec::with_capacity(4096);
        let _init: PtyOutput = read_proto(&mut pty_stream, &mut pr)
            .await?
            .ok_or_else(|| io::Error::other("missing initial PtyOutput"))?;
        write_proto(
            &mut pty_stream,
            &PtyInput {
                data: b"tty\necho MULTIPLEX_PTY_OK=$$\n".to_vec(),
            },
            &mut pw,
        )
        .await?;
        let mut collected = String::new();
        let wait_res = timeout(Duration::from_secs(5), async {
            while extract_pid(&collected, "MULTIPLEX_PTY_OK=").is_none() {
                if let Some(msg) = read_proto::<_, PtyOutput>(&mut pty_stream, &mut pr).await? {
                    collected.push_str(&String::from_utf8_lossy(&msg.data));
                } else {
                    break;
                }
            }
            Ok::<_, io::Error>(())
        })
        .await;
        wait_res.map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("pty timeout; collected={collected:?}"),
            )
        })??;
        Ok::<_, io::Error>(collected)
    };

    let ctrl_fut = async {
        let mut last_resp = None;
        for seq in 1..=20u64 {
            write_proto(
                &mut ctrl,
                &ControlReq {
                    seq,
                    inspect_sshd: seq == 10,
                },
                &mut wbuf,
            )
            .await?;
            let resp: ControlResp = read_proto(&mut ctrl, &mut rbuf)
                .await?
                .ok_or_else(|| io::Error::other("missing ControlResp"))?;
            if seq == 10 {
                last_resp = Some(resp);
            }
        }
        Ok::<_, io::Error>(last_resp.unwrap())
    };

    let ((file_ack, file_ms), pty_out, ctrl_resp) = tokio::try_join!(file_fut, pty_fut, ctrl_fut)?;
    println!(
        "  FileTransfer: {} bytes in {:.2} ms, sha256={} (match={})",
        file_ack.bytes,
        file_ms,
        file_ack.sha256_hex,
        file_ack.sha256_hex == expected_sha
    );
    if file_ack.sha256_hex != expected_sha {
        return Err(io::Error::other("file sha256 mismatch"));
    }
    let clean_pty: Vec<&str> = pty_out
        .lines()
        .filter(|l| l.contains("/dev/pts/") || l.contains("MULTIPLEX_PTY_OK="))
        .collect();
    println!("  PTY output lines: {:?}", clean_pty);
    println!(
        "  Control 20 reqs OK; mid-flight InspectSshd sshd_active_sessions={}:",
        ctrl_resp.sshd_session_count
    );
    for line in &ctrl_resp.sshd_lines {
        println!("    {line}");
    }

    if ctrl_resp.sshd_session_count != 1 {
        return Err(io::Error::other(format!(
            "expected exactly 1 active sshd session during multiplex test, got {}",
            ctrl_resp.sshd_session_count
        )));
    }

    tunnel.kill_and_cleanup();
    Ok(())
}

async fn run_test3_known_hosts_rejection(cfg: &BenchConfig, tmp_dir: &Path) -> io::Result<()> {
    println!("\n=== Test 3: known_hosts host-key mismatch hard rejection ===");
    let fake_key_path = tmp_dir.join("fake_host_key");
    if fake_key_path.exists() {
        let _ = fs::remove_file(&fake_key_path);
    }
    let pub_path = tmp_dir.join("fake_host_key.pub");
    if pub_path.exists() {
        let _ = fs::remove_file(&pub_path);
    }

    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&fake_key_path)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("ssh-keygen failed"));
    }
    let fake_pub = fs::read_to_string(&pub_path)?;
    let parts: Vec<&str> = fake_pub.split_whitespace().collect();
    if parts.len() < 2 {
        return Err(io::Error::other("unexpected ssh-keygen pub output"));
    }

    // Read resolved HostName + Port from `ssh -G -F <cfg> <host>`
    let g_out = Command::new("ssh")
        .args(["-G", "-F"])
        .arg(&cfg.ssh_config)
        .arg(&cfg.host)
        .output()?;
    let g_text = String::from_utf8_lossy(&g_out.stdout);
    let mut resolved_host = "127.0.0.1".to_string();
    let mut resolved_port = "22".to_string();
    let mut check_host_ip = false;
    for line in g_text.lines() {
        if let Some(v) = line.strip_prefix("hostname ") {
            resolved_host = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("port ") {
            resolved_port = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("checkhostip ") {
            check_host_ip = v.trim() == "yes";
        }
    }
    let _ = check_host_ip;

    let tampered_kh = tmp_dir.join("tampered_known_hosts");
    let host_entry = if resolved_port == "22" {
        resolved_host.clone()
    } else {
        format!("[{resolved_host}]:{resolved_port}")
    };
    fs::write(
        &tampered_kh,
        format!("{host_entry} {} {}\n", parts[0], parts[1]),
    )?;

    let local_sock = tmp_dir.join("t3-reject.sock");
    let forward = format!("{}:{}", local_sock.display(), cfg.remote_socket);
    let out = Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "NoHostAuthenticationForLocalhost=no",
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
        ])
        .arg(format!("UserKnownHostsFile={}", tampered_kh.display()))
        .arg("-F")
        .arg(&cfg.ssh_config)
        .args(["-N", "-T"])
        .arg("-L")
        .arg(&forward)
        .arg(&cfg.host)
        .output()?;

    let stderr = String::from_utf8_lossy(&out.stderr);
    println!(
        "  exit_code={:?}, local_sock_exists={}",
        out.status.code(),
        local_sock.exists()
    );
    for line in stderr.lines().take(8) {
        println!("  ssh stderr: {line}");
    }
    if out.status.success() || local_sock.exists() {
        return Err(io::Error::other(
            "Test 3 failed: tampered host key was NOT rejected!",
        ));
    }
    if !stderr.contains("IDENTIFICATION HAS CHANGED")
        && !stderr.contains("Host key verification failed")
    {
        return Err(io::Error::other("Test 3 failed: unexpected ssh stderr"));
    }
    println!("  Readable client message: 远端主机公钥与 known_hosts 记录不匹配，连接已被硬拒绝（防中间人攻击）。");
    Ok(())
}

async fn run_test4_agent_and_proxyjump(cfg: &BenchConfig, tmp_dir: &Path) -> io::Result<()> {
    println!("\n=== Test 4: ssh-agent auth & ProxyJump ===");

    // 4a. ssh-agent with IdentityFile=none
    let agent_out = Command::new("ssh-agent").arg("-s").output()?;
    let agent_text = String::from_utf8_lossy(&agent_out.stdout);
    let mut sock_val = String::new();
    let mut pid_val = String::new();
    for line in agent_text.lines() {
        if let Some(rest) = line.strip_prefix("SSH_AUTH_SOCK=") {
            if let Some(v) = rest.split(';').next() {
                sock_val = v.to_string();
            }
        } else if let Some(rest) = line.strip_prefix("SSH_AGENT_PID=") {
            if let Some(v) = rest.split(';').next() {
                pid_val = v.to_string();
            }
        }
    }
    if sock_val.is_empty() || pid_val.is_empty() {
        return Err(io::Error::other("failed to start isolated ssh-agent"));
    }

    let add_status = Command::new("ssh-add")
        .env("SSH_AUTH_SOCK", &sock_val)
        .arg(&cfg.identity)
        .status()?;
    if !add_status.success() {
        let _ = Command::new("kill").arg(&pid_val).status();
        return Err(io::Error::other("ssh-add failed"));
    }

    let local_sock_agent = tmp_dir.join("t4-agent.sock");
    let t0 = Instant::now();
    let agent_res = async {
        let mut tunnel = SshTunnelGuard::start(
            &cfg.ssh_config,
            &cfg.host,
            &cfg.remote_socket,
            &local_sock_agent,
            &[
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "IdentityFile=none",
                "-o",
                "IdentitiesOnly=no",
            ],
            &[("SSH_AUTH_SOCK", &sock_val)],
            &["SSH_AGENT_PID"],
        )
        .await?;
        let client = YamuxClient::connect_uds(&local_sock_agent).await?;
        let (ack, resp) = do_control_hello_and_ping(&client, "t4-agent", false).await?;
        tunnel.kill_and_cleanup();
        Ok::<_, io::Error>((ack, resp, t0.elapsed().as_secs_f64() * 1000.0))
    }
    .await;
    let _ = Command::new("kill").arg(&pid_val).status();
    let (ack_a, resp_a, ms_a) = agent_res?;
    println!(
        "  ssh-agent (IdentityFile=none): OK in {:.2} ms (server_pid={}, seq={})",
        ms_a, ack_a.server_pid, resp_a.seq
    );

    // 4b. ProxyJump via `cfg.host` -> localhost:22 on VM
    let user_out = Command::new("ssh")
        .args(["-G", "-F"])
        .arg(&cfg.ssh_config)
        .arg(&cfg.host)
        .output()?;
    let mut remote_user = String::new();
    for line in String::from_utf8_lossy(&user_out.stdout).lines() {
        if let Some(v) = line.strip_prefix("user ") {
            remote_user = v.trim().to_string();
            break;
        }
    }
    if remote_user.is_empty() {
        return Err(io::Error::other("could not resolve ssh User from config"));
    }

    let vm_host_key_out = Command::new("ssh")
        .args(["-F"])
        .arg(&cfg.ssh_config)
        .arg(&cfg.host)
        .arg("cat /etc/ssh/ssh_host_ed25519_key.pub")
        .output()?;
    if !vm_host_key_out.status.success() {
        return Err(io::Error::other(
            "failed to read VM ssh_host_ed25519_key.pub",
        ));
    }
    let vm_pubkey = String::from_utf8_lossy(&vm_host_key_out.stdout);
    let pk_parts: Vec<&str> = vm_pubkey.split_whitespace().collect();
    if pk_parts.len() < 2 {
        return Err(io::Error::other("unexpected VM ed25519 host key"));
    }

    let jump_kh = tmp_dir.join("jump_known_hosts");
    fs::write(
        &jump_kh,
        format!("127.0.0.1 {} {}\n", pk_parts[0], pk_parts[1]),
    )?;

    let jump_cfg = tmp_dir.join("jump_ssh_config");
    let cfg_body = format!(
        "Include {}\n\nHost harnix-jump-target\n  HostName 127.0.0.1\n  Port 22\n  User {}\n  IdentityFile {}\n  IdentitiesOnly yes\n  ProxyJump {}\n  StrictHostKeyChecking yes\n  UserKnownHostsFile {}\n",
        cfg.ssh_config.display(),
        remote_user,
        cfg.identity.display(),
        cfg.host,
        jump_kh.display()
    );
    fs::write(&jump_cfg, cfg_body)?;

    let local_sock_jump = tmp_dir.join("t4-jump.sock");
    let t1 = Instant::now();
    let mut tunnel = SshTunnelGuard::start(
        &jump_cfg,
        "harnix-jump-target",
        &cfg.remote_socket,
        &local_sock_jump,
        &[],
        &[],
        &[],
    )
    .await?;
    let client = YamuxClient::connect_uds(&local_sock_jump).await?;
    let (ack_j, resp_j) = do_control_hello_and_ping(&client, "t4-proxyjump", false).await?;
    let ms_j = t1.elapsed().as_secs_f64() * 1000.0;
    println!(
        "  ProxyJump ({} -> 127.0.0.1:22): OK in {:.2} ms (server_pid={}, seq={})",
        cfg.host, ms_j, ack_j.server_pid, resp_j.seq
    );
    tunnel.kill_and_cleanup();
    Ok(())
}

async fn run_test5_reconnect_pty_survival(cfg: &BenchConfig, tmp_dir: &Path) -> io::Result<()> {
    println!("\n=== Test 5: Kill ssh tunnel (SIGKILL) -> reconnect -> remote PTY survived ===");

    // Session 1: spawn PTY id=1, set env var, capture BEFORE_PID
    let local_sock_1 = tmp_dir.join("t5-run1.sock");
    let mut tunnel1 = SshTunnelGuard::start(
        &cfg.ssh_config,
        &cfg.host,
        &cfg.remote_socket,
        &local_sock_1,
        &["-o", "StrictHostKeyChecking=yes"],
        &[],
        &[],
    )
    .await?;

    let client1 = YamuxClient::connect_uds(&local_sock_1).await?;
    let _ = do_control_hello_and_ping(&client1, "t5-conn1", false).await?;
    let mut pty1 = client1.open_stream(STREAM_PTY, 1).await?;
    let mut pw = Vec::with_capacity(256);
    let mut pr = Vec::with_capacity(4096);

    let init1: PtyOutput = read_proto(&mut pty1, &mut pr)
        .await?
        .ok_or_else(|| io::Error::other("missing init1 PtyOutput"))?;
    let bridge_pid_1 = init1.bridge_pid;

    write_proto(
        &mut pty1,
        &PtyInput {
            data: b"export HARNIX_SURVIVE=track3_ok_42\ntty\necho BEFORE_PID=$$\n".to_vec(),
        },
        &mut pw,
    )
    .await?;

    let mut out1 = String::new();
    let pid_before = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(msg) = read_proto::<_, PtyOutput>(&mut pty1, &mut pr).await? {
                out1.push_str(&String::from_utf8_lossy(&msg.data));
                if let Some(pid) = extract_pid(&out1, "BEFORE_PID=") {
                    return Ok::<u32, io::Error>(pid);
                }
            } else {
                return Err(io::Error::other("pty1 closed early"));
            }
        }
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "timeout waiting BEFORE_PID"))??;

    let tty_line = extract_pts_path(&out1).unwrap_or_default();
    println!(
        "  Before disconnect: tty={} bridge_pid={} bash_pid={}",
        tty_line, bridge_pid_1, pid_before
    );

    // Force-kill SSH tunnel #1
    tunnel1.force_kill_sigkill();
    println!("  Killed ssh tunnel #1 with SIGKILL; sleeping 2s...");
    sleep(Duration::from_secs(2)).await;

    // Session 2: new SSH tunnel, reattach PTY id=1
    let local_sock_2 = tmp_dir.join("t5-run2.sock");
    let mut tunnel2 = SshTunnelGuard::start(
        &cfg.ssh_config,
        &cfg.host,
        &cfg.remote_socket,
        &local_sock_2,
        &["-o", "StrictHostKeyChecking=yes"],
        &[],
        &[],
    )
    .await?;

    let client2 = YamuxClient::connect_uds(&local_sock_2).await?;
    let _ = do_control_hello_and_ping(&client2, "t5-conn2", false).await?;
    let mut pty2 = client2.open_stream(STREAM_PTY, 1).await?;

    let init2: PtyOutput = read_proto(&mut pty2, &mut pr)
        .await?
        .ok_or_else(|| io::Error::other("missing init2 PtyOutput"))?;
    let bridge_pid_2 = init2.bridge_pid;

    write_proto(
        &mut pty2,
        &PtyInput {
            data: b"echo AFTER_VAL=$HARNIX_SURVIVE AFTER_PID=$$\n".to_vec(),
        },
        &mut pw,
    )
    .await?;

    let mut out2 = String::new();
    let pid_after = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(msg) = read_proto::<_, PtyOutput>(&mut pty2, &mut pr).await? {
                out2.push_str(&String::from_utf8_lossy(&msg.data));
                if let Some(pid) = extract_pid(&out2, "AFTER_VAL=track3_ok_42 AFTER_PID=") {
                    return Ok::<u32, io::Error>(pid);
                }
            } else {
                return Err(io::Error::other("pty2 closed early"));
            }
        }
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "timeout waiting AFTER_PID"))??;

    println!(
        "  After reconnect:   HARNIX_SURVIVE=track3_ok_42 bridge_pid={} bash_pid={}",
        bridge_pid_2, pid_after
    );
    tunnel2.kill_and_cleanup();

    if pid_before != pid_after || bridge_pid_1 != bridge_pid_2 {
        return Err(io::Error::other(format!(
            "PTY did not survive: before=({bridge_pid_1},{pid_before}) after=({bridge_pid_2},{pid_after})"
        )));
    }
    Ok(())
}

fn extract_pts_path(text: &str) -> Option<String> {
    let idx = text.find("/dev/pts/")?;
    let tail = &text[idx..];
    let path: String = tail
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '/')
        .collect();
    Some(path)
}

fn extract_pid(text: &str, prefix: &str) -> Option<u32> {
    for line in text.lines() {
        if let Some((_, rest)) = line.split_once(prefix) {
            let digits: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                if let Ok(pid) = digits.parse::<u32>() {
                    return Some(pid);
                }
            }
        }
    }
    None
}

fn build_strict_ssh_config(cfg: &BenchConfig, tmp_dir: &Path) -> io::Result<BenchConfig> {
    let g_out = Command::new("ssh")
        .args(["-G", "-F"])
        .arg(&cfg.ssh_config)
        .arg(&cfg.host)
        .output()?;
    let mut hostname = "127.0.0.1".to_string();
    let mut port = "22".to_string();
    let mut user = String::new();
    for line in String::from_utf8_lossy(&g_out.stdout).lines() {
        if let Some(v) = line.strip_prefix("hostname ") {
            hostname = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("port ") {
            port = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("user ") {
            user = v.trim().to_string();
        }
    }

    let vm_key_out = Command::new("ssh")
        .args(["-F"])
        .arg(&cfg.ssh_config)
        .args(["-o", "ControlMaster=no", "-o", "ControlPath=none"])
        .arg(&cfg.host)
        .arg("cat /etc/ssh/ssh_host_ed25519_key.pub")
        .output()?;
    if !vm_key_out.status.success() {
        return Err(io::Error::other("failed to fetch VM ed25519 host key"));
    }
    let vm_pub = String::from_utf8_lossy(&vm_key_out.stdout);
    let parts: Vec<&str> = vm_pub.split_whitespace().collect();
    if parts.len() < 2 {
        return Err(io::Error::other("unexpected VM ed25519 host key format"));
    }
    let host_entry = if port == "22" {
        hostname.clone()
    } else {
        format!("[{hostname}]:{port}")
    };
    let valid_kh = tmp_dir.join("valid_known_hosts");
    fs::write(
        &valid_kh,
        format!("{host_entry} {} {}\n", parts[0], parts[1]),
    )?;

    let strict_cfg_path = tmp_dir.join("strict_ssh_config");
    let body = format!(
        "Host {}\n  Hostname {}\n  Port {}\n  User {}\n  IdentityFile \"{}\"\n  IdentitiesOnly yes\n  StrictHostKeyChecking yes\n  NoHostAuthenticationForLocalhost no\n  UserKnownHostsFile \"{}\"\n  GlobalKnownHostsFile /dev/null\n  BatchMode yes\n  ControlMaster no\n  ControlPath none\n  Compression no\n  GSSAPIAuthentication no\n",
        cfg.host,
        hostname,
        port,
        user,
        cfg.identity.display(),
        valid_kh.display(),
    );
    fs::write(&strict_cfg_path, body)?;

    Ok(BenchConfig {
        ssh_config: strict_cfg_path,
        host: cfg.host.clone(),
        remote_socket: cfg.remote_socket.clone(),
        identity: cfg.identity.clone(),
    })
}

pub async fn run_bench(cfg: BenchConfig) -> io::Result<()> {
    let tmp_dir = std::env::temp_dir().join(format!("harnix-track3-bench-{}", std::process::id()));
    fs::create_dir_all(&tmp_dir)?;

    let strict_cfg = build_strict_ssh_config(&cfg, &tmp_dir)?;

    let res = async {
        run_test1_connect_latency(&strict_cfg, &tmp_dir).await?;
        run_test2_multiplex_and_sshd(&strict_cfg, &tmp_dir).await?;
        run_test3_known_hosts_rejection(&strict_cfg, &tmp_dir).await?;
        run_test4_agent_and_proxyjump(&strict_cfg, &tmp_dir).await?;
        run_test5_reconnect_pty_survival(&strict_cfg, &tmp_dir).await?;
        Ok::<(), io::Error>(())
    }
    .await;

    let _ = fs::remove_dir_all(&tmp_dir);
    res
}
