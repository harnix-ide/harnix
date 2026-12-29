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
    stdin: Option<Box<dyn Write + Send>>,
    rx: mpsc::Receiver<Result<L3Message, String>>,
    stderr_ring: Arc<Mutex<RedactedLogRing>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
}

impl L3ProcessClient {
    /// 启动子进程（可选使用 `PluginSandbox::spawn_stdio`），并完成显式协议握手。
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_and_handshake(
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
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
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
            if !cancel_sent && cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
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
