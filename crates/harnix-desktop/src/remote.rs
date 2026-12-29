//! M3 系统 SSH 单隧道、`harnixd --ensure-daemon` 远程引导、断线重连与文件/端口流操作（D43 / FR-G1/G2/G4/G8/G9–G11）。

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use harnix_protocol::{
    FileTransferChunk, FileTransferDone, FileTransferInitReq, FileTransferInitResp, HelloResp,
    MuxClient, MuxStream, PortForwardOpenReq, PortForwardOpenResp, StreamHeader, StreamKind,
    read_frame, write_frame,
};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

static TUNNEL_SEQ: AtomicU64 = AtomicU64::new(1);

/// 远程连接阶段，用于错误定位提示（FR-G1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteStage {
    ProbeDaemon,
    EstablishTunnel,
    MuxHandshake,
    SyncState,
}

impl RemoteStage {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ProbeDaemon => "远端引导(harnixd)",
            Self::EstablishTunnel => "SSH 隧道转发",
            Self::MuxHandshake => "协议握手鉴权",
            Self::SyncState => "状态与事件同步",
        }
    }
}

/// 远程连接失败分类，禁止静默降级或掩盖主机密钥变更。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteErrorKind {
    HostKeyChanged,
    AuthFailed,
    Unreachable,
    RemoteDaemonMissing,
    ForwardFailed,
    HandshakeFailed,
    ProtocolError,
}

/// 结构化远程连接错误，明确告知用户卡在哪一步。
#[derive(Debug, Clone)]
pub struct RemoteConnectError {
    pub stage: RemoteStage,
    pub kind: RemoteErrorKind,
    pub message: String,
    pub raw_stderr: String,
}

impl fmt::Display for RemoteConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.stage.label(), self.message)
    }
}

impl std::error::Error for RemoteConnectError {}

/// 远程工作区连接目标描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTarget {
    pub host: String,
    pub remote_workspace: String,
    pub ssh_config: Option<PathBuf>,
    pub remote_runtime_dir: Option<String>,
    pub remote_server_bin: Option<String>,
    pub extra_ssh_args: Vec<String>,
    pub connect_timeout_secs: u64,
}

impl Default for RemoteTarget {
    fn default() -> Self {
        Self {
            host: String::new(),
            remote_workspace: ".".to_string(),
            ssh_config: None,
            remote_runtime_dir: None,
            remote_server_bin: None,
            extra_ssh_args: Vec::new(),
            connect_timeout_secs: 10,
        }
    }
}

/// 远端 `harnixd --ensure-daemon` 返回的引导信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBootstrapInfo {
    pub endpoint: String,
    pub endpoint_kind: String,
    pub token: String,
    pub pid: u32,
    pub version: String,
    pub protocol_version: u32,
    pub reused: bool,
}

impl RemoteBootstrapInfo {
    /// 从远端 stdout 输出文本解析最后一行 JSON。
    pub fn parse_stdout(raw: &str) -> Result<Self, String> {
        let json_line = raw
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with('{') && l.ends_with('}'))
            .ok_or_else(|| format!("未在远端输出中找到 JSON 引导信息: {}", raw.trim()))?;
        let val: serde_json::Value =
            serde_json::from_str(json_line).map_err(|e| format!("解析远端 JSON 失败: {e}"))?;

        let endpoint = val
            .get("endpoint")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "引导 JSON 缺少 endpoint".to_string())?
            .to_string();
        let endpoint_kind = val
            .get("endpoint_kind")
            .and_then(|v| v.as_str())
            .unwrap_or("unix_socket")
            .to_string();
        let token = val
            .get("token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "引导 JSON 缺少 token".to_string())?
            .to_string();
        let pid = val.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let version = val
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("0.1.0")
            .to_string();
        let protocol_version = val
            .get("protocol_version")
            .and_then(|v| v.as_u64())
            .unwrap_or(1) as u32;
        let reused = val.get("reused").and_then(|v| v.as_bool()).unwrap_or(false);

        Ok(Self {
            endpoint,
            endpoint_kind,
            token,
            pid,
            version,
            protocol_version,
            reused,
        })
    }
}

/// 构造强制校验 `known_hosts` 的基础 OpenSSH 参数，禁止静默降级。
pub fn build_base_ssh_args(target: &RemoteTarget) -> Vec<String> {
    let timeout = target.connect_timeout_secs.clamp(2, 120);
    let mut args = vec![
        "-o".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ExitOnForwardFailure=yes".to_string(),
        "-o".to_string(),
        "ControlMaster=no".to_string(),
        "-o".to_string(),
        "ControlPath=none".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=5".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=2".to_string(),
        "-o".to_string(),
        format!("ConnectTimeout={timeout}"),
    ];
    if let Some(cfg) = &target.ssh_config {
        args.push("-F".to_string());
        args.push(cfg.to_string_lossy().into_owned());
    }
    args.extend(target.extra_ssh_args.iter().cloned());
    args
}

/// POSIX shell 单引号安全转义。
pub fn shell_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// 生成在远端执行的 `--ensure-daemon` shell 命令。
pub fn build_remote_ensure_cmd(target: &RemoteTarget) -> String {
    let rt_flag = match &target.remote_runtime_dir {
        Some(dir) if !dir.trim().is_empty() => {
            format!(" --runtime-dir {}", shell_quote(dir.trim()))
        }
        _ => String::new(),
    };

    if let Some(bin) = &target.remote_server_bin
        && !bin.trim().is_empty()
    {
        let qbin = shell_quote(bin.trim());
        return format!(
            "if [ ! -x {qbin} ]; then echo '__HARNIX_DAEMON_MISSING__' >&2; exit 127; fi; {qbin} --ensure-daemon{rt_flag}"
        );
    }

    format!(
        "if command -v harnixd >/dev/null 2>&1; then BIN=harnixd; \
         elif [ -x \"$HOME/.cargo/bin/harnixd\" ]; then BIN=\"$HOME/.cargo/bin/harnixd\"; \
         elif [ -x \"$HOME/.local/bin/harnixd\" ]; then BIN=\"$HOME/.local/bin/harnixd\"; \
         else echo '__HARNIX_DAEMON_MISSING__' >&2; exit 127; fi; \
         \"$BIN\" --ensure-daemon{rt_flag}"
    )
}

/// 将系统 `ssh` stderr 归类为可读中文诊断错误，绝不掩盖主机密钥变更。
pub fn classify_ssh_failure(
    stage: RemoteStage,
    stderr: &str,
    exit_code: Option<i32>,
) -> RemoteConnectError {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("remote host identification has changed")
        || lower.contains("host key verification failed")
        || lower.contains("is not known")
        || lower.contains("no matching host key")
    {
        return RemoteConnectError {
            stage,
            kind: RemoteErrorKind::HostKeyChanged,
            message: "远端主机密钥校验未通过或已变更，已硬拒绝连接（请核对 known_hosts）"
                .to_string(),
            raw_stderr: stderr.trim().to_string(),
        };
    }
    if stderr.contains("__HARNIX_DAEMON_MISSING__")
        || lower.contains("harnixd: command not found")
        || exit_code == Some(127)
    {
        return RemoteConnectError {
            stage,
            kind: RemoteErrorKind::RemoteDaemonMissing,
            message:
                "远端主机未找到 harnixd 可执行文件（可切换纯 SSH SFTP 工具模式或先部署 harnixd）"
                    .to_string(),
            raw_stderr: stderr.trim().to_string(),
        };
    }
    if lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("publickey")
    {
        return RemoteConnectError {
            stage,
            kind: RemoteErrorKind::AuthFailed,
            message: "SSH 密钥或认证未通过（请检查 ~/.ssh/config 与 ssh-agent）".to_string(),
            raw_stderr: stderr.trim().to_string(),
        };
    }
    if lower.contains("port forwarding failed")
        || lower.contains("administratively prohibited")
        || lower.contains("exitonforwardfailure")
    {
        return RemoteConnectError {
            stage,
            kind: RemoteErrorKind::ForwardFailed,
            message: "SSH 端口/UDS 隧道转发被拒绝或本地绑定失败".to_string(),
            raw_stderr: stderr.trim().to_string(),
        };
    }
    if lower.contains("could not resolve hostname")
        || lower.contains("connection refused")
        || lower.contains("timed out")
        || lower.contains("no route to host")
        || lower.contains("network is unreachable")
    {
        return RemoteConnectError {
            stage,
            kind: RemoteErrorKind::Unreachable,
            message: format!(
                "远端主机不可达或连接超时（{stage_label}）",
                stage_label = stage.label()
            ),
            raw_stderr: stderr.trim().to_string(),
        };
    }

    RemoteConnectError {
        stage,
        kind: if stage == RemoteStage::EstablishTunnel {
            RemoteErrorKind::ForwardFailed
        } else {
            RemoteErrorKind::ProtocolError
        },
        message: format!(
            "{}失败 (exit={:?}): {}",
            stage.label(),
            exit_code,
            stderr.trim()
        ),
        raw_stderr: stderr.trim().to_string(),
    }
}

/// 系统 `ssh` 单隧道守护句柄：负责探测进程存活与退出清理临时 socket。
pub struct SshTunnelGuard {
    child: Child,
    local_sock: Option<PathBuf>,
    local_tcp_addr: Option<String>,
}

impl SshTunnelGuard {
    /// 检查 SSH 隧道子进程是否仍在运行。
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// 本地转发 UDS 路径（Unix UDS 模式）。
    pub fn local_socket(&self) -> Option<&Path> {
        self.local_sock.as_deref()
    }

    /// 本地转发回环 TCP 地址（Windows 客户端或远端使用 TCP 时）。
    pub fn local_tcp_addr(&self) -> Option<&str> {
        self.local_tcp_addr.as_deref()
    }

    /// 显式关闭隧道进程并删除本地临时 socket。
    pub fn close(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(sock) = &self.local_sock {
            let _ = fs::remove_file(sock);
        }
    }
}

impl Drop for SshTunnelGuard {
    fn drop(&mut self) {
        self.close();
    }
}

fn short_tunnel_socket_path() -> Result<PathBuf, RemoteConnectError> {
    let dir = PathBuf::from(format!("/tmp/hx-t-{}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| RemoteConnectError {
        stage: RemoteStage::EstablishTunnel,
        kind: RemoteErrorKind::ForwardFailed,
        message: format!("创建本地隧道目录失败: {e}"),
        raw_stderr: String::new(),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let seq = TUNNEL_SEQ.fetch_add(1, Ordering::SeqCst);
    Ok(dir.join(format!("s-{seq}.sock")))
}

fn pick_unused_loopback_port() -> io::Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

/// 完整四步建立单条 SSH 隧道并连入远端 `harnixd`：`ensure-daemon` → `ssh -N -L` → `yamux` + `Hello`。
pub async fn connect_remote_harnixd<F, Fut>(
    target: &RemoteTarget,
    on_inbound: F,
) -> Result<
    (
        MuxClient,
        MuxStream,
        SshTunnelGuard,
        RemoteBootstrapInfo,
        HelloResp,
        f64,
    ),
    RemoteConnectError,
>
where
    F: FnMut(MuxStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    if target.host.trim().is_empty() || target.host.starts_with('-') {
        return Err(RemoteConnectError {
            stage: RemoteStage::ProbeDaemon,
            kind: RemoteErrorKind::Unreachable,
            message: "请填写有效的 SSH 主机别名或地址".to_string(),
            raw_stderr: String::new(),
        });
    }

    let t0 = Instant::now();
    // 1. 通过系统 SSH 执行 `--ensure-daemon`，拉起或复用远端常驻 `harnixd`
    let base_args = build_base_ssh_args(target);
    let remote_cmd = build_remote_ensure_cmd(target);
    let out = tokio::task::spawn_blocking({
        let host = target.host.clone();
        let args = base_args.clone();
        move || {
            Command::new("ssh")
                .args(&args)
                .arg("-T")
                .arg(&host)
                .arg(&remote_cmd)
                .stdin(Stdio::null())
                .output()
        }
    })
    .await
    .map_err(|e| RemoteConnectError {
        stage: RemoteStage::ProbeDaemon,
        kind: RemoteErrorKind::ProtocolError,
        message: format!("调度 SSH 引导任务失败: {e}"),
        raw_stderr: String::new(),
    })?
    .map_err(|e| RemoteConnectError {
        stage: RemoteStage::ProbeDaemon,
        kind: RemoteErrorKind::Unreachable,
        message: format!("调用系统 ssh 失败: {e}"),
        raw_stderr: String::new(),
    })?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(classify_ssh_failure(
            RemoteStage::ProbeDaemon,
            &stderr,
            out.status.code(),
        ));
    }

    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let bootstrap =
        RemoteBootstrapInfo::parse_stdout(&stdout_str).map_err(|msg| RemoteConnectError {
            stage: RemoteStage::ProbeDaemon,
            kind: RemoteErrorKind::ProtocolError,
            message: msg,
            raw_stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })?;

    // 2. 启动单条系统 `ssh -N -T -L` 转发到远端 `harnixd`
    // Windows 在本机监听回环端口，SSH 仍可转发到远端的 Unix socket。
    let use_local_socket = cfg!(unix) && bootstrap.endpoint_kind == "unix_socket";
    let (forward_spec, local_sock, local_tcp) = if use_local_socket {
        let sock = short_tunnel_socket_path()?;
        if sock.exists() {
            let _ = fs::remove_file(&sock);
        }
        (
            format!("{}:{}", sock.display(), bootstrap.endpoint),
            Some(sock),
            None,
        )
    } else {
        let port = pick_unused_loopback_port().map_err(|e| RemoteConnectError {
            stage: RemoteStage::EstablishTunnel,
            kind: RemoteErrorKind::ForwardFailed,
            message: format!("分配本地转发端口失败: {e}"),
            raw_stderr: String::new(),
        })?;
        let local_addr = format!("127.0.0.1:{port}");
        (
            format!("{local_addr}:{}", bootstrap.endpoint),
            None,
            Some(local_addr),
        )
    };

    let mut ssh_cmd = Command::new("ssh");
    ssh_cmd
        .arg("-N")
        .arg("-T")
        .args(&base_args)
        .arg("-L")
        .arg(&forward_spec)
        .arg(&target.host)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let child = ssh_cmd.spawn().map_err(|e| RemoteConnectError {
        stage: RemoteStage::EstablishTunnel,
        kind: RemoteErrorKind::ForwardFailed,
        message: format!("启动 ssh 隧道进程失败: {e}"),
        raw_stderr: String::new(),
    })?;

    let mut guard = SshTunnelGuard {
        child,
        local_sock: local_sock.clone(),
        local_tcp_addr: local_tcp.clone(),
    };

    let timeout_secs = target.connect_timeout_secs.clamp(2, 120);
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);

    let mux = loop {
        if let Ok(Some(status)) = guard.child.try_wait() {
            let mut err_buf = String::new();
            if let Some(mut se) = guard.child.stderr.take() {
                let _ = se.read_to_string(&mut err_buf);
            }
            return Err(classify_ssh_failure(
                RemoteStage::EstablishTunnel,
                &err_buf,
                status.code(),
            ));
        }

        #[cfg(unix)]
        if let Some(ref sock) = local_sock
            && sock.exists()
            && let Ok(stream) = tokio::net::UnixStream::connect(sock).await
        {
            break MuxClient::connect_with_inbound(stream, on_inbound);
        }
        if let Some(ref tcp_addr) = local_tcp
            && let Ok(stream) = TcpStream::connect(tcp_addr).await
        {
            break MuxClient::connect_with_inbound(stream, on_inbound);
        }

        if Instant::now() >= deadline {
            return Err(RemoteConnectError {
                stage: RemoteStage::EstablishTunnel,
                kind: RemoteErrorKind::ForwardFailed,
                message: "等待本地 SSH 转发就绪超时".to_string(),
                raw_stderr: String::new(),
            });
        }
        sleep(Duration::from_millis(4)).await;
    };

    // 3. 在隧道内打开首条 yamux Control 流并完成令牌握手
    let (ctrl, hello) = mux
        .open_control_with_features(
            "harnix-desktop-remote",
            env!("CARGO_PKG_VERSION"),
            &bootstrap.token,
            &[
                harnix_protocol::FEATURE_PLUGIN_CATALOG_V1.into(),
                harnix_protocol::FEATURE_PLUGIN_DISTRIBUTION_V1.into(),
                harnix_protocol::FEATURE_PLUGIN_UI_V1.into(),
            ],
        )
        .await
        .map_err(|e| RemoteConnectError {
            stage: RemoteStage::MuxHandshake,
            kind: RemoteErrorKind::HandshakeFailed,
            message: format!("控制流握手失败: {e}"),
            raw_stderr: String::new(),
        })?;

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok((mux, ctrl, guard, bootstrap, hello, elapsed_ms))
}

/// 计算本地文件 SHA-256（小写十六进制）及字节大小。
pub fn compute_file_sha256(path: &Path) -> io::Result<(String, u64)> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((hex, total))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TransferAction {
    Run,
    Pause,
    Cancel,
}

pub struct TransferControl {
    pub action: tokio::sync::watch::Sender<TransferAction>,
    pub progress: tokio::sync::watch::Receiver<(u64, u64)>,
}
#[derive(Clone)]
pub(crate) struct TransferWorker {
    action: tokio::sync::watch::Receiver<TransferAction>,
    progress: tokio::sync::watch::Sender<(u64, u64)>,
}

pub(crate) fn transfer_channel() -> (TransferControl, TransferWorker) {
    let (action, rx) = tokio::sync::watch::channel(TransferAction::Run);
    let (tx, progress) = tokio::sync::watch::channel((0, 0));
    (
        TransferControl { action, progress },
        TransferWorker {
            action: rx,
            progress: tx,
        },
    )
}

impl TransferWorker {
    pub(crate) async fn cancelled(&mut self) {
        let _ = self
            .action
            .wait_for(|action| *action == TransferAction::Cancel)
            .await;
    }

    // 在分片之间暂停，不中断正在写入的帧。
    async fn proceed(&mut self, bytes: u64, total: u64) -> bool {
        self.progress.send_replace((bytes, total));
        loop {
            let action = *self.action.borrow_and_update();
            match action {
                TransferAction::Run => return true,
                TransferAction::Cancel => return false,
                TransferAction::Pause => {
                    if self.action.changed().await.is_err() {
                        return false;
                    }
                }
            }
        }
    }
}

/// 通过 `harnixd` 统一 `StreamKind::FileTransfer` 上传本地文件，支持 64KB 分片、断点续传与 SHA-256 校验。
pub async fn upload_file_stream(
    mux: &MuxClient,
    local_path: &Path,
    workspace_root: &str,
    rel_path: &str,
    transfer_id: &str,
) -> Result<FileTransferDone, String> {
    upload_with_progress(mux, local_path, workspace_root, rel_path, transfer_id, None).await
}

pub(crate) async fn upload_with_progress(
    mux: &MuxClient,
    local_path: &Path,
    workspace_root: &str,
    rel_path: &str,
    transfer_id: &str,
    mut worker: Option<TransferWorker>,
) -> Result<FileTransferDone, String> {
    let (sha256, total_bytes) =
        compute_file_sha256(local_path).map_err(|e| format!("读取本地源文件失败: {e}"))?;

    let mut stream = mux
        .open_stream(StreamKind::FileTransfer, 0)
        .await
        .map_err(|e| format!("打开上传流失败: {e}"))?;
    let mut wbuf = Vec::with_capacity(70 * 1024);
    let mut rbuf = Vec::with_capacity(512);

    let init = FileTransferInitReq {
        direction: "upload".to_string(),
        workspace_root: workspace_root.to_string(),
        rel_path: rel_path.to_string(),
        total_bytes,
        resume_offset: 0,
        expected_sha256: sha256,
        chunk_size: 64 * 1024,
        transfer_id: transfer_id.to_string(),
    };
    write_frame(&mut stream, &init, &mut wbuf)
        .await
        .map_err(|e| format!("发送上传初始化失败: {e}"))?;

    let resp: FileTransferInitResp = read_frame(&mut stream, &mut rbuf)
        .await
        .map_err(|e| format!("读取上传初始化响应失败: {e}"))?
        .ok_or_else(|| "服务端关闭上传初始化流".to_string())?;
    if !resp.accepted {
        return Err(resp.error_message);
    }

    let mut f = File::open(local_path).map_err(|e| format!("打开上传源文件失败: {e}"))?;
    use std::io::Seek;
    f.seek(io::SeekFrom::Start(resp.resume_offset))
        .map_err(|e| format!("定位续传偏移失败: {e}"))?;

    let mut offset = resp.resume_offset;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if let Some(w) = &mut worker
            && !w.proceed(offset, total_bytes).await
        {
            let cancel = FileTransferChunk {
                offset,
                cancel: true,
                ..Default::default()
            };
            write_frame(&mut stream, &cancel, &mut wbuf)
                .await
                .map_err(|e| e.to_string())?;
            return Err("上传已取消".into());
        }
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("读取上传分片失败: {e}"))?;
        let eof = n == 0 || offset + n as u64 >= total_bytes;
        let frame = FileTransferChunk {
            offset,
            data: buf[..n].to_vec(),
            eof,
            cancel: false,
        };
        write_frame(&mut stream, &frame, &mut wbuf)
            .await
            .map_err(|e| format!("发送上传分片失败: {e}"))?;
        offset += n as u64;
        if eof {
            break;
        }
    }

    let done: FileTransferDone = read_frame(&mut stream, &mut rbuf)
        .await
        .map_err(|e| format!("读取上传完成回执失败: {e}"))?
        .ok_or_else(|| "服务端未返回上传完成回执".to_string())?;
    if !done.ok {
        return Err(done.message);
    }
    Ok(done)
}

/// 通过 `harnixd` 统一 `StreamKind::FileTransfer` 下载文件到本地，先写 `.harnix-part` 再校验 SHA-256 与原子 rename（不留半截文件）。
pub async fn download_file_stream(
    mux: &MuxClient,
    workspace_root: &str,
    rel_path: &str,
    local_dest: &Path,
    transfer_id: &str,
) -> Result<FileTransferDone, String> {
    download_with_progress(mux, workspace_root, rel_path, local_dest, transfer_id, None).await
}

pub(crate) async fn download_with_progress(
    mux: &MuxClient,
    workspace_root: &str,
    rel_path: &str,
    local_dest: &Path,
    transfer_id: &str,
    mut worker: Option<TransferWorker>,
) -> Result<FileTransferDone, String> {
    if let Some(parent) = local_dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建本地目标目录失败: {e}"))?;
    }
    let part_path = local_dest.with_file_name(format!(
        ".{}.harnix-part",
        local_dest
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("download")
    ));
    let existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);

    let mut stream = mux
        .open_stream(StreamKind::FileTransfer, 0)
        .await
        .map_err(|e| format!("打开下载流失败: {e}"))?;
    let mut wbuf = Vec::with_capacity(256);
    let mut rbuf = Vec::with_capacity(70 * 1024);

    let init = FileTransferInitReq {
        direction: "download".to_string(),
        workspace_root: workspace_root.to_string(),
        rel_path: rel_path.to_string(),
        total_bytes: 0,
        resume_offset: existing_len,
        expected_sha256: String::new(),
        chunk_size: 64 * 1024,
        transfer_id: transfer_id.to_string(),
    };
    write_frame(&mut stream, &init, &mut wbuf)
        .await
        .map_err(|e| format!("发送下载初始化失败: {e}"))?;

    let resp: FileTransferInitResp = read_frame(&mut stream, &mut rbuf)
        .await
        .map_err(|e| format!("读取下载初始化响应失败: {e}"))?
        .ok_or_else(|| "服务端关闭下载初始化流".to_string())?;
    if !resp.accepted {
        return Err(resp.error_message);
    }

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .truncate(false)
        .open(&part_path)
        .map_err(|e| format!("打开本地暂存文件失败: {e}"))?;
    use std::io::Seek;
    file.set_len(resp.resume_offset)
        .and_then(|()| file.seek(io::SeekFrom::Start(resp.resume_offset)))
        .map_err(|e| format!("定位本地续传偏移失败: {e}"))?;

    let mut received = resp.resume_offset;
    loop {
        if let Some(w) = &mut worker
            && !w.proceed(received, resp.total_bytes).await
        {
            return Err("下载已取消，已保留暂存文件供续传".into());
        }
        let ch: FileTransferChunk = read_frame(&mut stream, &mut rbuf)
            .await
            .map_err(|e| format!("读取下载分片失败: {e}"))?
            .ok_or_else(|| "下载连接提前断开（已保留 .harnix-part 供续传）".to_string())?;
        if ch.cancel {
            return Err("下载已取消".to_string());
        }
        if !ch.data.is_empty() {
            file.write_all(&ch.data)
                .map_err(|e| format!("写入本地暂存文件失败: {e}"))?;
        }
        received = received.saturating_add(ch.data.len() as u64);
        if ch.eof {
            break;
        }
    }
    let _ = file.sync_all();
    drop(file);

    let done: FileTransferDone = read_frame(&mut stream, &mut rbuf)
        .await
        .map_err(|e| format!("读取下载结束回执失败: {e}"))?
        .ok_or_else(|| "服务端未发送下载回执".to_string())?;
    if !done.ok {
        return Err(done.message);
    }

    let (actual_sha, _) =
        compute_file_sha256(&part_path).map_err(|e| format!("校验下载文件失败: {e}"))?;
    if !resp.sha256.is_empty() && actual_sha != resp.sha256 {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "下载 SHA-256 校验失败: 期望 {} 实际 {actual_sha}",
            resp.sha256
        ));
    }

    fs::rename(&part_path, local_dest).map_err(|e| format!("原子落盘目标文件失败: {e}"))?;
    Ok(done)
}

/// 批量传输排除规则匹配（支持目录段与 `*.ext` 后缀通配）。
pub fn matches_exclude_pattern(rel_path: &str, excludes: &[String]) -> bool {
    let norm = rel_path.replace('\\', "/");
    for pat in excludes {
        let p = pat.trim().trim_end_matches('/');
        if p.is_empty() {
            continue;
        }
        if let Some(suffix) = p.strip_prefix('*') {
            if norm.ends_with(suffix) {
                return true;
            }
        } else if norm == p
            || norm.starts_with(&format!("{p}/"))
            || norm.split('/').any(|seg| seg == p)
        {
            return true;
        }
    }
    false
}

/// 按排除规则遍历本地目录并用 `harnixd` 统一传输流批量上传，支持自动重试。
pub async fn upload_directory_filtered(
    mux: &MuxClient,
    local_dir: &Path,
    workspace_root: &str,
    remote_prefix: &str,
    excludes: &[String],
) -> Result<Vec<String>, String> {
    if !local_dir.is_dir() {
        return Err(format!("本地目录不存在: {}", local_dir.display()));
    }
    let mut stack = vec![local_dir.to_path_buf()];
    let mut uploaded = Vec::new();
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| format!("读取本地目录失败: {e}"))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(local_dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if matches_exclude_pattern(&rel, excludes) {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let target_rel = if remote_prefix.trim().is_empty() {
                    rel.clone()
                } else {
                    format!("{}/{}", remote_prefix.trim_end_matches('/'), rel)
                };
                let tx_id = format!("batch-{target_rel}");
                let mut attempts = 0u8;
                loop {
                    attempts += 1;
                    match upload_file_stream(mux, &path, workspace_root, &target_rel, &tx_id).await
                    {
                        Ok(_) => break,
                        Err(_) if attempts < 2 => continue,
                        Err(e) => return Err(e),
                    }
                }
                uploaded.push(target_rel);
            }
        }
    }
    uploaded.sort();
    Ok(uploaded)
}

/// 在本地启动 TCP 监听，将入站连接通过单隧道 `StreamKind::PortForward` 转发到远端 `target_host:target_port`。
pub async fn start_local_port_forward(
    mux: MuxClient,
    forward_id: String,
    bind_host: &str,
    bind_port: u16,
    target_host: String,
    target_port: u16,
) -> io::Result<(u16, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind((bind_host, bind_port)).await?;
    let actual_port = listener.local_addr()?.port();
    let handle = tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let m = mux.clone();
            let fid = forward_id.clone();
            let th = target_host.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = m.open_stream(StreamKind::PortForward, 0).await else {
                    return;
                };
                let mut wbuf = Vec::with_capacity(128);
                let mut rbuf = Vec::with_capacity(128);
                if write_frame(
                    &mut stream,
                    &PortForwardOpenReq {
                        forward_id: fid,
                        target_host: th,
                        target_port: u32::from(target_port),
                    },
                    &mut wbuf,
                )
                .await
                .is_err()
                {
                    return;
                }
                let Ok(Some(ack)) =
                    read_frame::<_, PortForwardOpenResp>(&mut stream, &mut rbuf).await
                else {
                    return;
                };
                if !ack.accepted {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
            });
        }
    });
    Ok((actual_port, handle))
}

/// 客户端处理服务端反向打开的 `StreamKind::PortForward` 流，桥接到指定本地端口。
pub async fn handle_reverse_port_forward_stream(mut inbound: MuxStream) {
    let mut rbuf = Vec::with_capacity(256);
    let mut wbuf = Vec::with_capacity(128);
    let Ok(Some(hdr)) = read_frame::<_, StreamHeader>(&mut inbound, &mut rbuf).await else {
        return;
    };
    if hdr.kind != StreamKind::PortForward.as_u32() {
        return;
    }
    let Ok(Some(req)) = read_frame::<_, PortForwardOpenReq>(&mut inbound, &mut rbuf).await else {
        return;
    };
    let target_host = if req.target_host.trim().is_empty() {
        "127.0.0.1"
    } else {
        req.target_host.trim()
    };
    let addr = format!("{target_host}:{}", req.target_port);
    match TcpStream::connect(&addr).await {
        Ok(mut tcp) => {
            if write_frame(
                &mut inbound,
                &PortForwardOpenResp {
                    accepted: true,
                    error_message: String::new(),
                },
                &mut wbuf,
            )
            .await
            .is_err()
            {
                return;
            }
            let _ = tokio::io::copy_bidirectional(&mut inbound, &mut tcp).await;
        }
        Err(err) => {
            let _ = write_frame(
                &mut inbound,
                &PortForwardOpenResp {
                    accepted: false,
                    error_message: format!("连接本地回连目标 {addr} 失败: {err}"),
                },
                &mut wbuf,
            )
            .await;
            let _ = inbound.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn transfer_reports_progress_and_obeys_pause_resume_and_cancel() {
        let (control, mut worker) = transfer_channel();
        control.action.send_replace(TransferAction::Pause);
        let mut pending = Box::pin(worker.proceed(65536, 100000));
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                pending.as_mut().poll(cx).is_pending()
            ))
            .await
        );
        assert_eq!(*control.progress.borrow(), (65536, 100000));
        control.action.send_replace(TransferAction::Run);
        assert!(pending.await);
        control.action.send_replace(TransferAction::Cancel);
        assert!(!worker.proceed(70000, 100000).await);
    }

    #[test]
    fn ssh_args_enforce_strict_host_key_checking() {
        let tgt = RemoteTarget {
            host: "gpu-dev-01".into(),
            ssh_config: Some(PathBuf::from("/tmp/ssh_cfg")),
            connect_timeout_secs: 15,
            ..RemoteTarget::default()
        };
        let args = build_base_ssh_args(&tgt);
        assert!(args.contains(&"StrictHostKeyChecking=yes".to_string()));
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"ExitOnForwardFailure=yes".to_string()));
        assert!(args.contains(&"ConnectTimeout=15".to_string()));
        assert!(args.contains(&"/tmp/ssh_cfg".to_string()));
    }

    #[test]
    fn classify_ssh_errors_pinpoints_exact_stage_and_reason() {
        let host_chg = classify_ssh_failure(
            RemoteStage::EstablishTunnel,
            "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed.",
            Some(255),
        );
        assert_eq!(host_chg.kind, RemoteErrorKind::HostKeyChanged);

        let missing = classify_ssh_failure(
            RemoteStage::ProbeDaemon,
            "__HARNIX_DAEMON_MISSING__",
            Some(127),
        );
        assert_eq!(missing.kind, RemoteErrorKind::RemoteDaemonMissing);

        let auth = classify_ssh_failure(
            RemoteStage::ProbeDaemon,
            "Permission denied (publickey).",
            Some(255),
        );
        assert_eq!(auth.kind, RemoteErrorKind::AuthFailed);
    }

    #[test]
    fn exclude_patterns_filter_dirs_and_globs() {
        let excludes = vec![
            "target".to_string(),
            "*.log".to_string(),
            ".git".to_string(),
        ];
        assert!(matches_exclude_pattern("target/debug/harnix", &excludes));
        assert!(matches_exclude_pattern("logs/server.log", &excludes));
        assert!(matches_exclude_pattern("sub/.git/HEAD", &excludes));
        assert!(!matches_exclude_pattern("src/main.rs", &excludes));
    }

    #[test]
    fn bootstrap_json_parses_last_line() {
        let raw = "MOTD banner\n{\"endpoint\":\"/tmp/hx.sock\",\"endpoint_kind\":\"unix_socket\",\"token\":\"abcd\",\"pid\":42,\"version\":\"0.1.0\",\"protocol_version\":1,\"reused\":true}\n";
        let info = RemoteBootstrapInfo::parse_stdout(raw).expect("parse bootstrap");
        assert_eq!(info.endpoint, "/tmp/hx.sock");
        assert_eq!(info.token, "abcd");
        assert_eq!(info.pid, 42);
        assert!(info.reused);
    }
}
