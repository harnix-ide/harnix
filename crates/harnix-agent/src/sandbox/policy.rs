//! 沙箱策略模型、环境变量清洗、两档降级门控与后端抽象（ADR 0002 转正）。

use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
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
    /// 跨工作区共享的只读目录（普通工具链缓存等）：只做增量只读 ACE，不剥离已有权限。
    pub shared_read_paths: Vec<PathBuf>,
    /// 只授权给当前工作区 AppContainer SID 的只读目录（依赖缓存副本等），不暴露给其他工作区。
    pub workspace_shared_read_paths: Vec<PathBuf>,
    pub proxy_port: Option<u16>,
    pub proxy_uds: Option<PathBuf>,
    pub extra_env: Vec<(String, String)>,
    /// 为 true 时后台沙箱进程开启可写 stdin 管道（配合 `proc_input`）；默认 false 绑定 `/dev/null` 防止命令挂起。
    pub interactive_stdin: bool,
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
            shared_read_paths: Vec::new(),
            workspace_shared_read_paths: Vec::new(),
            proxy_port: None,
            proxy_uds: None,
            extra_env: Vec::new(),
            interactive_stdin: false,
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
pub enum SandboxChild {
    Std(std::process::Child),
    #[cfg(windows)]
    Win(harnix_win_sandbox::WinChild),
}

impl SandboxChild {
    pub fn id(&self) -> u32 {
        match self {
            Self::Std(child) => child.id(),
            #[cfg(windows)]
            Self::Win(child) => child.id(),
        }
    }

    pub fn try_wait_code(&mut self) -> io::Result<Option<i32>> {
        match self {
            Self::Std(child) => child
                .try_wait()
                .map(|status| status.map(|s| s.code().unwrap_or(-1))),
            #[cfg(windows)]
            Self::Win(child) => child.try_wait(),
        }
    }

    pub fn wait_code(&mut self) -> io::Result<i32> {
        match self {
            Self::Std(child) => child.wait().map(|s| s.code().unwrap_or(-1)),
            #[cfg(windows)]
            Self::Win(child) => child.wait(),
        }
    }

    pub fn kill_child(&mut self) -> io::Result<()> {
        match self {
            Self::Std(child) => child.kill(),
            #[cfg(windows)]
            Self::Win(child) => child.kill(),
        }
    }

    pub fn take_stdin(&mut self) -> Option<Box<dyn Write + Send>> {
        match self {
            Self::Std(child) => child
                .stdin
                .take()
                .map(|p| Box::new(p) as Box<dyn Write + Send>),
            #[cfg(windows)]
            Self::Win(child) => child
                .take_stdin()
                .map(|p| Box::new(p) as Box<dyn Write + Send>),
        }
    }

    pub fn take_stdout(&mut self) -> Option<Box<dyn Read + Send>> {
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

    pub fn take_stderr(&mut self) -> Option<Box<dyn Read + Send>> {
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

/// 托管在 OS 沙箱内的后台长驻子进程（支持增量轮询、Condvar 事件驱动等待、可选交互式 stdin、超时与进程树清理，Drop 自动回收）。
pub struct BackgroundSandboxProcess {
    pid: u32,
    child: Mutex<Option<SandboxChild>>,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    started_at: Instant,
    timeout: Duration,
    log_state: Arc<Mutex<BackgroundLogState>>,
    log_notify: Arc<Condvar>,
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
        Self::spawn_with_stdin(cmd, timeout, keepalive_dirs, false)
    }

    pub fn spawn_with_stdin(
        cmd: &mut Command,
        timeout: Duration,
        keepalive_dirs: Vec<tempfile::TempDir>,
        interactive_stdin: bool,
    ) -> Result<Self, SandboxError> {
        cmd.stdin(if interactive_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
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
        let stdin_pipe = child.take_stdin();
        let stdout_pipe = child.take_stdout();
        let stderr_pipe = child.take_stderr();

        let log_state = Arc::new(Mutex::new(BackgroundLogState {
            bytes: Vec::new(),
            read_cursor: 0,
            truncated: false,
        }));
        let log_notify = Arc::new(Condvar::new());
        let stdout_done = Arc::new(AtomicBool::new(false));
        let stderr_done = Arc::new(AtomicBool::new(false));

        let spawn_reader = |pipe: Option<Box<dyn Read + Send>>,
                            state: Arc<Mutex<BackgroundLogState>>,
                            notify: Arc<Condvar>,
                            done: Arc<AtomicBool>| {
            std::thread::spawn(move || {
                let Some(mut reader) = pipe else {
                    done.store(true, Ordering::SeqCst);
                    notify.notify_all();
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
                            notify.notify_all();
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                done.store(true, Ordering::SeqCst);
                notify.notify_all();
            })
        };

        let stdout_thread = spawn_reader(
            stdout_pipe,
            Arc::clone(&log_state),
            Arc::clone(&log_notify),
            Arc::clone(&stdout_done),
        );
        let stderr_thread = spawn_reader(
            stderr_pipe,
            Arc::clone(&log_state),
            Arc::clone(&log_notify),
            Arc::clone(&stderr_done),
        );

        Ok(Self {
            pid,
            child: Mutex::new(Some(child)),
            stdin: Mutex::new(stdin_pipe),
            started_at: Instant::now(),
            timeout,
            log_state,
            log_notify,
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

    /// 向以 `interactive_stdin = true` 启动的后台进程写入标准输入，可选随后关闭管道发送 EOF。
    pub fn write_stdin(&self, data: &[u8], close_eof: bool) -> Result<usize, String> {
        self.refresh_status();
        if self.finished.load(Ordering::SeqCst) {
            return Err("后台进程已退出，无法写入标准输入".to_string());
        }
        let mut guard = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = guard.as_mut() else {
            return Err(
                "该后台进程未启用交互式标准输入（启动时需在 proc_start 传 interactive=true）"
                    .to_string(),
            );
        };
        if !data.is_empty() {
            writer
                .write_all(data)
                .map_err(|e| format!("写入后台进程标准输入失败: {e}"))?;
            writer
                .flush()
                .map_err(|e| format!("刷新后台进程标准输入失败: {e}"))?;
        }
        if close_eof {
            let _ = guard.take();
        }
        Ok(data.len())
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
        let mut end = guard
            .read_cursor
            .saturating_add(max_bytes.max(1))
            .min(total);
        // 避免在多字节 UTF-8 字符中间切分，导致中文输出边界出现乱码
        if end < total {
            let mut back = 0usize;
            while end > guard.read_cursor
                && back < 3
                && (guard.bytes[end] & 0b1100_0000) == 0b1000_0000
            {
                end -= 1;
                back += 1;
            }
            if end == guard.read_cursor {
                end = guard
                    .read_cursor
                    .saturating_add(max_bytes.max(1))
                    .min(total);
            }
        }
        let chunk = String::from_utf8_lossy(&guard.bytes[guard.read_cursor..end]).into_owned();
        guard.read_cursor = end;
        (chunk, total)
    }

    /// 一次性排空全部尚未读取的缓冲输出（受 `MAX_CAPTURE_BYTES` 上限约束），用于命令结束后保留完整头尾上下文。
    pub fn drain_all_unread(&self) -> (String, usize) {
        let mut guard = self.log_state.lock().unwrap_or_else(|e| e.into_inner());
        let total = guard.bytes.len();
        if guard.read_cursor >= total {
            return (String::new(), total);
        }
        let chunk = String::from_utf8_lossy(&guard.bytes[guard.read_cursor..total]).into_owned();
        guard.read_cursor = total;
        (chunk, total)
    }

    /// 当进程已退出且未读输出大于 `max_bytes` 时，按前 1/3 + 后 2/3 保留头尾并推进游标至末尾，
    /// 避免长编译/测试的末尾报错摘要被截断在后续未读区间里。
    fn drain_head_and_tail(&self, max_bytes: usize) -> (String, usize) {
        let mut guard = self.log_state.lock().unwrap_or_else(|e| e.into_inner());
        let total = guard.bytes.len();
        let unread = total.saturating_sub(guard.read_cursor);
        if unread == 0 {
            return (String::new(), total);
        }
        if unread <= max_bytes {
            let chunk =
                String::from_utf8_lossy(&guard.bytes[guard.read_cursor..total]).into_owned();
            guard.read_cursor = total;
            return (chunk, total);
        }
        let budget = max_bytes.max(128);
        let head_budget = budget / 3;
        let tail_budget = budget.saturating_sub(head_budget);
        let mut head_end = guard.read_cursor.saturating_add(head_budget).min(total);
        while head_end > guard.read_cursor
            && head_end < total
            && (guard.bytes[head_end] & 0b1100_0000) == 0b1000_0000
        {
            head_end -= 1;
        }
        let mut tail_start = total.saturating_sub(tail_budget).max(head_end);
        while tail_start < total && (guard.bytes[tail_start] & 0b1100_0000) == 0b1000_0000 {
            tail_start += 1;
        }
        let omitted = tail_start.saturating_sub(head_end);
        let head = String::from_utf8_lossy(&guard.bytes[guard.read_cursor..head_end]);
        let tail = String::from_utf8_lossy(&guard.bytes[tail_start..total]);
        let combined = if omitted > 0 {
            format!("{head}\n...[已省略中间 {omitted} 字节输出]...\n{tail}")
        } else {
            format!("{head}{tail}")
        };
        guard.read_cursor = total;
        (combined, total)
    }

    /// 当未读输出超过 `max_bytes` 且 `needle` 命中在靠后位置时，将游标精准推进到以命中末尾为锚点的 `max_bytes` 窗口，
    /// 即使命中之后又追加了大量日志也不会越过命中行。
    fn advance_cursor_for_match(&self, needle: &str, max_bytes: usize) {
        let mut guard = self.log_state.lock().unwrap_or_else(|e| e.into_inner());
        let total = guard.bytes.len();
        let unread = total.saturating_sub(guard.read_cursor);
        if unread <= max_bytes {
            return;
        }
        let slice = String::from_utf8_lossy(&guard.bytes[guard.read_cursor..total]);
        if let Some(pos) = slice.find(needle)
            && pos + needle.len() > max_bytes
        {
            let match_end = guard
                .read_cursor
                .saturating_add(pos)
                .saturating_add(needle.len())
                .min(total);
            let mut new_cursor = match_end.saturating_sub(max_bytes.max(1));
            while new_cursor < total && (guard.bytes[new_cursor] & 0b1100_0000) == 0b1000_0000 {
                new_cursor += 1;
            }
            if new_cursor > guard.read_cursor && new_cursor < match_end {
                guard.read_cursor = new_cursor;
            }
        }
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
        self.wait_until(wait_ms.min(10_000), false, None, max_bytes, None)
    }

    /// 事件驱动等待后台进程：支持最长 120s 等待进程退出、输出命中指定关键字，或响应外部取消。
    pub fn wait_until(
        &self,
        wait_ms: u64,
        wait_for_exit: bool,
        match_pattern: Option<&str>,
        max_bytes: usize,
        cancel: Option<&AtomicBool>,
    ) -> BackgroundPollSnapshot {
        let deadline = Instant::now() + Duration::from_millis(wait_ms.min(120_000));
        let needle = match_pattern.map(str::trim).filter(|s| !s.is_empty());
        let mut last_scanned_end = 0usize;
        loop {
            self.refresh_status();
            let finished = self.finished.load(Ordering::SeqCst);
            if finished {
                // 进程刚退出时最多等 150ms 让读线程把尾段 stdout/stderr 冲刷完毕
                let flush_end = Instant::now() + Duration::from_millis(150);
                while (!self.stdout_done.load(Ordering::SeqCst)
                    || !self.stderr_done.load(Ordering::SeqCst))
                    && Instant::now() < flush_end
                {
                    let guard = self.log_state.lock().unwrap_or_else(|e| e.into_inner());
                    let rem = flush_end.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let _ = self.log_notify.wait_timeout(guard, rem);
                }
                break;
            }
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) || Instant::now() >= deadline {
                break;
            }
            let guard = self.log_state.lock().unwrap_or_else(|e| e.into_inner());
            let total_len = guard.bytes.len();
            let has_unread = guard.read_cursor < total_len;
            if let Some(pat) = needle {
                if has_unread && total_len > last_scanned_end {
                    let scan_start = last_scanned_end
                        .saturating_sub(pat.len())
                        .max(guard.read_cursor);
                    if String::from_utf8_lossy(&guard.bytes[scan_start..total_len]).contains(pat) {
                        break;
                    }
                    last_scanned_end = total_len;
                }
            } else if !wait_for_exit && has_unread {
                break;
            }
            let wait_slice = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(150));
            if wait_slice.is_zero() {
                break;
            }
            let _ = self.log_notify.wait_timeout(guard, wait_slice);
        }
        if let Some(pat) = needle {
            self.advance_cursor_for_match(pat, max_bytes);
            self.snapshot(max_bytes)
        } else if wait_for_exit && self.finished.load(Ordering::SeqCst) {
            let (output_delta, total_bytes) = self.drain_head_and_tail(max_bytes);
            BackgroundPollSnapshot {
                running: false,
                exit_code: *self.exit_code.lock().unwrap_or_else(|e| e.into_inner()),
                timed_out: self.timed_out.load(Ordering::SeqCst),
                elapsed_ms: self.started_at.elapsed().as_millis() as u64,
                output_delta,
                total_bytes,
            }
        } else {
            self.snapshot(max_bytes)
        }
    }

    pub fn stop(&self) -> BackgroundPollSnapshot {
        // 先关闭可写 stdin，防止交互式子进程阻塞在读输入上
        let _ = self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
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

fn decode_output_bytes(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        harnix_win_sandbox::decode_console_bytes(bytes)
    }
    #[cfg(not(windows))]
    {
        String::from_utf8_lossy(bytes).into_owned()
    }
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
                            let text = decode_output_bytes(slice);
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
        stdout: decode_output_bytes(&stdout_bytes),
        stderr: decode_output_bytes(&stderr_bytes),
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

#[cfg(windows)]
fn should_isolate_cargo(program: &str, args: &[&str], policy: &SandboxPolicy) -> bool {
    if offline_cargo(program, args) {
        return true;
    }
    let _ = policy;
    windows_cargo_build_command(program, args)
}

#[cfg(not(windows))]
fn should_isolate_cargo(program: &str, args: &[&str], policy: &SandboxPolicy) -> bool {
    if offline_cargo(program, args) {
        return true;
    }
    let _ = (program, args, policy);
    false
}

/// 匹配沙箱内需要隔离缓存与断网的 Go 构建/测试/静态检查命令。
pub(crate) fn isolated_go_command(program: &str, args: &[&str]) -> bool {
    program == "go" && matches!(args.first(), Some(&("test" | "build" | "vet" | "list")))
}

fn host_go_modcache() -> Option<PathBuf> {
    std::env::var_os("GOMODCACHE")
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
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .map(|h| h.join("go").join("pkg").join("mod"))
        })
        .and_then(|p| {
            if !p.is_dir() || p.is_symlink() {
                return None;
            }
            p.canonicalize().ok()
        })
}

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

    #[cfg(unix)]
    let host_modcache = host_go_modcache()
        .filter(|p| !p.starts_with(&policy.workspace_root) && !p.starts_with(&policy.scratch_dir));
    #[cfg(windows)]
    let host_modcache = match host_go_modcache()
        .filter(|p| !p.starts_with(&policy.workspace_root) && !p.starts_with(&policy.scratch_dir))
    {
        Some(cache) => {
            let shared = prepare_windows_shared_cache(policy, "go-mod", |root| {
                sync_go_modcache(&policy.workspace_root, &cache, root)
            })?;
            policy.workspace_shared_read_paths.push(shared.clone());
            Some(shared)
        }
        None => None,
    };
    let effective_modcache = if let Some(cache) = host_modcache {
        #[cfg(unix)]
        policy.readonly_subpaths.push(cache.clone());
        cache
    } else {
        fallback_modcache
    };

    policy.proxy_port = None;
    policy.proxy_uds = None;
    policy.extra_env.retain(|(k, _)| {
        !matches!(
            k.to_ascii_uppercase().as_str(),
            "GOCACHE"
                | "GOTMPDIR"
                | "GOENV"
                | "GOMODCACHE"
                | "GOPROXY"
                | "GOSUMDB"
                | "GOTELEMETRY"
                | "GOROOT"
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
    #[cfg(windows)]
    if let Some(root) = windows_go_root() {
        policy
            .extra_env
            .push(("GOROOT".into(), root.to_string_lossy().into_owned()));
    }
    Ok(temp)
}

#[cfg(windows)]
fn windows_go_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("GOROOT")
        .map(PathBuf::from)
        .filter(|path| path.join("src").is_dir())
    {
        return Some(root);
    }
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path).find_map(|dir| {
            let root = dir.parent()?;
            (dir.join("go.exe").is_file() && root.join("src").is_dir()).then(|| root.to_path_buf())
        })
    })
}

#[cfg(unix)]
fn link_cargo_cache(source: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(source, link)
}

/// Windows 上没有管理员权限时无法创建符号链接，但普通用户可以创建目录 junction。
/// 缓存目录只读授权给沙箱能力 SID，沙箱通过 junction 读取，不能改写宿主缓存。
#[cfg(windows)]
fn link_cargo_cache(source: &Path, link: &Path) -> io::Result<()> {
    let status = Command::new("cmd")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(link)
        .arg(source)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() && link.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "创建目录 junction 失败：{} -> {}",
            link.display(),
            source.display()
        )))
    }
}

#[cfg(windows)]
fn windows_env_dir(name: &str, fallback: PathBuf) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or(fallback)
}

#[cfg(windows)]
#[derive(Clone)]
struct WindowsMsvcTools {
    install: PathBuf,
    msvc: PathBuf,
    sdk_root: PathBuf,
    sdk_bin: PathBuf,
    sdk_version: String,
}

#[cfg(windows)]
fn windows_msvc_tools() -> Option<WindowsMsvcTools> {
    static CACHE: std::sync::OnceLock<Option<WindowsMsvcTools>> = std::sync::OnceLock::new();
    CACHE.get_or_init(discover_windows_msvc_tools).clone()
}

#[cfg(windows)]
fn discover_windows_msvc_tools() -> Option<WindowsMsvcTools> {
    let install = std::env::var_os("VSINSTALLDIR")
        .or_else(|| std::env::var_os("VCINSTALLDIR"))
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .or_else(|| {
            let vswhere = std::env::var_os("ProgramFiles(x86)")
                .map(|root| {
                    PathBuf::from(root).join(r"Microsoft Visual Studio\Installer\vswhere.exe")
                })
                .filter(|path| path.is_file())?;
            let output = std::process::Command::new(vswhere)
                .args([
                    "-latest",
                    "-products",
                    "*",
                    "-requires",
                    "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                    "-property",
                    "installationPath",
                ])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            path.is_dir().then_some(path)
        })?;
    let install = if install.join("VC").is_dir() {
        install
    } else {
        // VCINSTALLDIR 指向 <安装目录>\VC
        install.parent()?.to_path_buf()
    };
    let msvc_root = install.join(r"VC\Tools\MSVC");
    let mut versions: Vec<_> = std::fs::read_dir(&msvc_root)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|dir| dir.join(r"bin\Hostx64\x64\link.exe").is_file() && dir.join("lib").is_dir())
        .collect();
    versions.sort();
    let msvc = versions.pop()?;
    let sdk_root = windows_env_dir(
        "WindowsSdkDir",
        std::env::var_os("ProgramFiles(x86)")
            .map(PathBuf::from)
            .map(|root| root.join(r"Windows Kits\10"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10")),
    );
    let mut sdk_versions: Vec<_> = std::fs::read_dir(sdk_root.join("Lib"))
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|dir| {
            dir.join(r"um\x64\kernel32.lib").is_file() && dir.join(r"ucrt\x64\ucrt.lib").is_file()
        })
        .collect();
    sdk_versions.sort();
    let sdk_lib = sdk_versions.pop()?;
    let sdk_version = sdk_lib.file_name()?.to_string_lossy().into_owned();
    let sdk_bin = sdk_root.join(r"bin").join(&sdk_version).join("x64");
    Some(WindowsMsvcTools {
        install,
        msvc,
        sdk_root,
        sdk_bin,
        sdk_version,
    })
}

#[cfg(windows)]
fn configure_windows_msvc_env(policy: &mut SandboxPolicy) {
    let Some(WindowsMsvcTools {
        install,
        msvc,
        sdk_root,
        sdk_bin,
        sdk_version,
    }) = windows_msvc_tools()
    else {
        return;
    };
    let link_dir = msvc.join(r"bin\Hostx64\x64");
    let msvc_lib = msvc.join("lib").join("x64");
    let sdk_lib = sdk_root.join("Lib").join(&sdk_version);
    let sdk_lib_dirs = [sdk_lib.join(r"um\x64"), sdk_lib.join(r"ucrt\x64")];
    let msvc_include = msvc.join("include");
    let sdk_include = sdk_root.join("Include").join(&sdk_version);
    let sdk_include_subdirs: Vec<PathBuf> = ["ucrt", "shared", "um", "winrt", "cppwinrt"]
        .iter()
        .map(|name| sdk_include.join(name))
        .filter(|dir| dir.is_dir())
        .collect();
    // VS/SDK 装在非系统目录时，AppContainer 没有默认读权限；把实际使用的工具与库目录
    // 交给共享只读授权（系统目录会由沙箱侧跳过，不重复改 ACL）。
    for dir in [
        &link_dir,
        &msvc_lib,
        &msvc_include,
        &sdk_bin,
        &sdk_lib_dirs[0],
        &sdk_lib_dirs[1],
        &sdk_include,
    ] {
        if dir.is_dir() {
            policy.shared_read_paths.push(dir.clone());
        }
    }
    let host_path = policy
        .extra_env
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.clone())
        .unwrap_or_else(|| {
            std::env::var_os("PATH")
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
    let mut path_dirs = vec![link_dir.to_string_lossy().into_owned()];
    if sdk_bin.is_dir() {
        path_dirs.push(sdk_bin.to_string_lossy().into_owned());
    }
    path_dirs.push(host_path);
    let path = path_dirs.join(";");
    let mut lib_dirs = vec![msvc_lib];
    lib_dirs.extend(sdk_lib_dirs);
    let lib = lib_dirs
        .iter()
        .map(|dir| dir.to_string_lossy())
        .collect::<Vec<_>>()
        .join(";");
    let mut include_dirs = vec![msvc_include.clone()];
    include_dirs.extend(sdk_include_subdirs);
    let include = include_dirs
        .iter()
        .map(|dir| dir.to_string_lossy())
        .collect::<Vec<_>>()
        .join(";");
    let trailing = |path: &Path| {
        let text = path.to_string_lossy();
        if text.ends_with(['\\', '/']) {
            text.into_owned()
        } else {
            format!("{text}\\")
        }
    };
    policy.extra_env.retain(|(key, _)| {
        !matches!(
            key.to_ascii_uppercase().as_str(),
            "PATH"
                | "LIB"
                | "INCLUDE"
                | "VSINSTALLDIR"
                | "VCINSTALLDIR"
                | "VCTOOLSINSTALLDIR"
                | "WINDOWSSDKDIR"
                | "WINDOWSSDKVERSION"
                | "WINDOWSSDKBINPATH"
                | "WINDOWSSDKVERBINPATH"
        )
    });
    for (key, value) in [
        ("PATH", path),
        ("LIB", lib),
        ("INCLUDE", include),
        ("VSINSTALLDIR", trailing(&install)),
        ("VCINSTALLDIR", trailing(&install.join("VC"))),
        ("VCToolsInstallDir", trailing(&msvc)),
        ("WindowsSdkDir", trailing(&sdk_root)),
        ("WindowsSDKVersion", format!("{sdk_version}\\")),
        ("WindowsSdkBinPath", trailing(&sdk_root.join("bin"))),
        (
            "WindowsSdkVerBinPath",
            trailing(&sdk_root.join(r"bin").join(&sdk_version).join("x64")),
        ),
    ] {
        policy.extra_env.push((key.into(), value));
    }
}

fn default_cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|root| PathBuf::from(root).join(".cargo"))
        })
}

#[cfg(windows)]
fn configure_windows_rust_env(policy: &mut SandboxPolicy, home: &Path) {
    // rustup 代理（.cargo/bin）需要读取 settings.toml；只授权这个文件，不把整个
    // .rustup（通常有好几个 GB 的 toolchains）做递归 ACL 传播。工具链目录单独共享。
    let rustup_home = std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|root| PathBuf::from(root).join(".rustup"))
        })
        .filter(|path| path.is_dir());
    if let Some(settings) = rustup_home.map(|home| home.join("settings.toml"))
        && settings.is_file()
    {
        policy.shared_read_paths.push(settings);
    }
    if let Some(bin) = windows_cargo_toolchain_bin(home) {
        if let Some(root) = bin.parent() {
            for name in ["bin", "lib"] {
                let dir = root.join(name);
                if dir.is_dir() {
                    policy.shared_read_paths.push(dir);
                }
            }
        }
        let bin_text = bin.to_string_lossy().into_owned();
        let host_path = policy
            .extra_env
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| {
                std::env::var_os("PATH")
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        let path = format!("{bin_text};{host_path}");
        policy.extra_env.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("PATH")
                && !k.eq_ignore_ascii_case("RUSTC")
                && !k.eq_ignore_ascii_case("RUSTDOC")
        });
        policy.extra_env.push(("PATH".into(), path));
        for (key, name) in [("RUSTC", "rustc.exe"), ("RUSTDOC", "rustdoc.exe")] {
            let exe = bin.join(name);
            if exe.is_file() {
                policy
                    .extra_env
                    .push((key.into(), exe.to_string_lossy().into_owned()));
            }
        }
    }
    configure_windows_msvc_env(policy);
}

#[cfg(windows)]
fn rust_tool_program(program: &str) -> bool {
    let stem = Path::new(program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    matches!(
        stem.to_ascii_lowercase().as_str(),
        "cargo" | "rustc" | "rustup" | "rustdoc" | "clippy-driver" | "cargo-clippy"
    )
}

/// Windows AppContainer 的环回隔离挡住了宿主 127.0.0.1 上的缓存代理，所以 cargo
/// 校验命令一律走隔离离线缓存，复用宿主已下载的 crate；不授予通用联网能力。
#[cfg(windows)]
fn windows_cargo_build_command(program: &str, args: &[&str]) -> bool {
    let stem = Path::new(program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    stem.eq_ignore_ascii_case("cargo")
        && matches!(args.first(), Some(&("test" | "check" | "build" | "clippy")))
}

#[cfg(windows)]
fn windows_cargo_toolchain_bin(home: &Path) -> Option<PathBuf> {
    static CACHE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| discover_windows_cargo_toolchain_bin(home))
        .clone()
}

#[cfg(windows)]
fn discover_windows_cargo_toolchain_bin(home: &Path) -> Option<PathBuf> {
    // 桌面端从 GUI 启动时 PATH 可能没有 ~/.cargo/bin；先试 CARGO_HOME 下的绝对路径，
    // 找不到再回退到 PATH 里的 rustup。
    let local_rustup = home.join("bin").join("rustup.exe");
    let rustup_candidates: Vec<PathBuf> = if local_rustup.is_file() {
        vec![local_rustup, PathBuf::from("rustup")]
    } else {
        vec![PathBuf::from("rustup")]
    };
    for rustup in rustup_candidates {
        let Ok(output) = std::process::Command::new(&rustup)
            .args(["which", "cargo"])
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let Ok(cargo) =
            PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()).canonicalize()
        else {
            continue;
        };
        let Some(bin) = cargo.parent() else {
            continue;
        };
        let is_toolchain = bin.join("rustc.exe").is_file()
            && bin
                .parent()
                .is_some_and(|root| root.join("lib").join("rustlib").is_dir());
        if is_toolchain {
            return Some(bin.to_path_buf());
        }
    }
    // 没有 rustup 的独立工具链：从 PATH 中找同时带 cargo.exe/rustc.exe 的执行目录。
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.join("cargo.exe").is_file()
            && dir.join("rustc.exe").is_file()
            && dir
                .parent()
                .is_some_and(|root| root.join("lib").join("rustlib").is_dir())
        {
            return Some(dir.canonicalize().unwrap_or(dir));
        }
    }
    None
}

#[cfg(windows)]
fn shared_cache_root(policy: &SandboxPolicy) -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("harnix").join("sandbox-cache"))
        .unwrap_or_else(|| policy.scratch_dir.join("sandbox-cache"));
    // 缓存按工作区分目录，并只给当前工作区 SID 只读权限，避免一个工作区里的私有
    // Git/Go 依赖被另一个工作区读到。哈希用固定 FNV-1a，避免 DefaultHasher
    // 随 Rust 版本变化导致升级后整套缓存目录换名、旧目录被遗留。
    let normalized = policy
        .workspace_root
        .canonicalize()
        .unwrap_or_else(|_| policy.workspace_root.clone())
        .to_string_lossy()
        .replace('/', "\\")
        .to_lowercase();
    let normalized = normalized
        .strip_prefix(r"\\?\")
        .unwrap_or(&normalized)
        .trim_end_matches(['\\', '/']);
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    base.join(format!("ws-{hash:016x}"))
}

/// 共享缓存根目录先对空目录加只读继承 ACE，再由宿主进程写入副本；新写入的文件自动继承
/// 只读权限，避免对宿主几万个缓存文件做递归 ACL 传播。
#[cfg(windows)]
fn prepare_windows_shared_cache<F>(
    policy: &SandboxPolicy,
    name: &str,
    sync: F,
) -> io::Result<PathBuf>
where
    F: FnOnce(&Path) -> io::Result<()>,
{
    use std::sync::OnceLock;
    static CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = CACHE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let root = shared_cache_root(policy).join(name);
    harnix_win_sandbox::prepare_workspace_shared_read_dir(&root, &policy.workspace_root)
        .map_err(io::Error::other)?;
    sync(&root)?;
    Ok(root)
}

#[cfg(windows)]
fn sync_dir_tree(source: &Path, destination: &Path) -> io::Result<()> {
    std::fs::create_dir_all(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        if file_type.is_dir() {
            sync_dir_tree(&source_path, &destination_path)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let source_meta = match std::fs::metadata(&source_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let needs_copy = match std::fs::metadata(&destination_path) {
            Ok(destination_meta) => {
                if destination_meta.len() != source_meta.len() {
                    true
                } else {
                    match (source_meta.modified(), destination_meta.modified()) {
                        (Ok(source_time), Ok(destination_time)) => {
                            source_time > destination_time + std::time::Duration::from_secs(1)
                        }
                        _ => true,
                    }
                }
            }
            Err(_) => true,
        };
        if !needs_copy {
            continue;
        }
        match std::fs::copy(&source_path, &destination_path) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn cargo_workspace_uses_git_deps(workspace_root: &Path) -> bool {
    std::fs::read_to_string(workspace_root.join("Cargo.lock"))
        .is_ok_and(|text| text.contains("source = \"git+"))
}

#[cfg(windows)]
fn copy_file_if_needed(source: &Path, destination: &Path) -> io::Result<()> {
    let source_meta = match std::fs::metadata(source) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    let needs_copy = match std::fs::metadata(destination) {
        Ok(destination_meta) => {
            if destination_meta.len() != source_meta.len() {
                true
            } else {
                match (source_meta.modified(), destination_meta.modified()) {
                    (Ok(source_time), Ok(destination_time)) => {
                        source_time > destination_time + std::time::Duration::from_secs(1)
                    }
                    _ => true,
                }
            }
        }
        Err(_) => true,
    };
    if !needs_copy {
        return Ok(());
    }
    match std::fs::copy(source, destination) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
fn escape_go_module_path(module: &str) -> String {
    let mut escaped = String::with_capacity(module.len());
    for ch in module.chars() {
        if ch.is_ascii_uppercase() {
            escaped.push('!');
            escaped.push(ch.to_ascii_lowercase());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

#[cfg(windows)]
fn go_workspace_modules(
    workspace_root: &Path,
) -> (std::collections::BTreeSet<(String, String)>, bool) {
    let mut modules = std::collections::BTreeSet::new();
    let mut has_requirements_without_sum = false;
    let mut stack = vec![(workspace_root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 6 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut has_go_sum = false;
        let mut has_requirements = false;
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if file_type.is_dir() && !file_type.is_symlink() {
                if !matches!(
                    name.to_ascii_lowercase().as_str(),
                    ".git"
                        | "target"
                        | "node_modules"
                        | "vendor"
                        | ".harnix"
                        | "dist"
                        | "build"
                        | "out"
                ) {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if name != "go.sum" && name != "go.mod" {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if name == "go.sum" {
                has_go_sum = true;
                for line in text.lines() {
                    let mut parts = line.split_whitespace();
                    let (Some(module), Some(version)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    let version = version.strip_suffix("/go.mod").unwrap_or(version);
                    if !module.is_empty() && !version.is_empty() {
                        modules.insert((module.to_string(), version.to_string()));
                    }
                }
            } else if name == "go.mod" {
                has_requirements = text.lines().any(|line| {
                    let trimmed = line.trim();
                    trimmed == "require ("
                        || trimmed.starts_with("require ")
                        || trimmed == "replace ("
                        || trimmed.starts_with("replace ")
                });
            }
        }
        if has_requirements && !has_go_sum {
            has_requirements_without_sum = true;
        }
    }
    (modules, has_requirements_without_sum)
}

#[cfg(windows)]
fn sync_go_modcache(workspace_root: &Path, source: &Path, destination: &Path) -> io::Result<()> {
    let (modules, fallback_full) = go_workspace_modules(workspace_root);
    if fallback_full {
        return sync_dir_tree(source, destination);
    }
    for (module, version) in modules {
        let escaped = escape_go_module_path(&module);
        let extracted_name = format!("{escaped}@{version}");
        let source_extracted = source.join(&extracted_name);
        if source_extracted.is_dir() && !source_extracted.is_symlink() {
            sync_dir_tree(&source_extracted, &destination.join(&extracted_name))?;
        }
        let source_version_dir = source
            .join("cache")
            .join("download")
            .join(&escaped)
            .join("@v");
        if !source_version_dir.is_dir() || source_version_dir.is_symlink() {
            continue;
        }
        let destination_version_dir = destination
            .join("cache")
            .join("download")
            .join(&escaped)
            .join("@v");
        std::fs::create_dir_all(&destination_version_dir)?;
        for suffix in ["mod", "info", "ziphash", "zip"] {
            let source_file = source_version_dir.join(format!("{version}.{suffix}"));
            if source_file.is_file() {
                copy_file_if_needed(
                    &source_file,
                    &destination_version_dir.join(format!("{version}.{suffix}")),
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn prepare_windows_cargo_cache(
    policy: &mut SandboxPolicy,
    home: &Path,
    temp: &Path,
) -> io::Result<()> {
    let registry = home.join("registry");
    if registry.is_dir()
        && !registry.is_symlink()
        && !registry.starts_with(&policy.workspace_root)
        && !registry.starts_with(&policy.scratch_dir)
    {
        let shared = prepare_windows_shared_cache(policy, r"cargo\registry", |root| {
            for sub in ["index", "cache"] {
                let source = registry.join(sub);
                if source.is_dir() && !source.is_symlink() {
                    sync_dir_tree(&source, &root.join(sub))?;
                }
            }
            Ok(())
        })?;
        let temp_registry = temp.join("registry");
        std::fs::create_dir_all(temp_registry.join("src"))?;
        for sub in ["index", "cache"] {
            let source = shared.join(sub);
            if source.is_dir() {
                link_cargo_cache(&source, &temp_registry.join(sub))?;
            }
        }
        policy.workspace_shared_read_paths.push(shared);
    }
    let git = home.join("git");
    if git.is_dir()
        && !git.is_symlink()
        && !git.starts_with(&policy.workspace_root)
        && !git.starts_with(&policy.scratch_dir)
        && cargo_workspace_uses_git_deps(&policy.workspace_root)
    {
        let shared_git =
            prepare_windows_shared_cache(policy, r"cargo\git", |root| sync_dir_tree(&git, root))?;
        link_cargo_cache(&shared_git, &temp.join("git"))?;
        policy.workspace_shared_read_paths.push(shared_git);
    }
    Ok(())
}

fn isolated_cargo_home(policy: &mut SandboxPolicy, home: &Path) -> io::Result<tempfile::TempDir> {
    let temp = tempfile::Builder::new()
        .prefix("cargo-")
        .tempdir_in(&policy.scratch_dir)?;
    // 只连接下载缓存。配置、凭据、安装的程序和锁文件都不共享。
    if let Ok(home) = home.canonicalize() {
        #[cfg(unix)]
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
            link_cargo_cache(&cache, &temp.path().join(name))?;
        }
        #[cfg(windows)]
        prepare_windows_cargo_cache(policy, &home, temp.path())?;
        for name in ["credentials", "credentials.toml"] {
            policy.deny_read_paths.push(home.join(name));
        }
    }
    #[cfg(windows)]
    configure_windows_rust_env(policy, home);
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
        if should_isolate_cargo(program, args, policy)
            && let Some(home) = default_cargo_home()
        {
            let mut isolated = policy.clone();
            let _home = isolated_cargo_home(&mut isolated, &home)?;
            return backend.run_with_options(&isolated, cwd, program, args, opts);
        }
        #[cfg(windows)]
        if rust_tool_program(program) {
            // 非离线 cargo/rustc/rustup 也要拿到工具链与 MSVC 环境；否则会停在 rustup 代理上。
            let mut env_policy = policy.clone();
            let home = default_cargo_home().unwrap_or_default();
            configure_windows_rust_env(&mut env_policy, &home);
            return backend.run_with_options(&env_policy, cwd, program, args, opts);
        }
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
        if should_isolate_cargo(program, args, policy)
            && let Some(home) = default_cargo_home()
        {
            let mut isolated = policy.clone();
            let dir = isolated_cargo_home(&mut isolated, &home)?;
            return backend.spawn_background(&isolated, cwd, program, args, timeout, vec![dir]);
        }
        #[cfg(windows)]
        if rust_tool_program(program) {
            let mut env_policy = policy.clone();
            let home = default_cargo_home().unwrap_or_default();
            configure_windows_rust_env(&mut env_policy, &home);
            return backend.spawn_background(&env_policy, cwd, program, args, timeout, Vec::new());
        }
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
            BackgroundSandboxProcess::spawn_with_stdin(
                &mut cmd,
                timeout,
                Vec::new(),
                policy.interactive_stdin,
            )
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

    fn cleanup_workspace_cache(policy: &SandboxPolicy) {
        let _ = std::fs::remove_dir_all(shared_cache_root(policy));
    }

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

    #[test]
    fn shared_cache_root_is_scoped_per_workspace() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let a_policy = SandboxPolicy::default_for_workspace(
            a.path().canonicalize().unwrap(),
            a.path().join("scratch"),
        );
        let b_policy = SandboxPolicy::default_for_workspace(
            b.path().canonicalize().unwrap(),
            b.path().join("scratch"),
        );
        assert_ne!(shared_cache_root(&a_policy), shared_cache_root(&b_policy));
        let canonical = a.path().canonicalize().unwrap();
        let canonical_text = canonical.to_string_lossy();
        let plain_text = canonical_text
            .strip_prefix(r"\\?\")
            .unwrap_or(&canonical_text);
        let verbatim = PathBuf::from(format!(r"\\?\{}", plain_text));
        let verbatim_policy =
            SandboxPolicy::default_for_workspace(verbatim, a.path().join("scratch"));
        assert_eq!(
            shared_cache_root(&a_policy),
            shared_cache_root(&verbatim_policy),
            "带 \\\\?\\ 前缀的同一工作区必须命中同一个缓存目录"
        );
    }

    #[test]
    fn isolated_cargo_home_links_host_cache_and_uses_shared_read_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("cargo-home");
        std::fs::create_dir_all(home.join("registry/index")).unwrap();
        std::fs::create_dir_all(home.join("registry/cache")).unwrap();
        std::fs::create_dir_all(home.join("git")).unwrap();
        let probe = format!("harnix-test-probe-{}.txt", std::process::id());
        std::fs::write(home.join("registry/index").join(&probe), "cached").unwrap();
        std::fs::write(home.join("git").join(&probe), "git-cached").unwrap();
        std::fs::write(home.join("config.toml"), "original").unwrap();
        std::fs::write(home.join("credentials.toml"), "secret").unwrap();
        let workspace = root.join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("Cargo.lock"),
            "[[package]]\nname = \"demo\"\nsource = \"git+https://example.org/demo\"\n",
        )
        .unwrap();
        let mut policy = SandboxPolicy::default_for_workspace(workspace, root.join("scratch"));
        std::fs::create_dir_all(&policy.scratch_dir).unwrap();
        let isolated = isolated_cargo_home(&mut policy, &home).unwrap();
        let shared_root = shared_cache_root(&policy);
        let shared_registry = shared_root.join(r"cargo\registry");
        let shared_git = shared_root.join(r"cargo\git");
        assert!(
            policy
                .workspace_shared_read_paths
                .contains(&shared_registry),
            "应只读共享缓存 registry: {:?}",
            policy.workspace_shared_read_paths
        );
        assert!(
            policy.workspace_shared_read_paths.contains(&shared_git),
            "应只读共享缓存 git: {:?}",
            policy.workspace_shared_read_paths
        );
        for name in ["registry", "git"] {
            assert!(isolated.path().join(name).is_dir());
        }
        assert_eq!(
            std::fs::read_to_string(isolated.path().join("registry/index").join(&probe)).unwrap(),
            "cached"
        );
        assert_eq!(
            std::fs::read_to_string(isolated.path().join("git").join(&probe)).unwrap(),
            "git-cached"
        );
        assert!(!isolated.path().join("config.toml").exists());
        assert!(!isolated.path().join("credentials.toml").exists());
        assert!(
            policy
                .deny_read_paths
                .contains(&home.join("credentials.toml"))
        );
        drop(isolated);
        cleanup_workspace_cache(&policy);
    }

    #[test]
    fn windows_cargo_build_commands_isolate_without_network_grant() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut policy =
            SandboxPolicy::default_for_workspace(root.join("repo"), root.join("scratch"));
        assert!(should_isolate_cargo("cargo", &["test"], &policy));
        assert!(should_isolate_cargo("cargo.exe", &["check"], &policy));
        assert!(should_isolate_cargo(
            "cargo",
            &["test", "--offline"],
            &policy
        ));
        assert!(!should_isolate_cargo("cargo", &["--version"], &policy));
        policy.proxy_port = Some(8888);
        // AppContainer 的环回隔离挡住了本机缓存代理，即使批准了 build_network 也走离线缓存。
        assert!(should_isolate_cargo("cargo", &["test"], &policy));
        assert!(should_isolate_cargo(
            "cargo",
            &["test", "--offline"],
            &policy
        ));
        assert!(rust_tool_program("cargo"));
        assert!(rust_tool_program(r"C:\Users\demo\.cargo\bin\rustc.exe"));
        assert!(!rust_tool_program("python"));
    }

    #[test]
    fn windows_msvc_tools_inject_used_dirs() {
        let Some(tools) = windows_msvc_tools() else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut policy =
            SandboxPolicy::default_for_workspace(root.join("repo"), root.join("scratch"));
        configure_windows_msvc_env(&mut policy);
        let env: std::collections::HashMap<_, _> =
            build_scrubbed_env(&policy).into_iter().collect();
        let link_dir = tools.msvc.join(r"bin\Hostx64\x64");
        let msvc_lib = tools.msvc.join("lib").join("x64");
        let msvc_include = tools.msvc.join("include");
        let sdk_lib = tools
            .sdk_root
            .join("Lib")
            .join(&tools.sdk_version)
            .join(r"um\x64");
        let sdk_include = tools.sdk_root.join("Include").join(&tools.sdk_version);
        assert!(env["LIB"].contains(&msvc_lib.to_string_lossy().into_owned()));
        assert!(env["LIB"].contains(&sdk_lib.to_string_lossy().into_owned()));
        assert!(
            env["INCLUDE"].contains(&msvc_include.to_string_lossy().into_owned()),
            "INCLUDE 应包含 MSVC 头文件目录: {}",
            env["INCLUDE"]
        );
        for name in ["ucrt", "shared", "um"] {
            let dir = sdk_include.join(name);
            if dir.is_dir() {
                assert!(
                    env["INCLUDE"].contains(&dir.to_string_lossy().into_owned()),
                    "INCLUDE 应包含 SDK {name} 头文件目录: {}",
                    env["INCLUDE"]
                );
            }
        }
        assert!(
            env["PATH"].contains(&link_dir.to_string_lossy().into_owned()),
            "PATH 应包含 MSVC 链接工具目录: {}",
            env["PATH"]
        );
        assert!(
            env["PATH"].contains(&tools.sdk_bin.to_string_lossy().into_owned()),
            "PATH 应包含 Windows SDK 工具目录: {}",
            env["PATH"]
        );
        for dir in [
            &link_dir,
            &msvc_lib,
            &msvc_include,
            &tools.sdk_bin,
            &sdk_lib,
            &sdk_include,
        ] {
            if dir.is_dir() {
                assert!(
                    policy.shared_read_paths.contains(dir),
                    "应只读共享 MSVC/SDK 目录 {}: {:?}",
                    dir.display(),
                    policy.shared_read_paths
                );
            }
        }
    }

    #[test]
    fn isolated_go_env_copies_host_modcache_readonly() {
        let Some(cache) = host_go_modcache() else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut policy =
            SandboxPolicy::default_for_workspace(root.join("repo"), root.join("scratch"));
        std::fs::create_dir_all(&policy.scratch_dir).unwrap();
        let isolated = isolated_go_env(&mut policy).unwrap();
        let shared_root = shared_cache_root(&policy).join("go-mod");
        assert!(
            policy.workspace_shared_read_paths.contains(&shared_root),
            "host_modcache={} workspace_shared={:?}",
            cache.display(),
            policy.workspace_shared_read_paths
        );
        assert_ne!(shared_root, cache);
        let env: std::collections::HashMap<_, _> =
            build_scrubbed_env(&policy).into_iter().collect();
        assert_eq!(PathBuf::from(&env["GOMODCACHE"]), shared_root);
        assert_eq!(env["GOPROXY"], "off");
        assert!(isolated.path().join("gocache").is_dir());
        drop(isolated);
        cleanup_workspace_cache(&policy);
    }

    #[test]
    fn go_modcache_selection_uses_go_sum_and_falls_back_without_it() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(
            ws.join("go.mod"),
            "module example.org/x\n\ngo 1.20\n\nrequire Example.com/Foo v1.2.0\n",
        )
        .unwrap();
        let (modules, fallback) = go_workspace_modules(&ws);
        assert!(modules.is_empty());
        assert!(fallback, "有依赖但没有 go.sum 时应回退为整树复制");

        std::fs::write(
            ws.join("go.sum"),
            "Example.com/Foo v1.2.0 h1:abc=\nExample.com/Foo v1.2.0/go.mod h1:def=\n",
        )
        .unwrap();
        let (modules, fallback) = go_workspace_modules(&ws);
        assert!(!fallback);
        assert_eq!(modules.len(), 1);
        assert!(modules.contains(&("Example.com/Foo".to_string(), "v1.2.0".to_string())));
        assert_eq!(
            escape_go_module_path("Example.com/Foo"),
            "!example.com/!foo"
        );

        let stdlib = tmp.path().join("stdlib");
        std::fs::create_dir_all(&stdlib).unwrap();
        std::fs::write(stdlib.join("go.mod"), "module example.org/std\n\ngo 1.20\n").unwrap();
        let (modules, fallback) = go_workspace_modules(&stdlib);
        assert!(modules.is_empty());
        assert!(!fallback, "只有标准库依赖的项目不需要复制模块缓存");
    }

    #[test]
    fn windows_sandbox_offline_cargo_check_reuses_host_registry_cache() {
        let backend = crate::sandbox::default_sandbox_backend();
        assert!(backend.is_available(), "Windows 原生沙箱应可用");
        let Some(home) = default_cargo_home() else {
            return;
        };
        if !home.join("registry").is_dir() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let ws = base.join("ws");
        let scratch = base.join("scratch");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(
            ws.join("Cargo.toml"),
            "[package]\nname = \"cache_probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nitoa = \"1\"\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("src/lib.rs"),
            "pub fn fmt(n: i32) -> String {\n    let mut buf = itoa::Buffer::new();\n    buf.format(n).to_string()\n}\n",
        )
        .unwrap();
        let policy = SandboxPolicy::default_for_workspace(ws.clone(), scratch.clone());
        let out = crate::sandbox::run_with_degrade_gate(
            backend.as_ref(),
            DegradePolicy::FailClosed,
            &policy,
            &ws,
            "cargo",
            &["check", "--offline"],
        )
        .expect("cargo check 应能启动");
        assert!(
            out.exit_code == 0,
            "离线 cargo 应复用宿主 registry 缓存\nstdout:\n{}\nstderr:\n{}",
            out.stdout,
            out.stderr
        );
        cleanup_workspace_cache(&policy);
    }

    #[test]
    fn windows_sandbox_go_test_reuses_host_modcache() {
        let Some(cache) = host_go_modcache() else {
            return;
        };
        if !cache.join("go.uber.org").join("multierr@v1.11.0").is_dir() {
            return;
        }
        let backend = crate::sandbox::default_sandbox_backend();
        assert!(backend.is_available(), "Windows 原生沙箱应可用");
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let ws = base.join("ws");
        let scratch = base.join("scratch");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(
            ws.join("go.mod"),
            "module example.org/cacheprobe\n\ngo 1.20\n\nrequire go.uber.org/multierr v1.11.0\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("go.sum"),
            "go.uber.org/multierr v1.11.0 h1:blXXJkSxSSfBVBlC76pxqeO+LN3aDfLQo+309xJstO0=\ngo.uber.org/multierr v1.11.0/go.mod h1:20+QtiLqy0Nd6FdQB9TLXag12DsQkrbs3htMFfDN80Y=\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("cache_test.go"),
            "package cacheprobe\n\nimport (\n\t\"testing\"\n\n\t\"go.uber.org/multierr\"\n)\n\nfunc TestCache(t *testing.T) {\n\tif multierr.Combine(nil, nil) != nil {\n\t\tt.Fatal(\"bad combine\")\n\t}\n}\n",
        )
        .unwrap();
        let policy = SandboxPolicy::default_for_workspace(ws.clone(), scratch.clone());
        let out = crate::sandbox::run_with_degrade_gate(
            backend.as_ref(),
            DegradePolicy::FailClosed,
            &policy,
            &ws,
            "go",
            &["test", "./..."],
        )
        .expect("go test 应能启动");
        assert!(
            out.exit_code == 0,
            "go test 应复用宿主模块缓存\nstdout:\n{}\nstderr:\n{}",
            out.stdout,
            out.stderr
        );
        cleanup_workspace_cache(&policy);
    }
}
