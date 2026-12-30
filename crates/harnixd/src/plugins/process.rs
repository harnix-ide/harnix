//! L3 独立进程监管：显式双协议 stdio 通信、15s 探活、1/3/10s 退避、60s 3 次崩溃熔断、4 KiB 脱敏 stderr 与防重放。

use harnix_agent::sandbox::policy::SandboxChild;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use harnix_plugin::l3::{
    L3_PROTOCOL_VERSION, L3Cancel, L3HandshakeReq, L3Message, L3Protocol, L3Request, L3Response,
    MAX_L3_MESSAGE_BYTES, encode_frame, try_decode_frame,
};

use super::PluginError;
use super::sandbox::{PluginSandbox, PluginSandboxPolicy};

/// 后台健康探活间隔（15 秒）。
pub const HEALTH_PROBE_INTERVAL: Duration = Duration::from_secs(15);
/// 崩溃重启退避序列（1s / 3s / 10s）。
pub const RESTART_BACKOFFS_SECS: [u64; 3] = [1, 3, 10];
/// 崩溃熔断滑动窗口（60 秒）。
pub const CRASH_BREAKER_WINDOW: Duration = Duration::from_secs(60);
/// 60 秒内触发熔断的崩溃次数阈值。
pub const CRASH_BREAKER_THRESHOLD: usize = 3;
/// 脱敏错误日志环形缓冲区上限（4 KiB）。
pub const STDERR_RING_LIMIT_BYTES: usize = 4 * 1024;

static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_INSTANCE_SEQ: AtomicU64 = AtomicU64::new(1);

/// 生成全新 L3 实例 ID（重启时必换新实例，防止旧回复串扰）。
pub fn fresh_l3_instance_id(plugin_id: &str) -> String {
    let seq = NEXT_INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand = [0u8; 4];
    let _ = getrandom::fill(&mut rand);
    format!(
        "{plugin_id}-l3-{seq}-{:02x}{:02x}{:02x}{:02x}",
        rand[0], rand[1], rand[2], rand[3]
    )
}

/// 敏感信息脱敏（替换 Bearer / Authorization / token= / password= / api_key= 等）。
pub fn redact_sensitive(line: &str) -> String {
    let mut out = line.to_owned();
    for marker in [
        "Bearer ",
        "bearer ",
        "Authorization:",
        "authorization:",
        "password=",
        "PASSWORD=",
        "token=",
        "TOKEN=",
        "api_key=",
        "API_KEY=",
        "--password ",
    ] {
        let mut start = 0usize;
        while let Some(rel) = out[start..].find(marker) {
            let val_start = start + rel + marker.len();
            let rest = &out[val_start..];
            let val_end_rel = if marker.ends_with(':') {
                rest.len()
            } else {
                rest.find([' ', '\t', '\r', '\n', ';', '&', '"', '\''])
                    .unwrap_or(rest.len())
            };
            let val_end = val_start + val_end_rel;
            out.replace_range(val_start..val_end, "[REDACTED]");
            start = val_start + "[REDACTED]".len();
        }
    }
    out
}

/// 仅保留最新 4 KiB 脱敏日志的环形缓冲区。
#[derive(Debug, Default)]
pub struct RedactedLogRing {
    bytes: VecDeque<u8>,
}

impl RedactedLogRing {
    pub fn push_line(&mut self, line: &str) {
        let clean = redact_sensitive(line);
        for b in clean.as_bytes() {
            if self.bytes.len() >= STDERR_RING_LIMIT_BYTES {
                self.bytes.pop_front();
            }
            self.bytes.push_back(*b);
        }
        if self.bytes.len() >= STDERR_RING_LIMIT_BYTES {
            self.bytes.pop_front();
        }
        self.bytes.push_back(b'\n');
    }

    pub fn contents(&self) -> String {
        let buf: Vec<u8> = self.bytes.iter().copied().collect();
        String::from_utf8_lossy(&buf).into_owned()
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// 崩溃退避决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashAction {
    RestartAfter(Duration),
    TripCircuitBreaker,
}

/// 60 秒 3 次崩溃退避与熔断纯状态机。
#[derive(Debug, Default)]
pub struct CrashSupervisorState {
    crashes: VecDeque<Instant>,
    faulted: bool,
    generation: u64,
}

impl CrashSupervisorState {
    pub fn new(initial_generation: u64) -> Self {
        Self {
            crashes: VecDeque::new(),
            faulted: false,
            generation: initial_generation,
        }
    }

    pub fn is_faulted(&self) -> bool {
        self.faulted
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    pub fn record_crash(&mut self, now: Instant) -> CrashAction {
        while let Some(&front) = self.crashes.front() {
            if now.saturating_duration_since(front) > CRASH_BREAKER_WINDOW {
                self.crashes.pop_front();
            } else {
                break;
            }
        }
        self.crashes.push_back(now);
        if self.crashes.len() >= CRASH_BREAKER_THRESHOLD {
            self.faulted = true;
            CrashAction::TripCircuitBreaker
        } else {
            let idx = (self.crashes.len() - 1).min(RESTART_BACKOFFS_SECS.len() - 1);
            CrashAction::RestartAfter(Duration::from_secs(RESTART_BACKOFFS_SECS[idx]))
        }
    }

    pub fn reset(&mut self) {
        self.crashes.clear();
        self.faulted = false;
    }
}

/// 单次 L3 RPC 调用结果（含合并后的分块负载）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L3CallResult {
    pub result_json: String,
    pub chunks: Vec<u8>,
}

/// L3 单实例进程客户端。
pub struct L3ProcessClient {
    protocol: L3Protocol,
    instance_id: String,
    generation: u64,
    cold_start_ms: f64,
    max_message_bytes: usize,
    stopping: Arc<AtomicBool>,
    child: Option<SandboxChild>,
    #[cfg(unix)]
    unix_handle: Option<std::os::unix::net::UnixStream>,
    stdin: Option<Box<dyn Write + Send>>,
    rx: mpsc::Receiver<Result<L3Message, String>>,
    stderr_ring: Arc<Mutex<RedactedLogRing>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
}

impl L3ProcessClient {
    /// 在强制插件沙箱内启动 L3 子进程并完成显式协议握手（生产代码唯一入口）。
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_sandboxed(
        program: &str,
        args: &[String],
        sandbox_policy: &PluginSandboxPolicy,
        protocol: L3Protocol,
        workspace_id: &str,
        plugin_id: &str,
        generation: u64,
        handshake_timeout: Duration,
    ) -> Result<Self, PluginError> {
        Self::spawn_inner(
            program,
            args,
            Some(sandbox_policy),
            protocol,
            workspace_id,
            plugin_id,
            generation,
            handshake_timeout,
        )
    }

    /// 仅供无沙箱单元测试使用，禁止从第三方插件加载路径调用。
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_unsandboxed_for_test(
        program: &str,
        args: &[String],
        protocol: L3Protocol,
        workspace_id: &str,
        plugin_id: &str,
        generation: u64,
        handshake_timeout: Duration,
    ) -> Result<Self, PluginError> {
        Self::spawn_inner(
            program,
            args,
            None,
            protocol,
            workspace_id,
            plugin_id,
            generation,
            handshake_timeout,
        )
    }

    /// 通过本地 Unix 域套接字连接 L3 服务并复用相同的握手、分块与取消协议。
    #[cfg(unix)]
    pub fn connect_unix_socket(
        socket_path: &std::path::Path,
        protocol: L3Protocol,
        workspace_id: &str,
        plugin_id: &str,
        generation: u64,
        handshake_timeout: Duration,
    ) -> Result<Self, PluginError> {
        let t0 = Instant::now();
        let stopping = Arc::new(AtomicBool::new(false));
        let stream = std::os::unix::net::UnixStream::connect(socket_path).map_err(|e| {
            PluginError::new("L3_SOCKET_FAILED", format!("连接 L3 Unix 套接字失败：{e}"))
        })?;
        let mut read_stream = stream.try_clone().map_err(|e| {
            PluginError::new("L3_SOCKET_FAILED", format!("克隆 Unix 套接字失败：{e}"))
        })?;
        let unix_handle = stream.try_clone().ok();
        let stdin: Option<Box<dyn Write + Send>> = Some(Box::new(stream));
        let stderr_ring = Arc::new(Mutex::new(RedactedLogRing::default()));
        let (tx, rx) = mpsc::sync_channel(8);
        let stop_bg = Arc::clone(&stopping);
        let reader_thread = std::thread::spawn(move || {
            let mut limit = MAX_L3_MESSAGE_BYTES;
            let mut first = true;
            let mut raw_buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match read_stream.read(&mut chunk) {
                    Ok(0) => {
                        if !stop_bg.load(Ordering::Acquire) {
                            let _ = tx.send(Err("Unix 套接字已关闭 (EOF)".into()));
                        }
                        break;
                    }
                    Ok(n) => {
                        raw_buf.extend_from_slice(&chunk[..n]);
                        loop {
                            match try_decode_frame(protocol, &mut raw_buf, limit) {
                                Ok(Some(msg)) => {
                                    if first {
                                        if let L3Message::HandshakeResp(resp) = &msg {
                                            limit = limit.min(resp.max_message_bytes as usize);
                                        }
                                        first = false;
                                    }
                                    if tx.send(Ok(msg)).is_err() {
                                        return;
                                    }
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    let _ = tx.send(Err(e.to_string()));
                                    return;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if !stop_bg.load(Ordering::Acquire) {
                            let _ = tx.send(Err(format!("读取 Unix 套接字失败：{e}")));
                        }
                        break;
                    }
                }
            }
        });
        let instance_id = fresh_l3_instance_id(plugin_id);
        let mut client = Self {
            protocol,
            instance_id: instance_id.clone(),
            generation,
            cold_start_ms: 0.0,
            max_message_bytes: MAX_L3_MESSAGE_BYTES,
            stopping,
            child: None,
            #[cfg(unix)]
            unix_handle,
            stdin,
            rx,
            stderr_ring,
            reader_thread: Some(reader_thread),
            stderr_thread: None,
        };
        let hs = L3Message::HandshakeReq(L3HandshakeReq {
            protocol_version: L3_PROTOCOL_VERSION,
            host_api_version: "1.0.0".into(),
            workspace_id: workspace_id.into(),
            plugin_id: plugin_id.into(),
            instance_id,
            generation,
            max_message_bytes: MAX_L3_MESSAGE_BYTES as u32,
        });
        if let Err(err) = client.send(&hs, t0 + handshake_timeout) {
            client.shutdown();
            return Err(err);
        }
        match client
            .rx
            .recv_timeout(handshake_timeout.saturating_sub(t0.elapsed()))
        {
            Ok(Ok(L3Message::HandshakeResp(resp))) if resp.accepted => {
                if resp.protocol_version != L3_PROTOCOL_VERSION
                    || !semver::Version::parse(&resp.api_version).is_ok_and(|v| v.major == 1)
                    || resp.interfaces.is_empty()
                    || resp.max_message_bytes < 1024
                {
                    client.shutdown();
                    return Err(PluginError::new(
                        "L3_HANDSHAKE_INVALID",
                        "协议、接口、API 版本或帧大小不兼容",
                    ));
                }
                client.max_message_bytes =
                    (resp.max_message_bytes as usize).min(MAX_L3_MESSAGE_BYTES);
                client.cold_start_ms = t0.elapsed().as_secs_f64() * 1000.0;
                Ok(client)
            }
            Ok(Ok(L3Message::HandshakeResp(resp))) => {
                client.shutdown();
                Err(PluginError::new("L3_HANDSHAKE_REJECTED", resp.error))
            }
            Ok(Err(e)) => {
                client.shutdown();
                Err(PluginError::new("L3_HANDSHAKE_FAILED", e))
            }
            _ => {
                client.shutdown();
                Err(PluginError::new("L3_HANDSHAKE_TIMEOUT", "L3 握手超时"))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inner(
        program: &str,
        args: &[String],
        sandbox_policy: Option<&PluginSandboxPolicy>,
        protocol: L3Protocol,
        workspace_id: &str,
        plugin_id: &str,
        generation: u64,
        handshake_timeout: Duration,
    ) -> Result<Self, PluginError> {
        let t0 = Instant::now();
        let stopping = Arc::new(AtomicBool::new(false));
        let mut child = match sandbox_policy {
            Some(policy) => PluginSandbox::spawn_stdio(policy, program, args)?,
            None => SandboxChild::Std(
                Command::new(program)
                    .args(args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| {
                        PluginError::new("L3_SPAWN_FAILED", format!("启动 L3 进程失败：{e}"))
                    })?,
            ),
        };

        let stdin = child.take_stdin();
        let mut stdout = child
            .take_stdout()
            .ok_or_else(|| PluginError::new("L3_STDIO_ERROR", "缺少子进程 stdout"))?;
        let stderr = child.take_stderr();

        let stderr_ring = Arc::new(Mutex::new(RedactedLogRing::default()));
        let stderr_thread = stderr.map(|mut err_pipe| {
            let ring = Arc::clone(&stderr_ring);
            std::thread::spawn(move || {
                let mut tmp = [0u8; 1024];
                let mut line = Vec::new();
                let mut overflow = false;
                while let Ok(n) = err_pipe.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    for &b in &tmp[..n] {
                        if b == b'\n' {
                            if !overflow {
                                ring.lock()
                                    .unwrap()
                                    .push_line(String::from_utf8_lossy(&line).trim_end());
                            }
                            line.clear();
                            overflow = false;
                        } else if line.len() < STDERR_RING_LIMIT_BYTES {
                            line.push(b);
                        } else {
                            // 丢弃超长整行，避免把被截断的凭据尾部写入日志。
                            overflow = true;
                        }
                    }
                }
                if !overflow && !line.is_empty() {
                    ring.lock()
                        .unwrap()
                        .push_line(String::from_utf8_lossy(&line).trim_end());
                }
            })
        });

        let (tx, rx) = mpsc::sync_channel(8);
        let stop_bg = Arc::clone(&stopping);
        let reader_thread = std::thread::spawn(move || {
            let mut limit = MAX_L3_MESSAGE_BYTES;
            let mut first = true;
            let mut raw_buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => {
                        if !stop_bg.load(Ordering::Acquire) {
                            let _ = tx.send(Err("子进程 stdout 已关闭 (EOF)".into()));
                        }
                        break;
                    }
                    Ok(n) => {
                        raw_buf.extend_from_slice(&chunk[..n]);
                        loop {
                            match try_decode_frame(protocol, &mut raw_buf, limit) {
                                Ok(Some(msg)) => {
                                    if first {
                                        if let L3Message::HandshakeResp(resp) = &msg {
                                            limit = limit.min(resp.max_message_bytes as usize);
                                        }
                                        first = false;
                                    }
                                    if tx.send(Ok(msg)).is_err() {
                                        return;
                                    }
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    let _ = tx.send(Err(e.to_string()));
                                    return;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if !stop_bg.load(Ordering::Acquire) {
                            let _ = tx.send(Err(format!("读取 stdout 失败：{e}")));
                        }
                        break;
                    }
                }
            }
        });

        let instance_id = fresh_l3_instance_id(plugin_id);
        let mut client = Self {
            protocol,
            instance_id: instance_id.clone(),
            generation,
            cold_start_ms: 0.0,
            max_message_bytes: MAX_L3_MESSAGE_BYTES,
            stopping,
            child: Some(child),
            #[cfg(unix)]
            unix_handle: None,
            stdin,
            rx,
            stderr_ring,
            reader_thread: Some(reader_thread),
            stderr_thread,
        };

        let hs = L3Message::HandshakeReq(L3HandshakeReq {
            protocol_version: L3_PROTOCOL_VERSION,
            host_api_version: "1.0.0".into(),
            workspace_id: workspace_id.into(),
            plugin_id: plugin_id.into(),
            instance_id,
            generation,
            max_message_bytes: MAX_L3_MESSAGE_BYTES as u32,
        });
        if let Err(err) = client.send(&hs, t0 + handshake_timeout) {
            client.shutdown();
            return Err(err);
        }

        match client
            .rx
            .recv_timeout(handshake_timeout.saturating_sub(t0.elapsed()))
        {
            Ok(Ok(L3Message::HandshakeResp(resp))) if resp.accepted => {
                if resp.protocol_version != L3_PROTOCOL_VERSION
                    || !semver::Version::parse(&resp.api_version).is_ok_and(|v| v.major == 1)
                    || resp.interfaces.is_empty()
                    || resp.max_message_bytes < 1024
                {
                    return Err(PluginError::new(
                        "L3_HANDSHAKE_INVALID",
                        "协议、接口、API 版本或帧大小不兼容",
                    ));
                }
                client.max_message_bytes =
                    (resp.max_message_bytes as usize).min(MAX_L3_MESSAGE_BYTES);
                client.cold_start_ms = t0.elapsed().as_secs_f64() * 1000.0;
                Ok(client)
            }
            Ok(Ok(L3Message::HandshakeResp(resp))) => {
                client.shutdown();
                Err(PluginError::new("L3_HANDSHAKE_REJECTED", resp.error))
            }
            Ok(Ok(other)) => {
                client.shutdown();
                Err(PluginError::new(
                    "L3_HANDSHAKE_INVALID",
                    format!("期望握手响应，收到 {other:?}"),
                ))
            }
            Ok(Err(e)) => {
                let log = client.recent_stderr();
                client.shutdown();
                Err(PluginError::new(
                    "L3_HANDSHAKE_FAILED",
                    format!("{e} {log}").trim().to_owned(),
                ))
            }
            Err(_) => {
                client.shutdown();
                Err(PluginError::new("L3_HANDSHAKE_TIMEOUT", "L3 握手超时"))
            }
        }
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn cold_start_ms(&self) -> f64 {
        self.cold_start_ms
    }

    pub fn recent_stderr(&self) -> String {
        self.stderr_ring.lock().unwrap().contents()
    }

    fn send(&mut self, msg: &L3Message, deadline: Instant) -> Result<(), PluginError> {
        let frame = encode_frame(self.protocol, msg, self.max_message_bytes)
            .map_err(|e| PluginError::new("L3_ENCODE_ERROR", e.to_string()))?;
        let Some(mut stdin) = self.stdin.take() else {
            return Err(PluginError::new("L3_CLOSED", "子进程 stdin 已关闭"));
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = stdin.write_all(&frame).and_then(|_| stdin.flush());
            let _ = tx.send((stdin, result));
        });
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((stdin, Ok(()))) => {
                self.stdin = Some(stdin);
                Ok(())
            }
            _ => {
                self.shutdown();
                Err(PluginError::new("L3_WRITE_FAILED", "写入管道失败或超时"))
            }
        }
    }

    /// 探活（15 秒间隔调用）。
    pub fn health_ping(&mut self, timeout: Duration) -> Result<u64, PluginError> {
        let seq = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now() + timeout;
        self.send(&L3Message::HealthPing(seq), deadline)?;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(PluginError::new("L3_PING_TIMEOUT", "L3 探活超时"));
            }
            match self.rx.recv_timeout(rem) {
                Ok(Ok(L3Message::HealthPong(s))) if s == seq => return Ok(s),
                Ok(Ok(_)) => continue,
                Ok(Err(e)) => return Err(PluginError::new("L3_PROCESS_EXITED", e)),
                Err(_) => return Err(PluginError::new("L3_PING_TIMEOUT", "L3 探活超时")),
            }
        }
    }

    /// 发起一次 L3 请求，支持分块流重组、取消指令下发和有副作用防重放保护。
    pub fn call(
        &mut self,
        method: &str,
        params_json: &str,
        deadline_ms: u64,
        side_effectful: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<L3CallResult, PluginError> {
        let cancels: Vec<&AtomicBool> = cancel.into_iter().collect();
        self.call_with_cancels(method, params_json, deadline_ms, side_effectful, &cancels)
    }

    pub fn call_with_cancels(
        &mut self,
        method: &str,
        params_json: &str,
        deadline_ms: u64,
        side_effectful: bool,
        cancels: &[&AtomicBool],
    ) -> Result<L3CallResult, PluginError> {
        let is_cancelled = || cancels.iter().any(|c| c.load(Ordering::Acquire));
        if is_cancelled() {
            return Err(PluginError::new("CANCELLED", "请求已取消，未发送"));
        }
        let id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now()
            .checked_add(Duration::from_millis(deadline_ms.max(1)))
            .ok_or_else(|| PluginError::new("INVALID_REQUEST", "截止时间无效"))?;
        self.send(
            &L3Message::Request(L3Request {
                id,
                method: method.to_owned(),
                params_json: params_json.to_owned(),
                deadline_ms,
                side_effectful,
            }),
            deadline,
        )
        .map_err(|e| {
            if side_effectful && e.code == "L3_WRITE_FAILED" {
                PluginError::new("RESULT_UNKNOWN", "发送期间连接中断，操作结果未知")
            } else {
                e
            }
        })?;
        let mut chunks = Vec::new();
        let mut next_seq = 0;
        let mut last = false;
        let invalid_chunk = || {
            PluginError::new(
                if side_effectful {
                    "RESULT_UNKNOWN"
                } else {
                    "L3_INVALID_CHUNK"
                },
                "分块乱序、不完整或总量超过 32 MiB",
            )
        };
        let mut cancel_sent = false;

        loop {
            if !cancel_sent && is_cancelled() {
                cancel_sent = true;
                let _ = self.send(
                    &L3Message::Cancel(L3Cancel {
                        target_id: id,
                        reason: "cancelled by host".into(),
                    }),
                    deadline,
                );
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                self.shutdown();
                return if side_effectful {
                    Err(PluginError::new(
                        "RESULT_UNKNOWN",
                        "有副作用请求超时，结果未知且禁止自动重放",
                    ))
                } else {
                    Err(PluginError::new(
                        "L3_TIMEOUT",
                        format!("L3 请求超时：{method}"),
                    ))
                };
            }
            let slice = rem.min(Duration::from_millis(20));
            match self.rx.recv_timeout(slice) {
                Ok(Ok(L3Message::Chunk(c))) if c.request_id == id => {
                    if last
                        || c.seq != next_seq
                        || c.seq >= 262_144
                        || chunks.len() + c.payload.len() > 32 * 1024 * 1024
                    {
                        self.shutdown();
                        return Err(invalid_chunk());
                    }
                    next_seq += 1;
                    last = c.is_last;
                    chunks.extend_from_slice(&c.payload);
                }
                Ok(Ok(L3Message::Response(resp))) if resp.id == id => {
                    if resp.ok && next_seq > 0 && !last {
                        self.shutdown();
                        return Err(invalid_chunk());
                    }
                    return Self::decode_response(resp, chunks);
                }
                Ok(Ok(_)) => continue,
                Ok(Err(e)) => {
                    return if side_effectful {
                        Err(PluginError::new(
                            "RESULT_UNKNOWN",
                            format!("有副作用请求期间进程异常退出，结果未知且禁止自动重放：{e}"),
                        ))
                    } else {
                        Err(PluginError::new("L3_PROCESS_CRASHED", e))
                    };
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return if side_effectful {
                        Err(PluginError::new(
                            "RESULT_UNKNOWN",
                            "有副作用请求期间通道断开，结果未知且禁止自动重放",
                        ))
                    } else {
                        Err(PluginError::new("L3_DISCONNECTED", "L3 读取线程已退出"))
                    };
                }
            }
        }
    }

    fn decode_response(resp: L3Response, chunks: Vec<u8>) -> Result<L3CallResult, PluginError> {
        if resp.ok {
            Ok(L3CallResult {
                result_json: resp.result_json,
                chunks,
            })
        } else {
            Err(PluginError::new(resp.error_code, resp.error_message))
        }
    }

    /// 安全终止并回收子进程及读取线程。
    pub fn shutdown(&mut self) {
        self.stopping.store(true, Ordering::Release);
        #[cfg(unix)]
        if let Some(sock) = self.unix_handle.take() {
            let _ = sock.shutdown(std::net::Shutdown::Both);
        }
        self.stdin.take();
        // 先断开有界队列，让等待发送的读取线程退出，再回收线程。
        self.rx = mpsc::channel().1;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill_child();
            let _ = child.wait_code();
        }
        if let Some(t) = self.reader_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for L3ProcessClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 单个受监管 L3 插件的运行状态快照（供设置页与诊断接口展示）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct L3RuntimeStatus {
    pub running: bool,
    pub faulted: bool,
    pub restart_count: u64,
    pub redacted_log: String,
}

struct SupervisedEntry {
    breaker: CrashSupervisorState,
    client: Option<L3ProcessClient>,
    restart_after: Option<Instant>,
    last_probe: Instant,
    restart_count: u64,
    last_log: String,
    started_once: bool,
    first_party_vcs: bool,
}

impl SupervisedEntry {
    fn crashed(&mut self, now: Instant) {
        self.client.take();
        self.restart_after = match self.breaker.record_crash(now) {
            CrashAction::RestartAfter(wait) => Some(now + wait),
            CrashAction::TripCircuitBreaker => None,
        };
    }
}

struct SupervisedSlot {
    // 目录切换时只读代次，不必等正在执行的 RPC 结束。
    generation: AtomicU64,
    state: Mutex<SupervisedEntry>,
}

type L3EntryMap = std::collections::BTreeMap<(std::path::PathBuf, String), Arc<SupervisedSlot>>;

/// 按 `(workspace_root, plugin_id)` 托管 L3 独立进程的统一监管调度器：
/// 负责受控启动、15 秒探活、1/3/10s 退避、60 秒 3 次崩溃熔断与 4 KiB 脱敏日志。
/// 每个插件持有独立锁，单插件阻塞或探活不会阻塞其他插件或状态查询。
#[derive(Default)]
pub struct L3Supervisor {
    entries: Mutex<L3EntryMap>,
    stopping: AtomicBool,
}

impl L3Supervisor {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ensure_running_sandboxed(
        &self,
        workspace_root: &std::path::Path,
        plugin_id: &str,
        program: &str,
        args: &[String],
        policy: &PluginSandboxPolicy,
        protocol: L3Protocol,
        generation: u64,
        handshake_timeout: Duration,
    ) -> Result<String, PluginError> {
        let key = (workspace_root.to_path_buf(), plugin_id.to_owned());
        // 先占用这个插件的槽位，避免并发首次调用各自拉起一个进程。
        let slot = {
            let mut entries = self.entries.lock().unwrap();
            if self.stopping.load(Ordering::Acquire) {
                return Err(PluginError::new("PLUGIN_STALE", "插件宿主正在退出"));
            }
            Arc::clone(entries.entry(key.clone()).or_insert_with(|| {
                Arc::new(SupervisedSlot {
                    generation: AtomicU64::new(generation),
                    state: Mutex::new(SupervisedEntry {
                        breaker: CrashSupervisorState::new(generation),
                        client: None,
                        restart_after: None,
                        last_probe: Instant::now(),
                        restart_count: 0,
                        last_log: String::new(),
                        started_once: false,
                        first_party_vcs: policy.is_first_party_vcs(),
                    }),
                })
            }))
        };
        let mut entry = slot.state.lock().unwrap();
        let current = || {
            self.entries
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|s| Arc::ptr_eq(s, &slot))
        };
        let previous = slot.generation.load(Ordering::Acquire);
        if !current() || generation < previous {
            return Err(PluginError::new("PLUGIN_STALE", "插件进程已被停用或重载"));
        }
        if let Some(client) = &entry.client
            && previous == generation
            && entry.first_party_vcs == policy.is_first_party_vcs()
        {
            return Ok(client.instance_id().to_owned());
        }
        let sandbox_changed = entry.client.is_some()
            && previous == generation
            && entry.first_party_vcs != policy.is_first_party_vcs();
        if sandbox_changed {
            // 权限升降级（如撤销 vcs 授权）必须立刻停掉旧进程，不能沿用旧沙箱。
            entry.client.take();
        }
        let now = Instant::now();
        if entry.breaker.is_faulted() {
            return Err(PluginError::new(
                "L3_CIRCUIT_OPEN",
                format!("插件 `{plugin_id}` 60 秒内崩溃过多，已触发熔断"),
            ));
        }
        if let Some(after) = entry.restart_after
            && now < after
        {
            return Err(PluginError::new(
                "L3_BACKOFF",
                format!(
                    "插件 `{plugin_id}` 正在退避重启（剩余 {}ms）",
                    after.saturating_duration_since(now).as_millis()
                ),
            ));
        }
        if generation != previous {
            slot.generation.store(generation, Ordering::Release);
            entry.client.take();
            entry.breaker = CrashSupervisorState::new(generation);
        }
        let ws_str = workspace_root.to_string_lossy().into_owned();
        let client = L3ProcessClient::spawn_sandboxed(
            program,
            args,
            policy,
            protocol,
            &ws_str,
            plugin_id,
            generation,
            handshake_timeout,
        )
        .inspect_err(|_| entry.crashed(Instant::now()))?;
        if !current() {
            return Err(PluginError::new("PLUGIN_STALE", "插件进程已被停用或重载"));
        }
        let inst_id = client.instance_id().to_owned();
        if entry.started_once {
            entry.restart_count += 1;
        }
        entry.started_once = true;
        entry.restart_after = None;
        entry.last_probe = now;
        entry.first_party_vcs = policy.is_first_party_vcs();
        entry.client = Some(client);
        Ok(inst_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn call_plugin(
        &self,
        workspace_root: &std::path::Path,
        plugin_id: &str,
        method: &str,
        params_json: &str,
        deadline_ms: u64,
        side_effectful: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<L3CallResult, PluginError> {
        let cancels: Vec<&AtomicBool> = cancel.into_iter().collect();
        self.call_plugin_with_cancels(
            workspace_root,
            plugin_id,
            method,
            params_json,
            deadline_ms,
            side_effectful,
            &cancels,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn call_plugin_with_cancels(
        &self,
        workspace_root: &std::path::Path,
        plugin_id: &str,
        method: &str,
        params_json: &str,
        deadline_ms: u64,
        side_effectful: bool,
        cancels: &[&AtomicBool],
    ) -> Result<L3CallResult, PluginError> {
        let key = (workspace_root.to_path_buf(), plugin_id.to_owned());
        let entry_arc = self
            .entries
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .ok_or_else(|| {
                PluginError::new(
                    "L3_NOT_RUNNING",
                    format!("插件 `{plugin_id}` L3 进程未启动"),
                )
            })?;
        let mut entry = entry_arc.state.lock().unwrap();
        if !self
            .entries
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|s| Arc::ptr_eq(s, &entry_arc))
        {
            return Err(PluginError::new("PLUGIN_STALE", "插件进程已被停用或重载"));
        }
        if entry.breaker.is_faulted() {
            return Err(PluginError::new(
                "L3_CIRCUIT_OPEN",
                format!("插件 `{plugin_id}` 已熔断"),
            ));
        }
        let Some(client) = entry.client.as_mut() else {
            return Err(PluginError::new(
                "L3_NOT_RUNNING",
                format!("插件 `{plugin_id}` L3 进程未就绪"),
            ));
        };
        let res =
            client.call_with_cancels(method, params_json, deadline_ms, side_effectful, cancels);
        entry.last_log = client.recent_stderr();
        if let Err(ref err) = res
            && matches!(
                err.code.as_str(),
                "L3_PROCESS_CRASHED"
                    | "L3_DISCONNECTED"
                    | "L3_WRITE_FAILED"
                    | "L3_INVALID_CHUNK"
                    | "L3_TIMEOUT"
                    | "RESULT_UNKNOWN"
            )
        {
            entry.crashed(Instant::now());
        }
        res
    }

    pub fn probe_all(&self, now: Instant) -> usize {
        let snapshot: Vec<Arc<SupervisedSlot>> =
            self.entries.lock().unwrap().values().cloned().collect();
        let mut probed = 0usize;
        for arc in snapshot {
            let Ok(mut entry) = arc.state.try_lock() else {
                continue;
            };
            if now.saturating_duration_since(entry.last_probe) < HEALTH_PROBE_INTERVAL {
                continue;
            }
            if entry.client.is_none() {
                continue;
            }
            entry.last_probe = now;
            probed += 1;
            let Some(client) = entry.client.as_mut() else {
                continue;
            };
            let res = client.health_ping(Duration::from_secs(2));
            entry.last_log = client.recent_stderr();
            if res.is_err() {
                entry.crashed(now);
            }
        }
        probed
    }

    pub fn shutdown_all(&self) {
        self.stopping.store(true, Ordering::Release);
        let removed = std::mem::take(&mut *self.entries.lock().unwrap());
        for slot in removed.into_values() {
            if let Ok(mut entry) = slot.state.lock() {
                entry.client.take();
            }
        }
    }

    pub fn sync_catalog(&self, catalog: &super::scope::WorkspaceCatalog) {
        let ws = &catalog.workspace_root;
        let removed: Vec<Arc<SupervisedSlot>> = {
            let mut entries = self.entries.lock().unwrap();
            let stale_keys: Vec<_> = entries
                .iter()
                .filter(|((root, pid), slot)| {
                    root == ws
                        && !catalog.instances.get(pid).is_some_and(|cur| {
                            cur.reference.generation == slot.generation.load(Ordering::Acquire)
                                && matches!(
                                    cur.state,
                                    harnix_plugin::State::Loaded | harnix_plugin::State::Active
                                )
                        })
                })
                .map(|(key, _)| key.clone())
                .collect();
            stale_keys
                .into_iter()
                .filter_map(|k| entries.remove(&k))
                .collect()
        };
        for arc in removed {
            if let Ok(mut entry) = arc.state.lock() {
                let _ = entry.client.take();
            }
        }
    }

    pub fn status(&self, workspace_root: &std::path::Path, plugin_id: &str) -> L3RuntimeStatus {
        let key = (workspace_root.to_path_buf(), plugin_id.to_owned());
        let Some(arc) = self.entries.lock().unwrap().get(&key).cloned() else {
            return L3RuntimeStatus::default();
        };
        match arc.state.try_lock() {
            Ok(entry) => {
                let log = entry
                    .client
                    .as_ref()
                    .map(L3ProcessClient::recent_stderr)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| entry.last_log.clone());
                L3RuntimeStatus {
                    running: entry.client.is_some(),
                    faulted: entry.breaker.is_faulted(),
                    restart_count: entry.restart_count,
                    redacted_log: log,
                }
            }
            Err(_) => L3RuntimeStatus {
                running: true,
                faulted: false,
                restart_count: 0,
                redacted_log: String::new(),
            },
        }
    }
}

impl super::PluginHost {
    /// 先按清单和当前授权构造启动参数。重启也走这里，不沿用旧的授权。
    fn process_launch(
        &self,
        ctx: &super::RequestContext,
        id: &str,
    ) -> Result<ProcessLaunch, PluginError> {
        if !self.runtimes.process {
            return Err(PluginError::new("RUNTIME_UNAVAILABLE", "未开启进程插件"));
        }
        let root = &ctx.workspace_root;
        let lease = self.scopes.begin_use(root, id)?;
        let snap = self.snapshot(root);
        let instance = &snap
            .instances
            .get(id)
            .ok_or_else(super::batch::stale)?
            .reference;
        let pkg = &snap
            .resources
            .get(id)
            .ok_or_else(super::batch::stale)?
            .package;
        let config = pkg
            .manifest
            .runtime
            .as_ref()
            .and_then(|r| r.process.as_ref())
            .ok_or_else(|| PluginError::new("RUNTIME_UNAVAILABLE", "没有进程入口"))?;
        if config.transport != "stdio" {
            return Err(PluginError::new(
                "RUNTIME_UNAVAILABLE",
                "自动启动只支持 stdio 传输",
            ));
        }
        let entry =
            harnix_plugin::normalize_rel_path(&config.entry).ok_or_else(super::batch::invalid)?;
        self.require_grant(
            ctx,
            id,
            harnix_plugin::Action {
                resource: "proc".into(),
                action: "exec".into(),
                target: entry.clone(),
                requires_write_control: true,
                is_text_declaration_only: false,
            },
        )?;
        if !harnix_plugin::capability::allows_command(
            &pkg.manifest.capabilities,
            &entry,
            &config.args,
        ) {
            return Err(PluginError::new(
                "CAPABILITY_DENIED",
                "进程启动参数不在声明范围内",
            ));
        }
        let protocol = L3Protocol::parse(&config.protocol).map_err(|_| super::batch::invalid())?;
        let token = self
            .scopes
            .cancel_token(root, &instance.instance_id)
            .ok_or_else(super::batch::stale)?;
        Ok(ProcessLaunch {
            _lease: lease,
            token,
            store: Arc::clone(&self.store),
            supervisor: Arc::clone(&self.l3_supervisor),
            user: ctx.user_id.clone(),
            reference: pkg.package_ref.clone(),
            root: root.clone(),
            generation: instance.generation,
            entry,
            args: config.args.clone(),
            protocol,
        })
    }

    pub(super) fn cancel_process_action(
        &self,
        workspace_root: &std::path::Path,
        plugin_id: &str,
    ) -> bool {
        let key = (workspace_root.to_path_buf(), plugin_id.to_owned());
        let mut hit = false;
        if let Some(flags) = self.l3_action_cancels.lock().unwrap().get(&key) {
            for flag in flags.values() {
                flag.store(true, Ordering::Release);
                hit = true;
            }
        }
        hit
    }

    pub(super) async fn call_process(
        &self,
        ctx: &super::RequestContext,
        id: &str,
        method: &'static str,
        params: String,
    ) -> Result<L3CallResult, PluginError> {
        self.call_process_with_options(ctx, id, method, params, 5000, true)
            .await
    }

    pub(super) async fn call_process_with_options(
        &self,
        ctx: &super::RequestContext,
        id: &str,
        method: &'static str,
        params: String,
        deadline_ms: u64,
        side_effectful: bool,
    ) -> Result<L3CallResult, PluginError> {
        static NEXT_CANCEL_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let launch = self.process_launch(ctx, id)?;
        let action_cancel = Arc::new(AtomicBool::new(false));
        let call_id = NEXT_CANCEL_ID.fetch_add(1, Ordering::Relaxed);
        let cancel_key = (launch.root.clone(), launch.reference.id.clone());
        let cancels_map = Arc::clone(&self.l3_action_cancels);
        cancels_map
            .lock()
            .unwrap()
            .entry(cancel_key.clone())
            .or_default()
            .insert(call_id, Arc::clone(&action_cancel));
        tokio::task::spawn_blocking(move || {
            struct Guard {
                map: super::L3ActionCancelMap,
                key: (std::path::PathBuf, String),
                call_id: u64,
            }
            impl Drop for Guard {
                fn drop(&mut self) {
                    let mut map = self.map.lock().unwrap();
                    if let Some(inner) = map.get_mut(&self.key) {
                        inner.remove(&self.call_id);
                        if inner.is_empty() {
                            map.remove(&self.key);
                        }
                    }
                }
            }
            let _guard = Guard {
                map: cancels_map,
                key: cancel_key,
                call_id,
            };
            launch.ensure()?;
            let cancels: [&AtomicBool; 2] = [&launch.token, &action_cancel];
            launch.supervisor.call_plugin_with_cancels(
                &launch.root,
                &launch.reference.id,
                method,
                &params,
                deadline_ms,
                side_effectful,
                &cancels,
            )
        })
        .await
        .map_err(|e| PluginError::new("L3_JOIN_ERROR", e.to_string()))?
    }

    /// 只重启进程，不重发导致退出的请求。
    pub fn maintain_processes(&self, now: Instant) {
        let supervisor = &self.l3_supervisor;
        supervisor.probe_all(now);
        let due: Vec<_> = supervisor
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(key, slot)| {
                let state = slot.state.try_lock().ok()?;
                state
                    .restart_after
                    .filter(|when| *when <= now)
                    .map(|_| (key.clone(), slot.clone()))
            })
            .collect();
        for ((root, id), slot) in due {
            let ctx = super::RequestContext {
                user_id: super::current_host_user(),
                client_id: 0,
                catalog_revision: self.snapshot(&root).revision,
                control_generation: self.current_control_gen_fn(0)(&root),
                workspace_root: root.clone(),
            };
            let result = self.process_launch(&ctx, &id).and_then(|launch| {
                if launch.generation != slot.generation.load(Ordering::Acquire) {
                    return Err(super::batch::stale());
                }
                launch.ensure()
            });
            if let Err(e) = result {
                if e.code != "L3_BACKOFF"
                    && let Ok(mut state) = slot.state.try_lock()
                    && state.restart_after.is_some_and(|t| t <= now)
                {
                    state.restart_after = None;
                }
                let _ = self.journal.record(
                    "plugin_process_restart",
                    &ctx.user_id,
                    &root,
                    &id,
                    "failed",
                    serde_json::json!({"error":e.code}),
                );
            }
        }
    }
}

struct ProcessLaunch {
    _lease: super::scope::UseLease,
    token: Arc<AtomicBool>,
    store: Arc<super::store::Store>,
    supervisor: Arc<L3Supervisor>,
    user: String,
    reference: harnix_plugin::PackageRef,
    root: std::path::PathBuf,
    generation: u64,
    entry: String,
    args: Vec<String>,
    protocol: L3Protocol,
}
/// 仅对通过宿主信任公钥验签、匹配 `required_publishers` 官方来源且经策略判定获授工作区 VCS 权限的第一方 `harnix.svn` 放行受控沙箱。
pub fn is_verified_first_party_vcs(
    verify_policy: &super::verify::VerifyPolicy,
    verified: &super::verify::VerifiedPackage,
    user_id: &str,
    workspace_root: &str,
    grants: &[harnix_plugin::CapabilityGrant],
) -> bool {
    let manifest = &verified.package.manifest;
    let Some(expected_publisher) = verify_policy.expected_publisher.as_deref() else {
        return false;
    };
    if verify_policy.origin_kind != harnix_plugin::SourceKind::Official
        || verified.signature_status != format!("verified:{expected_publisher}")
        || manifest.id != "harnix.svn"
    {
        return false;
    }
    let dummy_ref = harnix_plugin::InstanceRef {
        workspace: workspace_root.to_owned(),
        plugin_id: manifest.id.clone(),
        instance_id: "vcs-policy-check".to_owned(),
        generation: 1,
    };
    let call_ctx = harnix_plugin::CallContext {
        user_id: user_id.to_owned(),
        workspace: workspace_root.to_owned(),
        package: verified.package.package_ref.clone(),
        target_instance: dummy_ref.clone(),
        active_instance: Some(dummy_ref),
        has_workspace_access: true,
        has_write_control: true,
        caller_allows: true,
        manifest_capabilities: manifest.capabilities.clone(),
        grants: grants.to_vec(),
        host_policy_denies: vec![],
        agent_limits: harnix_plugin::AgentLimits::default(),
        interactive: false,
    };
    manifest
        .capabilities
        .iter()
        .filter(|c| c.resource == "vcs" && matches!(c.action.as_str(), "read" | "write"))
        .any(|c| {
            c.scope.iter().any(|target| {
                harnix_plugin::decide(
                    &call_ctx,
                    &harnix_plugin::Action {
                        resource: "vcs".into(),
                        action: c.action.clone(),
                        target: target.clone(),
                        requires_write_control: c.action == "write",
                        is_text_declaration_only: false,
                    },
                ) == harnix_plugin::Decision::Allow
            })
        })
}

impl ProcessLaunch {
    fn ensure(&self) -> Result<(), PluginError> {
        let id = &self.reference.id;
        let batch = self.store.batch(&self.root)?;
        let ledger = self.store.read_ledger()?;
        let record = batch
            .selected
            .get(id)
            .and_then(|key| ledger.records.get(key))
            .ok_or_else(super::batch::stale)?;
        if record.package != self.reference || self.token.load(Ordering::Acquire) {
            return Err(super::batch::stale());
        }
        let verified = self
            .store
            .verify_record(record, batch.approvals.get(id).copied().unwrap_or_default())?;
        let dir = self.store.object_dir(&self.reference.content_sha256);
        let program = dir.join(&self.entry);
        let private = super::sandbox::plugin_private_dir(
            self.store.home(),
            &self.user,
            &self.root,
            id,
            &self.reference.source,
        )?;
        let verify_policy = self.store.policy.verification(id, &self.reference.source);
        let plugin_grants = batch
            .grants
            .grants
            .get(id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let policy = if is_verified_first_party_vcs(
            &verify_policy,
            &verified,
            &self.user,
            &batch.canonical_root,
            plugin_grants,
        ) {
            PluginSandboxPolicy::for_first_party_vcs(dir, private, &self.root, self.store.home())
        } else {
            PluginSandboxPolicy::for_plugin(dir, private, &self.root, self.store.home())
        };
        if self.token.load(Ordering::Acquire) {
            return Err(super::batch::stale());
        }
        self.supervisor.ensure_running_sandboxed(
            &self.root,
            id,
            program.to_str().ok_or_else(super::batch::invalid)?,
            &self.args,
            &policy,
            self.protocol,
            self.generation,
            Duration::from_secs(5),
        )?;
        Ok(())
    }
}
