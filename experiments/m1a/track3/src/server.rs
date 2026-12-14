//! Track 3 远端服务端原型（运行在 Linux VM 上，监听 `0600` UDS，复用 `yamux` + protobuf）。

use std::collections::{HashMap, VecDeque};
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use futures::future::poll_fn;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, Mutex};
use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use yamux::{Connection, Mode, Stream};

use crate::proto::{
    read_proto, write_proto, yamux_config, ControlReq, ControlResp, FileUpload, FileUploadAck,
    Hello, HelloAck, PtyInput, PtyOutput, StreamHeader, STREAM_CONTROL, STREAM_FILE_TRANSFER,
    STREAM_PTY,
};

const MAX_BACKLOG_BYTES: usize = 64 * 1024;

const PTY_BRIDGE_PY: &str = r#"
import os, pty, select, subprocess, sys

master, slave = pty.openpty()
env = os.environ.copy()
env["TERM"] = "xterm-256color"
proc = subprocess.Popen(
    ["/bin/bash", "--norc", "--noprofile"],
    stdin=slave,
    stdout=slave,
    stderr=slave,
    preexec_fn=os.setsid,
    close_fds=True,
    env=env,
)
os.close(slave)

in_fd = sys.stdin.fileno()
out_fd = sys.stdout.fileno()
os.set_blocking(master, False)
os.set_blocking(in_fd, False)

while True:
    rlist = [master]
    if in_fd is not None:
        rlist.append(in_fd)
    readable, _, _ = select.select(rlist, [], [], 0.2)
    if in_fd is not None and in_fd in readable:
        try:
            data = os.read(in_fd, 4096)
            if not data:
                in_fd = None
            else:
                os.write(master, data)
        except BlockingIOError:
            pass
    if master in readable:
        try:
            data = os.read(master, 4096)
        except OSError:
            break
        if not data:
            break
        os.write(out_fd, data)
    if proc.poll() is not None and master not in readable:
        break
"#;

pub struct PtySession {
    bridge_pid: u32,
    stdin: Mutex<ChildStdin>,
    output_tx: broadcast::Sender<Vec<u8>>,
    backlog: Arc<Mutex<VecDeque<u8>>>,
    _child: Mutex<Child>,
}

impl PtySession {
    fn spawn() -> io::Result<Arc<Self>> {
        let mut child = Command::new("python3")
            .arg("-u")
            .arg("-c")
            .arg(PTY_BRIDGE_PY)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;

        let bridge_pid = child.id().unwrap_or(0);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing pty stdin"))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing pty stdout"))?;

        let (output_tx, _) = broadcast::channel::<Vec<u8>>(256);
        let backlog = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_BACKLOG_BYTES)));

        let session = Arc::new(Self {
            bridge_pid,
            stdin: Mutex::new(stdin),
            output_tx: output_tx.clone(),
            backlog: Arc::clone(&backlog),
            _child: Mutex::new(child),
        });

        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stdout.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = buf[..n].to_vec();
                        {
                            let mut q = backlog.lock().await;
                            for &b in &chunk {
                                if q.len() >= MAX_BACKLOG_BYTES {
                                    q.pop_front();
                                }
                                q.push_back(b);
                            }
                        }
                        let _ = output_tx.send(chunk);
                    }
                }
            }
        });

        Ok(session)
    }

    async fn write_bytes(&self, data: &[u8]) -> io::Result<()> {
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(data).await?;
        stdin.flush().await
    }

    async fn subscribe(&self) -> (Vec<u8>, broadcast::Receiver<Vec<u8>>) {
        let q = self.backlog.lock().await;
        let rx = self.output_tx.subscribe();
        let snapshot: Vec<u8> = q.iter().copied().collect();
        (snapshot, rx)
    }
}

#[derive(Default)]
pub struct PtyManager {
    sessions: Mutex<HashMap<u64, Arc<PtySession>>>,
}

impl PtyManager {
    async fn get_or_create(&self, session_id: u64) -> io::Result<Arc<PtySession>> {
        let mut map = self.sessions.lock().await;
        if let Some(existing) = map.get(&session_id) {
            return Ok(Arc::clone(existing));
        }
        let created = PtySession::spawn()?;
        map.insert(session_id, Arc::clone(&created));
        Ok(created)
    }
}

pub async fn run_server(socket_path: &Path) -> io::Result<()> {
    if socket_path.exists() {
        fs::remove_file(socket_path)?;
    }
    let listener = UnixListener::bind(socket_path)?;
    fs::set_permissions(socket_path, Permissions::from_mode(0o600))?;
    let meta = fs::metadata(socket_path)?;
    let mode = meta.permissions().mode() & 0o777;
    eprintln!(
        "[server] listening on {} (mode {:04o}, pid={})",
        socket_path.display(),
        mode,
        std::process::id()
    );

    let pty_mgr = Arc::new(PtyManager::default());
    loop {
        let (socket, _) = listener.accept().await?;
        let pty_mgr = Arc::clone(&pty_mgr);
        tokio::spawn(async move {
            if let Err(err) = handle_connection(socket, pty_mgr).await {
                eprintln!("[server] connection ended: {err}");
            }
        });
    }
}

async fn handle_connection(socket: UnixStream, pty_mgr: Arc<PtyManager>) -> io::Result<()> {
    let mut conn = Connection::new(socket.compat(), yamux_config(), Mode::Server);
    while let Some(res) = poll_fn(|cx| conn.poll_next_inbound(cx)).await {
        let raw_stream = match res {
            Ok(s) => s,
            Err(err) => return Err(io::Error::other(err.to_string())),
        };
        let pty_mgr = Arc::clone(&pty_mgr);
        tokio::spawn(async move {
            if let Err(err) = handle_stream(raw_stream, pty_mgr).await {
                eprintln!("[server] stream error: {err}");
            }
        });
    }
    Ok(())
}

async fn handle_stream(raw_stream: Stream, pty_mgr: Arc<PtyManager>) -> io::Result<()> {
    let mut stream = raw_stream.compat();
    let mut rbuf = Vec::with_capacity(8192);
    let mut wbuf = Vec::with_capacity(8192);

    let Some(hdr) = read_proto::<_, StreamHeader>(&mut stream, &mut rbuf).await? else {
        return Ok(());
    };

    match hdr.kind {
        STREAM_CONTROL => handle_control(&mut stream, &mut rbuf, &mut wbuf).await,
        STREAM_PTY => {
            let session = pty_mgr.get_or_create(hdr.session_id).await?;
            handle_pty(stream, session).await
        }
        STREAM_FILE_TRANSFER => handle_file(&mut stream, &mut rbuf, &mut wbuf).await,
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown stream kind: {other}"),
        )),
    }
}

async fn handle_control<S>(stream: &mut S, rbuf: &mut Vec<u8>, wbuf: &mut Vec<u8>) -> io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(hello) = read_proto::<_, Hello>(stream, rbuf).await? else {
        return Ok(());
    };
    let chosen_version = if hello.min_version <= 1 && hello.max_version >= 1 {
        1
    } else {
        0
    };
    let ack = HelloAck {
        chosen_version,
        server_pid: std::process::id(),
    };
    write_proto(stream, &ack, wbuf).await?;
    if chosen_version == 0 {
        return Ok(());
    }

    while let Some(req) = read_proto::<_, ControlReq>(stream, rbuf).await? {
        let (count, lines) = if req.inspect_sshd {
            collect_sshd_connections().await
        } else {
            (0, Vec::new())
        };
        let resp = ControlResp {
            seq: req.seq,
            sshd_session_count: count,
            sshd_lines: lines,
        };
        write_proto(stream, &resp, wbuf).await?;
    }
    Ok(())
}

async fn collect_sshd_connections() -> (u32, Vec<String>) {
    let mut lines = Vec::new();
    let mut session_count = 0u32;

    let ps_out = Command::new("sh")
        .args([
            "-c",
            "ps -eo pid,ppid,user,args | grep -E 'sshd(-session)?: ' | grep -v grep",
        ])
        .output()
        .await;
    if let Ok(out) = ps_out {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Count authenticated user session workers (e.g. `sshd-session: xdo` for `-N`
            // tunnels or `sshd-session: xdo@notty`), excluding `[priv]`, `[accepted]`, and listener.
            if trimmed.contains("sshd-session: ")
                && !trimmed.contains("[priv]")
                && !trimmed.contains("[accepted]")
            {
                session_count += 1;
            }
            lines.push(format!("ps: {trimmed}"));
        }
    }

    let ss_out = Command::new("ss")
        .args(["-tnH", "state", "established", "( sport = :22 )"])
        .output()
        .await;
    if let Ok(out) = ss_out {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                lines.push(format!("ss-tcp: {trimmed}"));
            }
        }
    }

    let vsock_out = Command::new("ss").args(["--vsock", "-anH"]).output().await;
    if let Ok(out) = vsock_out {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && trimmed.contains("ESTAB") {
                lines.push(format!("ss-vsock: {trimmed}"));
            }
        }
    }

    (session_count, lines)
}

async fn handle_pty<S>(stream: S, session: Arc<PtySession>) -> io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (backlog, mut rx) = session.subscribe().await;
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut rbuf = Vec::with_capacity(4096);
    let mut wbuf = Vec::with_capacity(4096);

    let initial = PtyOutput {
        data: backlog,
        bridge_pid: session.bridge_pid,
    };
    write_proto(&mut writer, &initial, &mut wbuf).await?;

    let read_side = async {
        while let Ok(Some(msg)) = read_proto::<_, PtyInput>(&mut reader, &mut rbuf).await {
            session.write_bytes(&msg.data).await?;
        }
        Ok::<_, io::Error>(())
    };
    let write_side = async {
        loop {
            match rx.recv().await {
                Ok(data) => {
                    let msg = PtyOutput {
                        data,
                        bridge_pid: session.bridge_pid,
                    };
                    if write_proto(&mut writer, &msg, &mut wbuf).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    let note = PtyOutput {
                        data: format!("\n[pty lagged {skipped} msgs]\n").into_bytes(),
                        bridge_pid: session.bridge_pid,
                    };
                    if write_proto(&mut writer, &note, &mut wbuf).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        Ok::<_, io::Error>(())
    };

    tokio::select! {
        res = read_side => res,
        res = write_side => res,
    }
}

async fn handle_file<S>(stream: &mut S, rbuf: &mut Vec<u8>, wbuf: &mut Vec<u8>) -> io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(upload) = read_proto::<_, FileUpload>(stream, rbuf).await? else {
        return Ok(());
    };
    let mut hasher = Sha256::new();
    hasher.update(&upload.data);
    let digest = hasher.finalize();
    let sha256_hex = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let ack = FileUploadAck {
        bytes: upload.data.len() as u64,
        sha256_hex,
    };
    write_proto(stream, &ack, wbuf).await
}
