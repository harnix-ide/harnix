//! 沙箱策略模型、环境变量清洗、两档降级门控与后端抽象（ADR 0002 转正）。

use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// 沙箱不可用时的降级策略（D65 两档 UX）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DegradePolicy {
    /// 第一档默认拒绝：未建立 OS 沙箱绝不执行命令。
    #[default]
    FailClosed,
    /// 第二档显式风险接受：仅当确认外层容器/VM 隔离存在且用户逐次批准时允许放行。
    OuterIsolationExplicitAccept {
        outer_isolation_verified: bool,
        user_approved: bool,
    },
}

/// 沙箱执行错误。
#[derive(Debug)]
pub enum SandboxError {
    UnavailableFailClosed(String),
    PolicyInvalid(String),
    Io(io::Error),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnavailableFailClosed(msg) => {
                write!(f, "沙箱不可用已默认拒绝（第一档）: {msg}")
            }
            Self::PolicyInvalid(msg) => write!(f, "沙箱策略非法: {msg}"),
            Self::Io(err) => write!(f, "I/O 错误: {err}"),
        }
    }
}

impl std::error::Error for SandboxError {}

impl From<io::Error> for SandboxError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// 沙箱策略配置。
#[derive(Debug, Clone)]
pub struct SandboxPolicy {
    pub workspace_root: PathBuf,
    pub scratch_dir: PathBuf,
    pub deny_read_paths: Vec<PathBuf>,
    pub readonly_subpaths: Vec<PathBuf>,
    pub proxy_port: Option<u16>,
    pub proxy_uds: Option<PathBuf>,
    pub extra_env: Vec<(String, String)>,
}

impl SandboxPolicy {
    /// 为指定工作区构建默认安全沙箱策略：屏蔽敏感凭证路径读取并锁定高危子路径只读。
    pub fn default_for_workspace(workspace_root: PathBuf, scratch_dir: PathBuf) -> Self {
        let mut deny_read_paths = Vec::new();
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            let h = PathBuf::from(home);
            for rel in [
                ".ssh",
                ".aws",
                ".gnupg",
                ".config/gh",
                ".kube",
                ".docker",
                ".netrc",
            ] {
                deny_read_paths.push(h.join(rel));
            }
        }
        let readonly_subpaths = vec![
            workspace_root.join(".git/hooks"),
            workspace_root.join(".git/config"),
            workspace_root.join(".gitattributes"),
            workspace_root.join(".cargo/config.toml"),
            workspace_root.join(".cargo/config"),
            workspace_root.join(".envrc"),
            workspace_root.join(".github/workflows"),
        ];
        Self {
            workspace_root,
            scratch_dir,
            deny_read_paths,
            readonly_subpaths,
            proxy_port: None,
            proxy_uds: None,
            extra_env: Vec::new(),
        }
    }
}

/// 沙箱执行返回结果。
#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

/// 沙箱命令实时流式输出回调：`(stream: "stdout"|"stderr", chunk)`。
pub type CommandOutputCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// 沙箱命令运行时控制参数：超时、取消标记与流式输出回调。
#[derive(Clone, Default)]
pub struct CommandRunOptions {
    pub timeout: Option<Duration>,
    pub cancel_flag: Option<Arc<AtomicBool>>,
    pub on_output: Option<CommandOutputCallback>,
}

/// 后台长驻沙箱进程的增量轮询快照。
#[derive(Debug, Clone)]
pub struct BackgroundPollSnapshot {
    pub running: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub elapsed_ms: u64,
    pub output_delta: String,
    pub total_bytes: usize,
}

struct BackgroundLogState {
    bytes: Vec<u8>,
    read_cursor: usize,
    truncated: bool,
}

/// 跨平台子进程包装：Unix/macOS 使用标准库 Child，Windows 使用 AppContainer 子进程。
pub(crate) enum SandboxChild {
    Std(std::process::Child),
    #[cfg(windows)]
    Win(harnix_win_sandbox::WinChild),
}

impl SandboxChild {
    fn id(&self) -> u32 {
        match self {
            Self::Std(child) => child.id(),
            #[cfg(windows)]
            Self::Win(child) => child.id(),
        }
    }

    fn try_wait_code(&mut self) -> io::Result<Option<i32>> {
        match self {
            Self::Std(child) => child
                .try_wait()
                .map(|status| status.map(|s| s.code().unwrap_or(-1))),
            #[cfg(windows)]
            Self::Win(child) => child.try_wait(),
        }
    }

    fn wait_code(&mut self) -> io::Result<i32> {
        match self {
            Self::Std(child) => child.wait().map(|s| s.code().unwrap_or(-1)),
            #[cfg(windows)]
            Self::Win(child) => child.wait(),
        }
    }

    fn kill_child(&mut self) -> io::Result<()> {
        match self {
            Self::Std(child) => child.kill(),
            #[cfg(windows)]
            Self::Win(child) => child.kill(),
        }
    }

    fn take_stdout(&mut self) -> Option<Box<dyn Read + Send>> {
        match self {
            Self::Std(child) => child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            #[cfg(windows)]
            Self::Win(child) => child
                .take_stdout()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        }
    }

    fn take_stderr(&mut self) -> Option<Box<dyn Read + Send>> {
        match self {
            Self::Std(child) => child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            #[cfg(windows)]
            Self::Win(child) => child
                .take_stderr()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        }
    }
}

/// 托管在 OS 沙箱内的后台长驻子进程（支持增量轮询、超时与进程树清理，Drop 自动回收）。
pub struct BackgroundSandboxProcess {
    pid: u32,
    child: Mutex<Option<SandboxChild>>,
    started_at: Instant,
    timeout: Duration,
    log_state: Arc<Mutex<BackgroundLogState>>,
    exit_code: Mutex<Option<i32>>,
    timed_out: AtomicBool,
    finished: AtomicBool,
    stdout_done: Arc<AtomicBool>,
    stderr_done: Arc<AtomicBool>,
    _stdout_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    _stderr_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    _keepalive_dirs: Mutex<Vec<tempfile::TempDir>>,
}

impl BackgroundSandboxProcess {
    pub fn spawn(
        cmd: &mut Command,
        timeout: Duration,
        keepalive_dirs: Vec<tempfile::TempDir>,
    ) -> Result<Self, SandboxError> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = cmd.spawn()?;
        Self::from_child(SandboxChild::Std(child), timeout, keepalive_dirs)
    }

    pub(crate) fn from_child(
        mut child: SandboxChild,
        timeout: Duration,
        keepalive_dirs: Vec<tempfile::TempDir>,
    ) -> Result<Self, SandboxError> {
        let pid = child.id();
        let stdout_pipe = child.take_stdout();
        let stderr_pipe = child.take_stderr();

        let log_state = Arc::new(Mutex::new(BackgroundLogState {
            bytes: Vec::new(),
            read_cursor: 0,
            truncated: false,
        }));
        let stdout_done = Arc::new(AtomicBool::new(false));
        let stderr_done = Arc::new(AtomicBool::new(false));

        let spawn_reader = |pipe: Option<Box<dyn Read + Send>>,
                            state: Arc<Mutex<BackgroundLogState>>,
                            done: Arc<AtomicBool>| {
            std::thread::spawn(move || {
                let Some(mut reader) = pipe else {
                    done.store(true, Ordering::SeqCst);
                    return;
                };
                let mut chunk = [0u8; 4096];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                            if guard.bytes.len() < MAX_CAPTURE_BYTES {
                                let room = MAX_CAPTURE_BYTES - guard.bytes.len();
                                guard.bytes.extend_from_slice(&chunk[..n.min(room)]);
                            } else {
                                guard.truncated = true;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                done.store(true, Ordering::SeqCst);
            })
        };

        let stdout_thread = spawn_reader(
            stdout_pipe.map(|p| Box::new(p) as Box<dyn Read + Send>),
            Arc::clone(&log_state),
            Arc::clone(&stdout_done),
        );
        let stderr_thread = spawn_reader(
            stderr_pipe.map(|p| Box::new(p) as Box<dyn Read + Send>),
            Arc::clone(&log_state),
            Arc::clone(&stderr_done),
        );

        Ok(Self {
            pid,
            child: Mutex::new(Some(child)),
            started_at: Instant::now(),
            timeout,
            log_state,
            exit_code: Mutex::new(None),
            timed_out: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            stdout_done,
            stderr_done,
            _stdout_thread: Mutex::new(Some(stdout_thread)),
            _stderr_thread: Mutex::new(Some(stderr_thread)),
            _keepalive_dirs: Mutex::new(keepalive_dirs),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    fn refresh_status(&self) {
        if self.finished.load(Ordering::SeqCst) {
            return;
        }
        let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let Some(child) = child_guard.as_mut() else {
            self.finished.store(true, Ordering::SeqCst);
            return;
        };
        if let Ok(Some(code)) = child.try_wait_code() {
            *self.exit_code.lock().unwrap_or_else(|e| e.into_inner()) = Some(code);
            self.finished.store(true, Ordering::SeqCst);
            let _ = child_guard.take();
            return;
        }
        if self.started_at.elapsed() >= self.timeout {
            self.timed_out.store(true, Ordering::SeqCst);
            let _ = child.kill_child();
            kill_process_tree(self.pid);
            let code = child.wait_code().ok();
            *self.exit_code.lock().unwrap_or_else(|e| e.into_inner()) = code;
            self.finished.store(true, Ordering::SeqCst);
            let _ = child_guard.take();
        }
    }

    pub fn is_running(&self) -> bool {
        self.refresh_status();
        !self.finished.load(Ordering::SeqCst)
    }

    pub fn status_info(&self) -> (bool, Option<i32>, u64, usize) {
        self.refresh_status();
        let running = !self.finished.load(Ordering::SeqCst);
        let exit_code = *self.exit_code.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed_ms = self.started_at.elapsed().as_millis() as u64;
        let total_bytes = self
            .log_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bytes
            .len();
        (running, exit_code, elapsed_ms, total_bytes)
    }

    fn drain_delta(&self, max_bytes: usize) -> (String, usize) {
        let mut guard = self.log_state.lock().unwrap_or_else(|e| e.into_inner());
        let total = guard.bytes.len();
        if guard.read_cursor >= total {
            return (String::new(), total);
        }
        let end = guard
            .read_cursor
            .saturating_add(max_bytes.max(1))
            .min(total);
        let chunk = String::from_utf8_lossy(&guard.bytes[guard.read_cursor..end]).into_owned();
        guard.read_cursor = end;
        (chunk, total)
    }

    fn snapshot(&self, max_bytes: usize) -> BackgroundPollSnapshot {
        let (output_delta, total_bytes) = self.drain_delta(max_bytes);
        BackgroundPollSnapshot {
            running: !self.finished.load(Ordering::SeqCst),
            exit_code: *self.exit_code.lock().unwrap_or_else(|e| e.into_inner()),
            timed_out: self.timed_out.load(Ordering::SeqCst),
            elapsed_ms: self.started_at.elapsed().as_millis() as u64,
            output_delta,
            total_bytes,
        }
    }

    pub fn poll(&self, wait_ms: u64, max_bytes: usize) -> BackgroundPollSnapshot {
        let deadline = Instant::now() + Duration::from_millis(wait_ms.min(10_000));
        loop {
            self.refresh_status();
            let has_unread = {
                let guard = self.log_state.lock().unwrap_or_else(|e| e.into_inner());
                guard.read_cursor < guard.bytes.len()
            };
            if has_unread || self.finished.load(Ordering::SeqCst) || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(WAIT_POLL_INTERVAL);
        }
        self.snapshot(max_bytes)
    }

    pub fn stop(&self) -> BackgroundPollSnapshot {
        if !self.finished.load(Ordering::SeqCst) {
            let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut child) = child_guard.take() {
                let _ = child.kill_child();
                kill_process_tree(self.pid);
                let code = child.wait_code().ok();
                *self.exit_code.lock().unwrap_or_else(|e| e.into_inner()) = code;
            }
            self.finished.store(true, Ordering::SeqCst);
        }
        let drain_deadline = Instant::now() + Duration::from_millis(300);
        while (!self.stdout_done.load(Ordering::SeqCst) || !self.stderr_done.load(Ordering::SeqCst))
            && Instant::now() < drain_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.stdout_done.load(Ordering::SeqCst)
            && let Some(h) = self
                ._stdout_thread
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
        {
            let _ = h.join();
        }
        if self.stderr_done.load(Ordering::SeqCst)
            && let Some(h) = self
                ._stderr_thread
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
        {
            let _ = h.join();
        }
        self._keepalive_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.snapshot(24 * 1024)
    }
}

impl Drop for BackgroundSandboxProcess {
    fn drop(&mut self) {
        if !self.finished.load(Ordering::SeqCst) {
            let _ = self.stop();
        }
    }
}

const MAX_CAPTURE_BYTES: usize = 2 * 1024 * 1024;
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// 启动子进程并支持超时终止、取消信号中断与分块流式输出（零 unsafe）。
/// 纯安全方式终止指定进程的全部后代进程（避免 `sandbox-exec`/`sh` 被杀后孙进程残留并占住管道）。
#[cfg(unix)]
fn pick_unix_bin(candidates: &[&str], fallback: &str) -> String {
    candidates
        .iter()
        .find(|p| Path::new(p).is_file())
        .copied()
        .unwrap_or(fallback)
        .to_string()
}

#[cfg(unix)]
fn kill_process_tree(root_pid: u32) {
    let ps_bin = pick_unix_bin(&["/bin/ps", "/usr/bin/ps"], "ps");
    let Ok(out) = Command::new(ps_bin)
        .args(["-eo", "pid=,ppid="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(pid_s), Some(ppid_s)) = (parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(pid), Ok(ppid)) = (pid_s.parse::<u32>(), ppid_s.parse::<u32>()) {
            children.entry(ppid).or_default().push(pid);
        }
    }
    let mut stack = vec![root_pid];
    let mut descendants = Vec::new();
    let mut visited = std::collections::HashSet::new();
    visited.insert(root_pid);
    while let Some(cur) = stack.pop() {
        if let Some(kids) = children.get(&cur) {
            for &kid in kids {
                if visited.insert(kid) {
                    stack.push(kid);
                    descendants.push(kid);
                }
            }
        }
    }
    // 逆序先杀叶子孙进程，避免父进程先退出产生孤儿逃逸
    descendants.reverse();
    if descendants.is_empty() {
        return;
    }
    let kill_bin = pick_unix_bin(&["/bin/kill", "/usr/bin/kill"], "kill");
    let mut kill_cmd = Command::new(kill_bin);
    kill_cmd
        .arg("-KILL")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for pid in descendants {
        kill_cmd.arg(pid.to_string());
    }
    let _ = kill_cmd.status();
}

#[cfg(windows)]
fn kill_process_tree(root_pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &root_pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(any(unix, windows)))]
fn kill_process_tree(_root_pid: u32) {}

pub fn spawn_and_wait_cancellable(
    cmd: &mut Command,
    opts: &CommandRunOptions,
) -> Result<CommandOutput, SandboxError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn()?;
    wait_sandbox_child(SandboxChild::Std(child), opts)
}

pub(crate) fn wait_sandbox_child(
    mut child: SandboxChild,
    opts: &CommandRunOptions,
) -> Result<CommandOutput, SandboxError> {
    let stdout_pipe = child.take_stdout();
    let stderr_pipe = child.take_stderr();

    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stdout_done = Arc::new(AtomicBool::new(false));
    let stderr_done = Arc::new(AtomicBool::new(false));

    let spawn_reader = |pipe: Option<Box<dyn Read + Send>>,
                        buf: Arc<Mutex<Vec<u8>>>,
                        done: Arc<AtomicBool>,
                        stream_name: &'static str,
                        cb: Option<CommandOutputCallback>| {
        std::thread::spawn(move || {
            let Some(mut reader) = pipe else {
                done.store(true, Ordering::SeqCst);
                return;
            };
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let slice = &chunk[..n];
                        {
                            let mut guard = buf.lock().unwrap_or_else(|e| e.into_inner());
                            if guard.len() < MAX_CAPTURE_BYTES {
                                let room = MAX_CAPTURE_BYTES - guard.len();
                                guard.extend_from_slice(&slice[..slice.len().min(room)]);
                            }
                        }
                        if let Some(callback) = &cb {
                            let text = String::from_utf8_lossy(slice);
                            callback(stream_name, &text);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            done.store(true, Ordering::SeqCst);
        })
    };

    let stdout_thread = spawn_reader(
        stdout_pipe,
        Arc::clone(&stdout_buf),
        Arc::clone(&stdout_done),
        "stdout",
        opts.on_output.clone(),
    );
    let stderr_thread = spawn_reader(
        stderr_pipe,
        Arc::clone(&stderr_buf),
        Arc::clone(&stderr_done),
        "stderr",
        opts.on_output.clone(),
    );

    let start = Instant::now();
    let mut timed_out = false;
    let mut cancelled = false;
    let exit_code = loop {
        if let Some(flag) = &opts.cancel_flag
            && flag.load(Ordering::SeqCst)
        {
            cancelled = true;
            let _ = child.kill_child();
            kill_process_tree(child.id());
            break child.wait_code()?;
        }
        if let Some(limit) = opts.timeout
            && start.elapsed() >= limit
        {
            timed_out = true;
            let _ = child.kill_child();
            kill_process_tree(child.id());
            break child.wait_code()?;
        }
        match child.try_wait_code()? {
            Some(code) => break code,
            None => std::thread::sleep(WAIT_POLL_INTERVAL),
        }
    };

    if timed_out || cancelled {
        let drain_deadline = Instant::now() + Duration::from_millis(500);
        while (!stdout_done.load(Ordering::SeqCst) || !stderr_done.load(Ordering::SeqCst))
            && Instant::now() < drain_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        if stdout_done.load(Ordering::SeqCst) {
            let _ = stdout_thread.join();
        }
        if stderr_done.load(Ordering::SeqCst) {
            let _ = stderr_thread.join();
        }
    } else {
        // 主进程退出后，若后代进程仍持有 stdout/stderr 管道句柄，直接 join 读取线程会永久阻塞
        // （甚至绕过 timeout/cancel）。先短暂排空输出，再清理仍存活的进程树并关闭管道。
        let drain_deadline = Instant::now() + Duration::from_millis(500);
        while (!stdout_done.load(Ordering::SeqCst) || !stderr_done.load(Ordering::SeqCst))
            && Instant::now() < drain_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !stdout_done.load(Ordering::SeqCst) || !stderr_done.load(Ordering::SeqCst) {
            let _ = child.kill_child();
            kill_process_tree(child.id());
            let grace_deadline = Instant::now() + Duration::from_millis(500);
            while (!stdout_done.load(Ordering::SeqCst) || !stderr_done.load(Ordering::SeqCst))
                && Instant::now() < grace_deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        // 仅 join 已结束的线程；未结束时保留 detached，避免函数返回被孤立后代拖住。
        if stdout_done.load(Ordering::SeqCst) {
            let _ = stdout_thread.join();
        }
        if stderr_done.load(Ordering::SeqCst) {
            let _ = stderr_thread.join();
        }
        drop(child);
    }

    let stdout_bytes = stdout_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let stderr_bytes = stderr_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();

    Ok(CommandOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
        cancelled,
    })
}

/// 沙箱后端统一抽象，隔离底层平台实现细节。
pub trait SandboxBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn run(
        &self,
        policy: &SandboxPolicy,
        cwd: &Path,
        program: &str,
        args: &[&str],
    ) -> Result<CommandOutput, SandboxError>;

    /// 支持超时、取消和实时输出的执行入口（默认转发给 `run` 保持测试替身兼容）。
    fn run_with_options(
        &self,
        policy: &SandboxPolicy,
        cwd: &Path,
        program: &str,
        args: &[&str],
        _opts: &CommandRunOptions,
    ) -> Result<CommandOutput, SandboxError> {
        self.run(policy, cwd, program, args)
    }

    /// 在同一沙箱策略下启动后台长驻进程（默认拒绝，仅真实 OS 沙箱后端实现）。
    fn spawn_background(
        &self,
        _policy: &SandboxPolicy,
        _cwd: &Path,
        _program: &str,
        _args: &[&str],
        _timeout: Duration,
        _keepalive_dirs: Vec<tempfile::TempDir>,
    ) -> Result<BackgroundSandboxProcess, SandboxError> {
        Err(SandboxError::UnavailableFailClosed(format!(
            "后端 {} 不支持后台长驻沙箱进程",
            self.name()
        )))
    }
}

const SENSITIVE_ENV_EXACT: &[&str] = &[
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "NPM_TOKEN",
    "PYPI_TOKEN",
    "SSH_AUTH_SOCK",
    "ALL_PROXY",
    "all_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
];

const SENSITIVE_ENV_PREFIXES: &[&str] = &[
    "OPENAI_",
    "ANTHROPIC_",
    "DEEPSEEK_",
    "DASHSCOPE_",
    "ZHIPU_",
    "MOONSHOT_",
    "MINIMAX_",
    "VOLC_",
    "AWS_",
    "AZURE_OPENAI_",
    "GOOGLE_API_",
    "GEMINI_",
    "HUGGING_FACE_",
    "HF_",
];

/// 判断环境变量名是否属于禁止注入沙箱的敏感变量或外网代理变量。
/// Windows 环境变量名大小写不敏感，必须按大写归一后匹配，避免混合大小写绕过脱敏。
#[cfg(windows)]
pub fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SENSITIVE_ENV_EXACT
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(&upper))
        || SENSITIVE_ENV_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
}

/// 判断环境变量名是否属于禁止注入沙箱的敏感变量或外网代理变量。
#[cfg(not(windows))]
pub fn is_sensitive_env_key(key: &str) -> bool {
    if SENSITIVE_ENV_EXACT.contains(&key) {
        return true;
    }
    SENSITIVE_ENV_PREFIXES
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

#[cfg(windows)]
fn env_key_matches(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

#[cfg(not(windows))]
fn env_key_matches(left: &str, right: &str) -> bool {
    left == right
}

/// 从基础系统环境构建干净的子进程环境变量列表：剥离密钥和外网代理变量。
pub fn build_scrubbed_env(policy: &SandboxPolicy) -> Vec<(String, String)> {
    let mut env_pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| !is_sensitive_env_key(key))
        .collect();

    let tmp_dir = policy.scratch_dir.join("tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);
    env_pairs.retain(|(k, _)| {
        !env_key_matches(k, "TMPDIR") && !env_key_matches(k, "TMP") && !env_key_matches(k, "TEMP")
    });
    let tmp_value = tmp_dir.to_string_lossy().into_owned();
    env_pairs.push(("TMPDIR".to_string(), tmp_value.clone()));
    #[cfg(windows)]
    {
        env_pairs.push(("TMP".to_string(), tmp_value.clone()));
        env_pairs.push(("TEMP".to_string(), tmp_value));
    }

    for (k, v) in &policy.extra_env {
        env_pairs.retain(|(existing, _)| !env_key_matches(existing, k));
        env_pairs.push((k.clone(), v.clone()));
    }
    env_pairs
}

/// 只处理显式离线的 Cargo 校验命令。测试程序自己的 --offline 参数不算。
pub(crate) fn offline_cargo(program: &str, args: &[&str]) -> bool {
    program == "cargo"
        && matches!(args.first(), Some(&("test" | "check" | "build" | "clippy")))
        && args
            .iter()
            .take_while(|a| **a != "--")
            .any(|a| matches!(*a, "--offline" | "--frozen"))
}

/// 匹配沙箱内需要隔离缓存与断网的 Go 构建/测试/静态检查命令。
#[cfg(unix)]
pub(crate) fn isolated_go_command(program: &str, args: &[&str]) -> bool {
    program == "go" && matches!(args.first(), Some(&("test" | "build" | "vet" | "list")))
}

#[cfg(unix)]
fn isolated_go_env(policy: &mut SandboxPolicy) -> io::Result<tempfile::TempDir> {
    let temp = tempfile::Builder::new()
        .prefix("go-")
        .tempdir_in(&policy.scratch_dir)?;
    let gocache = temp.path().join("gocache");
    let gotmp = temp.path().join("gotmp");
    let fallback_modcache = temp.path().join("gomodcache");
    let goenv = temp.path().join("goenv");
    std::fs::create_dir_all(&gocache)?;
    std::fs::create_dir_all(&gotmp)?;
    std::fs::create_dir_all(&fallback_modcache)?;
    std::fs::write(&goenv, "")?;

    let host_modcache = std::env::var_os("GOMODCACHE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("GOPATH")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join("pkg").join("mod"))
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join("go").join("pkg").join("mod"))
        })
        .and_then(|p| {
            if !p.is_dir() || p.is_symlink() {
                return None;
            }
            let canon = p.canonicalize().ok()?;
            if canon.starts_with(&policy.workspace_root) || canon.starts_with(&policy.scratch_dir) {
                return None;
            }
            Some(canon)
        });

    let effective_modcache = if let Some(cache) = host_modcache {
        policy.readonly_subpaths.push(cache.clone());
        cache
    } else {
        fallback_modcache
    };

    policy.proxy_port = None;
    policy.proxy_uds = None;
    policy.extra_env.retain(|(k, _)| {
        !matches!(
            k.as_str(),
            "GOCACHE"
                | "GOTMPDIR"
                | "GOENV"
                | "GOMODCACHE"
                | "GOPROXY"
                | "GOSUMDB"
                | "GOTELEMETRY"
                | "HTTP_PROXY"
                | "HARNIX_PROXY_URL"
        )
    });
    for (key, value) in [
        ("GOCACHE", gocache.to_string_lossy().into_owned()),
        ("GOTMPDIR", gotmp.to_string_lossy().into_owned()),
        ("GOENV", goenv.to_string_lossy().into_owned()),
        (
            "GOMODCACHE",
            effective_modcache.to_string_lossy().into_owned(),
        ),
        ("GOPROXY", "off".into()),
        ("GOSUMDB", "off".into()),
        ("GOTELEMETRY", "off".into()),
    ] {
        policy.extra_env.push((key.into(), value));
    }
    Ok(temp)
}

#[cfg(unix)]
fn isolated_cargo_home(policy: &mut SandboxPolicy, home: &Path) -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::Builder::new()
        .prefix("cargo-")
        .tempdir_in(&policy.scratch_dir)?;
    // 只连接下载缓存。配置、凭据、安装的程序和锁文件都不共享。
    if let Ok(home) = home.canonicalize() {
        for name in ["registry", "git"] {
            let cache = home.join(name);
            if !cache.is_dir()
                || cache.is_symlink()
                || cache.starts_with(&policy.workspace_root)
                || cache.starts_with(&policy.scratch_dir)
            {
                continue;
            }
            policy.readonly_subpaths.push(cache.clone());
            symlink(cache, temp.path().join(name))?;
        }
        for name in ["credentials", "credentials.toml"] {
            policy.deny_read_paths.push(home.join(name));
        }
    }
    policy.proxy_port = None;
    policy.proxy_uds = None;
    policy.extra_env.retain(|(k, _)| {
        !matches!(
            k.as_str(),
            "CARGO_HOME"
                | "HTTP_PROXY"
                | "HARNIX_PROXY_URL"
                | "CARGO_NET_OFFLINE"
                | "CARGO_TARGET_DIR"
        )
    });
    for (key, value) in [
        ("CARGO_HOME", temp.path().to_string_lossy().into_owned()),
        ("CARGO_NET_OFFLINE", "true".into()),
        (
            "CARGO_TARGET_DIR",
            policy
                .workspace_root
                .join("target")
                .to_string_lossy()
                .into_owned(),
        ),
    ] {
        policy.extra_env.push((key.into(), value));
    }
    Ok(temp)
}

/// 通过两档降级门控调起沙箱或返回明确拒绝（ADR 0002 / D65）。
pub fn run_with_degrade_gate(
    backend: &dyn SandboxBackend,
    degrade: DegradePolicy,
    policy: &SandboxPolicy,
    cwd: &Path,
    program: &str,
    args: &[&str],
) -> Result<CommandOutput, SandboxError> {
    run_with_degrade_gate_with_options(
        backend,
        degrade,
        policy,
        cwd,
        program,
        args,
        &CommandRunOptions::default(),
    )
}

/// 带超时、取消信号和流式输出回调的两档降级执行门控。
pub fn run_with_degrade_gate_with_options(
    backend: &dyn SandboxBackend,
    degrade: DegradePolicy,
    policy: &SandboxPolicy,
    cwd: &Path,
    program: &str,
    args: &[&str],
    opts: &CommandRunOptions,
) -> Result<CommandOutput, SandboxError> {
    if backend.is_available() {
        #[cfg(unix)]
        if offline_cargo(program, args)
            && let Some(home) = std::env::var_os("CARGO_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|root| PathBuf::from(root).join(".cargo")))
        {
            let mut isolated = policy.clone();
            let _home = isolated_cargo_home(&mut isolated, &home)?;
            return backend.run_with_options(&isolated, cwd, program, args, opts);
        }
        #[cfg(unix)]
        if isolated_go_command(program, args) {
            let mut isolated = policy.clone();
            let _go_dir = isolated_go_env(&mut isolated)?;
            return backend.run_with_options(&isolated, cwd, program, args, opts);
        }
        return backend.run_with_options(policy, cwd, program, args, opts);
    }

    match degrade {
        DegradePolicy::FailClosed => Err(SandboxError::UnavailableFailClosed(format!(
            "后端 {} 在当前环境不可用",
            backend.name()
        ))),
        DegradePolicy::OuterIsolationExplicitAccept {
            outer_isolation_verified,
            user_approved,
        } => {
            if !outer_isolation_verified || !user_approved {
                return Err(SandboxError::UnavailableFailClosed(format!(
                    "后端 {} 不可用，且未满足第二档前提（outer_isolation_verified={}, user_approved={}）",
                    backend.name(),
                    outer_isolation_verified,
                    user_approved
                )));
            }
            let mut cmd = Command::new(program);
            cmd.args(args).current_dir(cwd).env_clear();
            for (k, v) in build_scrubbed_env(policy) {
                cmd.env(k, v);
            }
            spawn_and_wait_cancellable(&mut cmd, opts)
        }
    }
}

/// 通过两档降级门控在 OS 沙箱内启动后台长驻进程（保活隔离临时目录，停止时统一回收）。
pub fn spawn_background_with_degrade_gate(
    backend: &dyn SandboxBackend,
    degrade: DegradePolicy,
    policy: &SandboxPolicy,
    cwd: &Path,
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<BackgroundSandboxProcess, SandboxError> {
    if backend.is_available() {
        #[cfg(unix)]
        if offline_cargo(program, args)
            && let Some(home) = std::env::var_os("CARGO_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|root| PathBuf::from(root).join(".cargo")))
        {
            let mut isolated = policy.clone();
            let dir = isolated_cargo_home(&mut isolated, &home)?;
            return backend.spawn_background(&isolated, cwd, program, args, timeout, vec![dir]);
        }
        #[cfg(unix)]
        if isolated_go_command(program, args) {
            let mut isolated = policy.clone();
            let dir = isolated_go_env(&mut isolated)?;
            return backend.spawn_background(&isolated, cwd, program, args, timeout, vec![dir]);
        }
        return backend.spawn_background(policy, cwd, program, args, timeout, Vec::new());
    }

    match degrade {
        DegradePolicy::FailClosed => Err(SandboxError::UnavailableFailClosed(format!(
            "后端 {} 在当前环境不可用",
            backend.name()
        ))),
        DegradePolicy::OuterIsolationExplicitAccept {
            outer_isolation_verified,
            user_approved,
        } => {
            if !outer_isolation_verified || !user_approved {
                return Err(SandboxError::UnavailableFailClosed(format!(
                    "后端 {} 不可用，且未满足第二档前提（outer_isolation_verified={}, user_approved={}）",
                    backend.name(),
                    outer_isolation_verified,
                    user_approved
                )));
            }
            let mut cmd = Command::new(program);
            cmd.args(args).current_dir(cwd).env_clear();
            for (k, v) in build_scrubbed_env(policy) {
                cmd.env(k, v);
            }
            BackgroundSandboxProcess::spawn(&mut cmd, timeout, Vec::new())
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn offline_is_a_cargo_flag_only_before_separator() {
        assert!(offline_cargo(
            "cargo",
            &["test", "--offline", "--", "specific"]
        ));
        assert!(offline_cargo("cargo", &["check", "-p", "core", "--frozen"]));
        assert!(!offline_cargo("cargo", &["test", "--", "--offline"]));
        assert!(!offline_cargo("cargo", &["build", "--locked"]));
        assert!(!offline_cargo("cargo", &["run", "--offline"]));
        assert!(!offline_cargo("other", &["test", "--offline"]));
    }

    #[test]
    fn offline_cache_keeps_host_config_credentials_and_writes_separate() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("cargo-home");
        let mut policy =
            SandboxPolicy::default_for_workspace(root.join("repo"), root.join("scratch"));
        std::fs::create_dir_all(&policy.scratch_dir).unwrap();
        for name in ["registry", "git", "bin"] {
            std::fs::create_dir_all(home.join(name)).unwrap();
        }
        for name in ["config.toml", "credentials.toml", ".package-cache"] {
            std::fs::write(home.join(name), "original").unwrap();
        }
        policy.proxy_port = Some(8888);
        policy
            .extra_env
            .push(("HTTP_PROXY".into(), "unused".into()));
        let isolated = isolated_cargo_home(&mut policy, &home).unwrap();
        assert!(policy.proxy_port.is_none());
        assert!(
            policy
                .deny_read_paths
                .contains(&home.join("credentials.toml"))
        );
        for name in ["registry", "git"] {
            assert!(policy.readonly_subpaths.contains(&home.join(name)));
            assert_eq!(
                isolated.path().join(name).canonicalize().unwrap(),
                home.join(name)
            );
        }
        assert_eq!(std::fs::read_dir(isolated.path()).unwrap().count(), 2);
        let env: std::collections::HashMap<_, _> =
            build_scrubbed_env(&policy).into_iter().collect();
        assert_eq!(env["CARGO_HOME"], isolated.path().to_string_lossy());
        assert_eq!(env["CARGO_NET_OFFLINE"], "true");
        assert!(!env.contains_key("HTTP_PROXY"));
        std::fs::write(isolated.path().join(".package-cache"), "private").unwrap();
        drop(isolated);
        assert_eq!(
            std::fs::read_to_string(home.join(".package-cache")).unwrap(),
            "original"
        );
        assert!(home.join("registry").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn isolated_go_env_keeps_host_cache_readonly_and_offline() {
        assert!(isolated_go_command("go", &["test", "./..."]));
        assert!(isolated_go_command("go", &["build", "."]));
        assert!(isolated_go_command("go", &["vet", "./..."]));
        assert!(!isolated_go_command("go", &["run", "main.go"]));
        assert!(!isolated_go_command("cargo", &["test"]));

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut policy =
            SandboxPolicy::default_for_workspace(root.join("repo"), root.join("scratch"));
        std::fs::create_dir_all(&policy.scratch_dir).unwrap();
        policy.proxy_port = Some(9999);
        policy
            .extra_env
            .push(("HTTP_PROXY".into(), "http://127.0.0.1:9999".into()));
        let isolated = isolated_go_env(&mut policy).unwrap();
        assert!(policy.proxy_port.is_none());
        let env: std::collections::HashMap<_, _> =
            build_scrubbed_env(&policy).into_iter().collect();
        assert_eq!(env["GOPROXY"], "off");
        assert_eq!(env["GOSUMDB"], "off");
        assert_eq!(env["GOTELEMETRY"], "off");
        assert!(env["GOCACHE"].starts_with(&*isolated.path().to_string_lossy()));
        assert!(env["GOTMPDIR"].starts_with(&*isolated.path().to_string_lossy()));
        assert!(env["GOENV"].starts_with(&*isolated.path().to_string_lossy()));
        assert!(!env.contains_key("HTTP_PROXY"));
    }

    #[cfg(unix)]
    #[test]
    fn spawn_and_wait_handles_timeout_cancel_and_streaming() {
        // 1. 超时终止
        let mut timeout_cmd = Command::new("sleep");
        timeout_cmd.arg("10");
        let t0 = Instant::now();
        let out = spawn_and_wait_cancellable(
            &mut timeout_cmd,
            &CommandRunOptions {
                timeout: Some(Duration::from_millis(250)),
                cancel_flag: None,
                on_output: None,
            },
        )
        .expect("timeout run");
        assert!(out.timed_out);
        assert!(!out.cancelled);
        assert!(t0.elapsed() < Duration::from_secs(2));

        // 2. 收到取消信号后真正中断
        let flag = Arc::new(AtomicBool::new(false));
        let flag_setter = Arc::clone(&flag);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            flag_setter.store(true, Ordering::SeqCst);
        });
        let mut cancel_cmd = Command::new("sleep");
        cancel_cmd.arg("10");
        let t1 = Instant::now();
        let out = spawn_and_wait_cancellable(
            &mut cancel_cmd,
            &CommandRunOptions {
                timeout: Some(Duration::from_secs(10)),
                cancel_flag: Some(flag),
                on_output: None,
            },
        )
        .expect("cancel run");
        assert!(out.cancelled);
        assert!(!out.timed_out);
        assert!(t1.elapsed() < Duration::from_secs(2));

        // 3. 实时流式输出回调
        let streamed = Arc::new(Mutex::new(String::new()));
        let streamed_cb = Arc::clone(&streamed);
        let mut echo_cmd = Command::new("sh");
        echo_cmd.args(["-c", "echo first; echo second >&2"]);
        let out = spawn_and_wait_cancellable(
            &mut echo_cmd,
            &CommandRunOptions {
                timeout: Some(Duration::from_secs(5)),
                cancel_flag: None,
                on_output: Some(Arc::new(move |_stream, chunk| {
                    streamed_cb
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_str(chunk);
                })),
            },
        )
        .expect("echo run");
        assert_eq!(out.exit_code, 0);
        let collected = streamed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(collected.contains("first") && collected.contains("second"));
    }

    #[cfg(unix)]
    #[test]
    fn spawn_and_wait_kills_descendant_process_tree_without_hanging() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo started; sleep 30 & wait"]);
        let t0 = Instant::now();
        let out = spawn_and_wait_cancellable(
            &mut cmd,
            &CommandRunOptions {
                timeout: Some(Duration::from_millis(250)),
                cancel_flag: None,
                on_output: None,
            },
        )
        .expect("descendant timeout");
        assert!(out.timed_out);
        assert!(out.stdout.contains("started"));
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "timed out command hung for {:?}",
            t0.elapsed()
        );
    }
}

#[cfg(all(test, windows))]
mod windows_env_tests {
    use super::*;

    #[test]
    fn sensitive_env_key_matching_is_case_insensitive_on_windows() {
        assert!(is_sensitive_env_key("openai_api_key"));
        assert!(is_sensitive_env_key("Anthropic_Api_Key"));
        assert!(is_sensitive_env_key("Http_Proxy"));
        assert!(is_sensitive_env_key("github_token"));
        assert!(!is_sensitive_env_key("PATH"));
    }

    #[test]
    fn scrubbed_env_overrides_path_case_insensitively() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut policy =
            SandboxPolicy::default_for_workspace(root.join("repo"), root.join("scratch"));
        std::fs::create_dir_all(&policy.scratch_dir).unwrap();
        policy
            .extra_env
            .push(("PATH".into(), r"C:\custom-sandbox-path".into()));
        let env = build_scrubbed_env(&policy);
        let path_entries: Vec<_> = env
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .collect();
        assert_eq!(path_entries.len(), 1, "env={env:?}");
        assert_eq!(path_entries[0].1, r"C:\custom-sandbox-path");
        let temp_dir = policy.scratch_dir.join("tmp");
        for key in ["TMP", "TEMP"] {
            let entries: Vec<_> = env
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(key))
                .collect();
            assert_eq!(entries.len(), 1, "env={env:?}");
            assert_eq!(PathBuf::from(&entries[0].1), temp_dir);
        }
    }
}
