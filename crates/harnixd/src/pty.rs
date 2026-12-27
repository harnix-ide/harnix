//! `harnixd` 托管本地 PTY 会话管理器：断线保活、scrollback 回放、环境清洗与 OSC 52 默认拦截（NFR-S / FR-G5）。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use harnix_protocol::{PtyOpenReq, PtyOpenResp, PtySessionInfo};
use harnix_workspace::load_resolved_config;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::broadcast;

const MAX_SCROLLBACK_BYTES: usize = 256 * 1024;
const SENSITIVE_ENV_VARS: &[&str] = &[
    "HARNIX_TOKEN",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "AWS_SECRET_ACCESS_KEY",
];

/// 流式 OSC 52 状态机过滤器：默认（`allow_osc52=false`）剥离跨分片的 `\x1b]52;...(\x07|\x1b\\)`。
#[derive(Debug, Default)]
pub struct Osc52Filter {
    state: FilterState,
}

#[derive(Debug, Default)]
enum FilterState {
    #[default]
    Normal,
    AfterEsc,
    OscCode(Vec<u8>),
    SuppressOsc52 {
        prev_esc: bool,
    },
}

impl Osc52Filter {
    /// 处理一段 PTY 输出字节并返回过滤后的切片。
    pub fn push(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        for &b in input {
            let cur = std::mem::take(&mut self.state);
            match cur {
                FilterState::Normal => {
                    if b == 0x1b {
                        self.state = FilterState::AfterEsc;
                    } else {
                        out.push(b);
                    }
                }
                FilterState::AfterEsc => {
                    if b == b']' {
                        self.state = FilterState::OscCode(Vec::new());
                    } else {
                        out.push(0x1b);
                        if b == 0x1b {
                            self.state = FilterState::AfterEsc;
                        } else {
                            out.push(b);
                        }
                    }
                }
                FilterState::OscCode(mut code) => {
                    if b == b';' {
                        if code == b"52" {
                            self.state = FilterState::SuppressOsc52 { prev_esc: false };
                        } else {
                            out.extend_from_slice(b"\x1b]");
                            out.extend_from_slice(&code);
                            out.push(b';');
                        }
                    } else if b == 0x07 || code.len() >= 32 {
                        out.extend_from_slice(b"\x1b]");
                        out.extend_from_slice(&code);
                        out.push(b);
                    } else {
                        code.push(b);
                        self.state = FilterState::OscCode(code);
                    }
                }
                FilterState::SuppressOsc52 { prev_esc } => {
                    if b == 0x07 || (prev_esc && b == b'\\') {
                        self.state = FilterState::Normal;
                    } else {
                        self.state = FilterState::SuppressOsc52 {
                            prev_esc: b == 0x1b,
                        };
                    }
                }
            }
        }
        out
    }
}

/// 处理 ConPTY 会话开头的初始化光标查询。
///
/// `portable-pty` 在 Windows 上用 `PSEUDOCONSOLE_INHERIT_CURSOR` 打开伪控制台，
/// ConPTY 会先输出 `ESC[6n`，等宿主在输入管上回复光标位置后才继续启动 shell；
/// 不回复会一直卡住。这里只在会话开头截留这一次查询并代答 `1;1`，之后的查询照常透传。
#[derive(Debug)]
struct ConPtyCursorReply {
    pending: Vec<u8>,
    active: bool,
}

// Windows 下 active 默认为 true，非 Windows 下为 false，不能改成 #[derive(Default)]。
#[allow(clippy::derivable_impls)]
impl Default for ConPtyCursorReply {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            active: cfg!(windows),
        }
    }
}

impl ConPtyCursorReply {
    const QUERY: &'static [u8] = b"\x1b[6n";
    const REPLY: &'static [u8] = b"\x1b[1;1R";

    /// 返回需要转发的字节；`None` 表示状态机未启用或已失活，调用方直接用原始输入，
    /// 避免在 PTY 输出热路径上多复制一次。
    fn process(&mut self, input: &[u8]) -> (Option<Vec<u8>>, Option<&'static [u8]>) {
        if !self.active {
            return (None, None);
        }
        self.pending.extend_from_slice(input);
        if self.pending.starts_with(Self::QUERY) {
            let rest = self.pending[Self::QUERY.len()..].to_vec();
            self.pending.clear();
            self.active = false;
            return (Some(rest), Some(Self::REPLY));
        }
        if Self::QUERY.starts_with(&self.pending) {
            return (Some(Vec::new()), None);
        }
        self.active = false;
        (Some(std::mem::take(&mut self.pending)), None)
    }

    /// 读线程退出时取出还没凑成完整查询的前缀，避免把首段输出吞掉。
    fn finish(&mut self) -> Option<Vec<u8>> {
        self.active = false;
        if self.pending.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.pending))
        }
    }
}

/// 按当前会话配置过滤、存 scrollback 并广播一段 PTY 输出。
fn emit_output(sess: &PtySession, filter: &mut Osc52Filter, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let chunk = if sess.allow_osc52 {
        bytes.to_vec()
    } else {
        filter.push(bytes)
    };
    if chunk.is_empty() {
        return;
    }
    if let Ok(mut sb) = sess.scrollback.lock() {
        sb.extend_from_slice(&chunk);
        if sb.len() > MAX_SCROLLBACK_BYTES {
            let drop_len = sb.len() - MAX_SCROLLBACK_BYTES;
            sb.drain(0..drop_len);
        }
    }
    let _ = sess.tx.send(PtyEvent::Output(chunk));
}

/// PTY 读取线程的逐块输出处理，独立出来便于单测失败路径和退出冲刷。
#[derive(Default)]
struct PtyOutputPump {
    filter: Osc52Filter,
    cursor_reply: ConPtyCursorReply,
}

impl PtyOutputPump {
    fn feed(&mut self, sess: &PtySession, input: &[u8]) -> Result<(), String> {
        let (owned, reply) = self.cursor_reply.process(input);
        if let Some(reply) = reply {
            sess.write_input(reply)?;
        }
        emit_output(sess, &mut self.filter, owned.as_deref().unwrap_or(input));
        Ok(())
    }

    fn finish(&mut self, sess: &PtySession) {
        if let Some(rest) = self.cursor_reply.finish() {
            emit_output(sess, &mut self.filter, &rest);
        }
    }
}

/// 读线程结束时的收尾：冲刷前缀、记录退出码并广播 Exited。
fn finish_reader_session(
    sess: &PtySession,
    pump: &mut PtyOutputPump,
    handshake_failed: bool,
) -> i32 {
    pump.finish(sess);
    sess.alive.store(false, Ordering::SeqCst);
    let code = if handshake_failed {
        1
    } else {
        sess.child
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
            .and_then(|mut ch| ch.wait().ok())
            .map(|st| st.exit_code() as i32)
            .unwrap_or(0)
    };
    if let Ok(mut ec) = sess.exit_code.lock() {
        *ec = Some(code);
    }
    let _ = sess.tx.send(PtyEvent::Exited(code));
    code
}

/// 广播给所有附着客户端的 PTY 输出或退出事件。
#[derive(Debug, Clone)]
pub enum PtyEvent {
    Output(Vec<u8>),
    Exited(i32),
}

/// 单个持久化 PTY 会话（与客户端网络流解耦）。
pub struct PtySession {
    pub session_id: u64,
    pub pid: u32,
    pub cwd: String,
    pub allow_osc52: bool,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    scrollback: Mutex<Vec<u8>>,
    tx: broadcast::Sender<PtyEvent>,
    alive: AtomicBool,
    exit_code: Mutex<Option<i32>>,
    clients_attached: AtomicUsize,
}

impl PtySession {
    /// 写入终端输入字节。
    pub fn write_input(&self, data: &[u8]) -> Result<(), String> {
        let mut guard = self.writer.lock().map_err(|_| "pty writer lock poisoned")?;
        let Some(writer) = guard.as_mut() else {
            return Err("PTY 已关闭".to_string());
        };
        writer
            .write_all(data)
            .and_then(|()| writer.flush())
            .map_err(|err| format!("写入 PTY 失败: {err}"))
    }

    /// 调整终端行列尺寸。
    pub fn resize(&self, cols: u32, rows: u32) -> Result<(), String> {
        let guard = self.master.lock().map_err(|_| "pty master lock poisoned")?;
        let Some(master) = guard.as_ref() else {
            return Ok(());
        };
        master
            .resize(PtySize {
                rows: rows.clamp(4, 500) as u16,
                cols: cols.clamp(10, 1000) as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| format!("调整 PTY 尺寸失败: {err}"))
    }

    /// 订阅后续输出，同时原子获取当前 `scrollback` 快照。
    pub fn subscribe_with_scrollback(
        &self,
    ) -> (Vec<u8>, broadcast::Receiver<PtyEvent>, Option<i32>) {
        let rx = self.tx.subscribe();
        let sb = self
            .scrollback
            .lock()
            .map(|buf| buf.clone())
            .unwrap_or_default();
        let code = self.exit_code.lock().ok().and_then(|c| *c);
        (sb, rx, code)
    }

    pub fn attach_client(&self) {
        self.clients_attached.fetch_add(1, Ordering::SeqCst);
    }

    pub fn detach_client(&self) {
        let _ = self
            .clients_attached
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                Some(v.saturating_sub(1))
            });
    }

    pub fn info(&self) -> PtySessionInfo {
        PtySessionInfo {
            session_id: self.session_id,
            pid: self.pid,
            cwd: self.cwd.clone(),
            alive: self.alive.load(Ordering::SeqCst),
            clients_attached: self.clients_attached.load(Ordering::SeqCst) as u32,
            allow_osc52: self.allow_osc52,
        }
    }

    /// 主动结束底层子进程并释放 PTY 主端句柄。
    pub fn terminate(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Ok(mut w) = self.writer.lock() {
            *w = None;
        }
        if let Ok(mut ch) = self.child.lock()
            && let Some(mut child) = ch.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(mut m) = self.master.lock() {
            *m = None;
        }
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// 服务端级 PTY 会话管理池。
pub struct PtyManager {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<u64, Arc<PtySession>>>,
}

impl Default for PtyManager {
    fn default() -> Self {
        Self::new()
    }
}

fn same_workspace(a: &str, b: &str) -> bool {
    a == b
        || matches!((Path::new(a).canonicalize(),Path::new(b).canonicalize()),(Ok(x),Ok(y)) if x==y)
}

/// Windows 的 `canonicalize` 会带 `\\?\` 前缀，CMD 会把它当成 UNC 路径并退回
/// `C:\Windows`。传给 shell 前还原成普通路径，会话记录仍保留规范路径。
fn shell_working_dir(cwd: &Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let text = cwd.as_os_str().to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest);
        }
    }
    cwd.to_path_buf()
}

impl PtyManager {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// 新建或重附着 `session_id` 对应的持久化 PTY 会话。
    pub fn open_or_reattach(
        &self,
        req: &PtyOpenReq,
    ) -> Result<(Arc<PtySession>, PtyOpenResp), String> {
        if req.session_id != 0 {
            let existing = self
                .sessions
                .lock()
                .map_err(|_| "pty sessions lock poisoned")?
                .get(&req.session_id)
                .cloned();
            if let Some(session) = existing {
                if !req.workspace_root.is_empty()
                    && !same_workspace(&session.cwd, &req.workspace_root)
                {
                    return Err("终端不属于这个工作区".into());
                }
                let (scrollback, _, _) = session.subscribe_with_scrollback();
                session.attach_client();
                let resp = PtyOpenResp {
                    accepted: true,
                    session_id: session.session_id,
                    pid: session.pid,
                    reattached: true,
                    allow_osc52: session.allow_osc52,
                    scrollback,
                    error_message: String::new(),
                };
                return Ok((session, resp));
            }
            return Err(format!("PTY 会话 {} 不存在或已清理", req.session_id));
        }

        let cwd = if req.workspace_root.is_empty() {
            std::env::current_dir()
                .unwrap_or_else(|_| Path::new("/").to_path_buf())
                .to_string_lossy()
                .into_owned()
        } else {
            req.workspace_root.clone()
        };
        // 固定启动时的真实目录。符号链接改指向后，原终端仍归原工作区。
        let cwd = Path::new(&cwd)
            .canonicalize()
            .map_err(|e| format!("无法打开终端工作目录。{e}"))?
            .to_str()
            .ok_or("无法识别终端工作目录")?
            .to_owned();
        let cwd_path = Path::new(&cwd);
        if !cwd_path.is_dir() {
            return Err(format!("终端工作目录不存在: {cwd}"));
        }

        let resolved = load_resolved_config(None, cwd_path);
        let allow_osc52 = resolved.effective.terminal.allow_osc52;
        let shell_bin = if !req.shell.trim().is_empty() {
            req.shell.trim().to_string()
        } else if let Some(cfg_shell) = resolved.effective.terminal.shell {
            cfg_shell
        } else {
            default_shell()
        };

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: req.rows.clamp(8, 500) as u16,
                cols: req.cols.clamp(20, 1000) as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| format!("创建 PTY 失败: {err}"))?;

        let mut cmd = CommandBuilder::new(&shell_bin);
        cmd.cwd(shell_working_dir(cwd_path));
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for var in SENSITIVE_ENV_VARS {
            cmd.env_remove(var);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|err| format!("启动 shell ({shell_bin}) 失败: {err}"))?;
        let pid = child.process_id().unwrap_or(0);
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| format!("打开 PTY 读取端失败: {err}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|err| format!("打开 PTY 写入端失败: {err}"))?;

        let session_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, _) = broadcast::channel(256);
        let session = Arc::new(PtySession {
            session_id,
            pid,
            cwd,
            allow_osc52,
            writer: Mutex::new(Some(writer)),
            master: Mutex::new(Some(pair.master)),
            child: Mutex::new(Some(child)),
            scrollback: Mutex::new(Vec::with_capacity(4096)),
            tx: tx.clone(),
            alive: AtomicBool::new(true),
            exit_code: Mutex::new(None),
            clients_attached: AtomicUsize::new(1),
        });

        self.sessions
            .lock()
            .map_err(|_| "pty sessions lock poisoned")?
            .insert(session_id, Arc::clone(&session));

        let weak_session = Arc::downgrade(&session);
        thread::Builder::new()
            .name(format!("harnix-pty-{session_id}"))
            .spawn(move || {
                let mut pump = PtyOutputPump::default();
                let mut buf = [0u8; 4096];
                let mut handshake_failed = false;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let Some(sess) = weak_session.upgrade() else {
                                break;
                            };
                            if let Err(err) = pump.feed(&sess, &buf[..n]) {
                                handshake_failed = true;
                                sess.terminate();
                                let _ = writeln!(
                                    std::io::stderr(),
                                    "PTY 会话 #{session_id} 回复 ConPTY 光标查询失败: {err}"
                                );
                                break;
                            }
                        }
                    }
                }
                if let Some(sess) = weak_session.upgrade() {
                    finish_reader_session(&sess, &mut pump, handshake_failed);
                }
            })
            .map_err(|err| format!("启动 PTY 读取线程失败: {err}"))?;

        let resp = PtyOpenResp {
            accepted: true,
            session_id,
            pid,
            reattached: false,
            allow_osc52,
            scrollback: Vec::new(),
            error_message: String::new(),
        };
        Ok((session, resp))
    }

    /// 传入工作区时，只列出该目录的会话。
    pub fn list_sessions(&self, workspace_root: &str) -> Vec<PtySessionInfo> {
        let Ok(guard) = self.sessions.lock() else {
            return Vec::new();
        };
        let mut items: Vec<PtySessionInfo> = guard
            .values()
            .filter(|s| workspace_root.is_empty() || same_workspace(&s.cwd, workspace_root))
            .map(|s| s.info())
            .collect();
        items.sort_by_key(|i| i.session_id);
        items
    }

    pub(crate) fn workspace(&self, id: u64) -> Option<String> {
        self.sessions
            .lock()
            .ok()?
            .get(&id)
            .map(|session| session.cwd.clone())
    }

    /// 显式销毁指定 PTY 会话。
    pub fn kill_session(&self, session_id: u64) -> bool {
        let removed = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&session_id));
        if let Some(session) = removed {
            session.terminate();
            true
        } else {
            false
        }
    }

    /// 随守护进程退出销毁全部 PTY 会话，杜绝孤儿进程。
    pub fn shutdown_all(&self) {
        if let Ok(mut map) = self.sessions.lock() {
            for (_, session) in map.drain() {
                session.terminate();
            }
        }
    }
}

fn default_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".to_string())
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_filter_strips_split_sequences_and_keeps_plain_text() {
        let mut filter = Osc52Filter::default();
        let mut out = Vec::new();
        out.extend_from_slice(&filter.push(b"hello \x1b]5"));
        out.extend_from_slice(&filter.push(b"2;c;SGVsbG8=\x07 world"));
        out.extend_from_slice(&filter.push(b"\x1b]0;safe-title\x07!"));
        assert_eq!(
            String::from_utf8_lossy(&out),
            "hello  world\x1b]0;safe-title\x07!"
        );
    }

    #[test]
    fn conpty_cursor_query_is_answered_once_and_not_forwarded() {
        let mut reply = ConPtyCursorReply {
            pending: Vec::new(),
            active: true,
        };
        let (out, answer) = reply.process(b"\x1b[6n");
        assert_eq!(out, Some(Vec::new()));
        assert_eq!(answer, Some(&b"\x1b[1;1R"[..]));
        assert!(!reply.active);
        assert_eq!(reply.finish(), None);

        // 后续应用自己发出的查询要原样透传；None 表示直接转发原始输入。
        let (out, answer) = reply.process(b"\x1b[6nhello");
        assert!(out.is_none());
        assert!(answer.is_none());
    }

    #[test]
    fn conpty_cursor_query_handles_split_reads_and_trailing_output() {
        let mut reply = ConPtyCursorReply {
            pending: Vec::new(),
            active: true,
        };
        assert_eq!(reply.process(b"\x1b["), (Some(Vec::new()), None));
        assert_eq!(reply.process(b"6"), (Some(Vec::new()), None));
        let (out, answer) = reply.process(b"n\x1b[?25h");
        assert_eq!(out, Some(b"\x1b[?25h".to_vec()));
        assert_eq!(answer, Some(&b"\x1b[1;1R"[..]));
        assert_eq!(reply.finish(), None);
    }

    #[test]
    fn conpty_cursor_reply_leaves_plain_output_alone() {
        let mut reply = ConPtyCursorReply {
            pending: Vec::new(),
            active: true,
        };
        let (out, answer) = reply.process(b"hello");
        assert_eq!(out, Some(b"hello".to_vec()));
        assert!(answer.is_none());
        assert!(!reply.active);
        let (out, answer) = reply.process(b"\x1b[6n");
        assert!(out.is_none());
        assert!(answer.is_none());
    }

    #[test]
    fn conpty_cursor_reply_finish_flushes_partial_prefix() {
        let mut reply = ConPtyCursorReply {
            pending: Vec::new(),
            active: true,
        };
        let (out, answer) = reply.process(b"\x1b[6");
        assert_eq!(out, Some(Vec::new()));
        assert!(answer.is_none());
        assert_eq!(reply.finish(), Some(b"\x1b[6".to_vec()));
        assert_eq!(reply.finish(), None);
        let (out, answer) = reply.process(b"plain");
        assert!(out.is_none());
        assert!(answer.is_none());
    }

    #[test]
    fn conpty_cursor_reply_is_inactive_off_windows() {
        let mut reply = ConPtyCursorReply::default();
        if cfg!(windows) {
            assert!(reply.active);
            let (out, answer) = reply.process(b"\x1b[6n");
            assert_eq!(out, Some(Vec::new()));
            assert_eq!(answer, Some(&b"\x1b[1;1R"[..]));
        } else {
            assert!(!reply.active);
            let (out, answer) = reply.process(b"\x1b[6n");
            assert!(out.is_none());
            assert!(answer.is_none());
        }
    }

    #[derive(Clone)]
    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn test_session(writer: Option<Box<dyn Write + Send>>) -> PtySession {
        let (tx, _) = broadcast::channel::<PtyEvent>(16);
        PtySession {
            session_id: 1,
            pid: 0,
            cwd: String::new(),
            allow_osc52: false,
            writer: Mutex::new(writer),
            master: Mutex::new(None),
            child: Mutex::new(None),
            scrollback: Mutex::new(Vec::new()),
            tx,
            alive: AtomicBool::new(true),
            exit_code: Mutex::new(None),
            clients_attached: AtomicUsize::new(0),
        }
    }

    fn active_pump() -> PtyOutputPump {
        PtyOutputPump {
            filter: Osc52Filter::default(),
            cursor_reply: ConPtyCursorReply {
                pending: Vec::new(),
                active: true,
            },
        }
    }

    #[test]
    fn output_pump_replies_to_cursor_query_and_forwards_tail() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let sess = test_session(Some(Box::new(SharedWriter(Arc::clone(&written)))));
        let mut rx = sess.tx.subscribe();
        let mut pump = active_pump();
        pump.feed(&sess, b"\x1b[6nhello").unwrap();
        assert_eq!(written.lock().unwrap().as_slice(), b"\x1b[1;1R");
        assert_eq!(sess.scrollback.lock().unwrap().as_slice(), b"hello");
        assert!(matches!(
            rx.try_recv(),
            Ok(PtyEvent::Output(bytes)) if bytes.as_slice() == b"hello"
        ));

        // 失活之后应用自己的查询原样透传，不再重复代答。
        written.lock().unwrap().clear();
        pump.feed(&sess, b"\x1b[6n").unwrap();
        assert!(written.lock().unwrap().is_empty());
        assert!(matches!(
            rx.try_recv(),
            Ok(PtyEvent::Output(bytes)) if bytes.as_slice() == b"\x1b[6n"
        ));
    }

    #[test]
    fn output_pump_finish_flushes_partial_prefix_before_exit() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let sess = test_session(Some(Box::new(SharedWriter(Arc::clone(&written)))));
        let mut rx = sess.tx.subscribe();
        let mut pump = active_pump();
        pump.feed(&sess, b"\x1b[6").unwrap();
        assert!(sess.scrollback.lock().unwrap().is_empty());
        assert!(rx.try_recv().is_err());

        let code = finish_reader_session(&sess, &mut pump, false);
        assert_eq!(code, 0);
        assert!(!sess.alive.load(Ordering::SeqCst));
        assert_eq!(*sess.exit_code.lock().unwrap(), Some(0));
        assert_eq!(sess.scrollback.lock().unwrap().as_slice(), b"\x1b[6");
        assert!(matches!(
            rx.try_recv(),
            Ok(PtyEvent::Output(bytes)) if bytes.as_slice() == b"\x1b[6"
        ));
        assert!(matches!(rx.try_recv(), Ok(PtyEvent::Exited(0))));
    }

    #[test]
    fn output_pump_reply_failure_marks_handshake_exit_code_one() {
        let sess = test_session(None);
        let mut rx = sess.tx.subscribe();
        let mut pump = active_pump();
        let err = pump.feed(&sess, b"\x1b[6n").unwrap_err();
        assert!(err.contains("已关闭"), "unexpected error: {err}");
        assert!(sess.scrollback.lock().unwrap().is_empty());
        assert!(rx.try_recv().is_err());

        let code = finish_reader_session(&sess, &mut pump, true);
        assert_eq!(code, 1);
        assert!(!sess.alive.load(Ordering::SeqCst));
        assert_eq!(*sess.exit_code.lock().unwrap(), Some(1));
        assert!(matches!(rx.try_recv(), Ok(PtyEvent::Exited(1))));
    }

    #[test]
    fn shell_working_dir_strips_verbatim_prefix_on_windows() {
        let path = Path::new(r"\\?\F:\ws\harnix");
        if cfg!(windows) {
            assert_eq!(shell_working_dir(path), Path::new(r"F:\ws\harnix"));
            assert_eq!(
                shell_working_dir(Path::new(r"\\?\UNC\server\share")),
                Path::new(r"\\server\share")
            );
        } else {
            assert_eq!(shell_working_dir(path), path);
        }
    }
}
