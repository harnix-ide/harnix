//! 插件专用平台隔离策略：默认禁写工作区、禁网络、禁创建子进程，缺少隔离时 fail-closed。
use super::{PluginError, journal::sha256_hex};
use harnix_agent::sandbox::{SandboxPolicy, build_scrubbed_env, policy::SandboxChild};
#[cfg(target_os = "macos")]
use std::process::Command;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Stdio;
#[cfg(target_os = "linux")]
mod linux;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const MAX_PLUGIN_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_PLUGIN_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(target_os = "macos")]
const MACOS_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[derive(Debug, Clone)]
pub struct PluginSandboxPolicy {
    pub plugin_root: PathBuf,
    pub private_dir: PathBuf,
    pub deny_read_paths: Vec<PathBuf>,
    pub allow_network: bool,
    pub allow_subprocess: bool,
    pub allowed_workspace_rw: Option<PathBuf>,
    first_party_vcs: bool,
    pub timeout: Duration,
}

impl PluginSandboxPolicy {
    pub fn for_plugin(
        plugin_root: PathBuf,
        private_dir: PathBuf,
        workspace_root: &Path,
        plugin_home: &Path,
    ) -> Self {
        let mut deny_read_paths = vec![
            workspace_root.to_path_buf(),
            plugin_home.join("plugins/audit"),
            plugin_home.join("plugins/trust.json"),
            plugin_home.join("plugins/revocations.json"),
        ];
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            deny_read_paths.push(home.join(".ssh"));
            deny_read_paths.push(home.join(".aws"));
            deny_read_paths.push(home.join(".gnupg"));
        }
        Self {
            plugin_root,
            private_dir,
            deny_read_paths,
            allow_network: false,
            allow_subprocess: false,
            allowed_workspace_rw: None,
            first_party_vcs: false,
            timeout: Duration::from_secs(5),
        }
    }

    /// 仅供已核验的第一方 VCS 插件（如 SVN）使用的受控沙箱策略：
    /// 放行指定工作副本读写与本地 CLI 子进程，但保持禁网与敏感目录拒绝。
    pub fn for_first_party_vcs(
        plugin_root: PathBuf,
        private_dir: PathBuf,
        workspace_root: &Path,
        plugin_home: &Path,
    ) -> Self {
        let mut policy = Self::for_plugin(plugin_root, private_dir, workspace_root, plugin_home);
        policy.deny_read_paths.retain(|p| p != workspace_root);
        policy.allowed_workspace_rw = Some(workspace_root.to_path_buf());
        policy.allow_subprocess = true;
        policy.allow_network = false;
        policy.first_party_vcs = true;
        policy
    }

    pub fn is_first_party_vcs(&self) -> bool {
        self.first_party_vcs
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginExecOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

/// 生成按用户、工作区、插件 ID 与来源隔离的私有可写目录。
pub fn plugin_private_dir(
    home: &Path,
    user_id: &str,
    workspace_root: &Path,
    plugin_id: &str,
    source_key: &str,
) -> Result<PathBuf, PluginError> {
    let u = &sha256_hex(user_id.as_bytes())[..16];
    let w = &sha256_hex(workspace_root.to_string_lossy().as_bytes())[..16];
    let s = &sha256_hex(source_key.as_bytes())[..16];
    let safe_id: String = plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe_id.is_empty() || matches!(safe_id.as_str(), "." | "..") {
        return Err(invalid_policy("插件 ID 无效"));
    }
    let mut dir = home.to_path_buf();
    for part in ["plugins", "private", u, w, &safe_id, s] {
        dir.push(part);
        if let Err(e) = fs::create_dir(&dir)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(PluginError::new(
                "IO_ERROR",
                format!("创建插件私有目录失败: {e}"),
            ));
        }
        if !dir
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir() && !m.is_symlink())
        {
            return Err(invalid_policy("插件私有目录中存在链接或非目录项"));
        }
    }
    Ok(dir)
}

fn canon_best_effort(path: &Path) -> PathBuf {
    if let Ok(c) = path.canonicalize() {
        return c;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(cp) = parent.canonicalize()
    {
        return cp.join(name);
    }
    path.to_path_buf()
}

/// 生成 macOS Seatbelt 插件专用策略：仅允许写 `private_dir`，默认禁网、禁子进程、禁读工作区与敏感目录。
pub fn build_macos_plugin_sbpl(
    policy: &PluginSandboxPolicy,
) -> Result<(String, Vec<(String, PathBuf)>), PluginError> {
    if !policy.plugin_root.is_absolute() || !policy.private_dir.is_absolute() {
        return Err(PluginError::new(
            "INVALID_SANDBOX_POLICY",
            "插件根与私有目录必须是绝对路径",
        ));
    }
    let mut params = vec![
        (
            "PLUGIN_ROOT".to_string(),
            canon_best_effort(&policy.plugin_root),
        ),
        (
            "PRIVATE_DIR".to_string(),
            canon_best_effort(&policy.private_dir),
        ),
    ];
    let mut sbpl = String::from(
        "(version 1)\n\
         (deny default)\n\
         (allow process-exec)\n\
         (allow signal (target same-sandbox))\n\
         (allow process-info* (target same-sandbox))\n\
         (allow sysctl-read)\n\
         (allow mach-lookup (global-name \"com.apple.system.opendirectoryd.libinfo\"))\n\
         (allow ipc-posix-sem)\n\
         (allow file-read-metadata)\n\
         (allow file-read* (subpath \"/usr/lib\") (subpath \"/System/Library\") (subpath \"/System/Cryptexes\") (subpath \"/Library/Apple\") (subpath \"/bin\") (subpath \"/usr/bin\") (subpath \"/usr/share\") (subpath \"/dev\") (subpath \"/private/var/db/dyld\") (subpath \"/private/etc\") (subpath \"/private/var/run\") (literal \"/\"))\n\
         (allow file-read* (subpath (param \"PLUGIN_ROOT\")))\n\
         (allow file-read* (subpath (param \"PRIVATE_DIR\")))\n\
         (allow file-write* (subpath (param \"PRIVATE_DIR\")))\n\
         (allow file-write-data (require-all (path \"/dev/null\") (vnode-type CHARACTER-DEVICE)))\n",
    );
    if let Some(ws) = &policy.allowed_workspace_rw {
        params.push(("WORKSPACE_RW".to_string(), canon_best_effort(ws)));
        sbpl.push_str(
            "(allow file-read* (subpath (param \"WORKSPACE_RW\")))\n\
             (allow file-write* (subpath (param \"WORKSPACE_RW\")))\n",
        );
    }
    if policy.first_party_vcs {
        sbpl.push_str("(allow file-read* (subpath \"/opt/homebrew\") (subpath \"/usr/local\"))\n");
    }
    if policy.allow_subprocess {
        sbpl.push_str("(allow process-fork)\n");
    }
    if policy.allow_network {
        sbpl.push_str("(allow network-outbound)\n(allow network-inbound)\n");
    }
    // 将显式拒绝读规则置于最后，确保覆盖上面的宽泛读规则。
    for (idx, deny) in policy.deny_read_paths.iter().enumerate() {
        let key = format!("DENY_READ_{idx}");
        params.push((key.clone(), canon_best_effort(deny)));
        sbpl.push_str(&format!(
            "(deny file-read* (literal (param \"{key}\")) (subpath (param \"{key}\")))\n"
        ));
        sbpl.push_str(&format!(
            "(deny file-write* (literal (param \"{key}\")) (subpath (param \"{key}\")))\n"
        ));
    }
    Ok((sbpl, params))
}

fn invalid_policy(message: &str) -> PluginError {
    PluginError::new("INVALID_SANDBOX_POLICY", message)
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn checked_policy(policy: &PluginSandboxPolicy) -> Result<PluginSandboxPolicy, PluginError> {
    if policy.allow_network || (policy.allow_subprocess && !policy.first_party_vcs) {
        return Err(invalid_policy("插件进程不能直接联网或创建子进程"));
    }
    let root = |dir: &Path| {
        if !dir.is_absolute()
            || !dir
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir() && !m.is_symlink())
        {
            return Err(invalid_policy("插件目录必须是已有的绝对路径，不能是链接"));
        }
        dir.canonicalize()
            .map_err(|_| invalid_policy("无法解析插件目录"))
    };
    let mut checked = policy.clone();
    checked.plugin_root = root(&policy.plugin_root)?;
    checked.private_dir = root(&policy.private_dir)?;
    if let Some(ws) = &policy.allowed_workspace_rw {
        if !policy.first_party_vcs {
            return Err(invalid_policy("第三方插件不能直接挂载工作区读写权限"));
        }
        let canon_ws = root(ws)?;
        if overlaps(&checked.plugin_root, &canon_ws)
            || overlaps(&checked.private_dir, &canon_ws)
            || checked
                .deny_read_paths
                .iter()
                .any(|path| overlaps(&canon_ws, &canon_best_effort(path)))
        {
            return Err(invalid_policy(
                "插件包、私有目录、工作副本和受保护目录不能重叠",
            ));
        }
        checked.allowed_workspace_rw = Some(canon_ws);
    }
    if overlaps(&checked.plugin_root, &checked.private_dir)
        || checked.deny_read_paths.iter().any(|path| {
            let deny = canon_best_effort(path);
            overlaps(&checked.plugin_root, &deny) || overlaps(&checked.private_dir, &deny)
        })
    {
        return Err(invalid_policy("插件包、私有目录和受保护目录不能重叠"));
    }
    Ok(checked)
}

// 只挂载运行程序和动态库需要的系统目录。不要把 /usr/local、宿主 /proc 和家目录带进去。
const LINUX_RUNTIME_DIRS: &[&str] = &[
    "/bin",
    "/usr/bin",
    "/lib",
    "/lib64",
    "/usr/lib",
    "/usr/lib64",
];

/// 过滤器从独立的文件描述符 3 读取，标准输入留给插件协议。
pub fn build_linux_bwrap_args(
    policy: &PluginSandboxPolicy,
    program: &str,
    args: &[String],
) -> Result<Vec<String>, PluginError> {
    if !policy.plugin_root.is_absolute()
        || !policy.private_dir.is_absolute()
        || policy.allow_network
        || (policy.allow_subprocess && !policy.first_party_vcs)
    {
        return Err(invalid_policy(
            "Linux 插件沙箱要求绝对路径、禁网络和禁子进程",
        ));
    }
    let mut out: Vec<String> = [
        "--die-with-parent",
        "--new-session",
        "--unshare-user",
        "--disable-userns",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-net",
        "--cap-drop",
        "ALL",
        "--seccomp",
        "3",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for dir in LINUX_RUNTIME_DIRS {
        let root = canon_best_effort(Path::new(dir));
        if policy
            .deny_read_paths
            .iter()
            .chain([&policy.private_dir, &policy.plugin_root])
            .chain(policy.allowed_workspace_rw.iter())
            .any(|path| overlaps(&canon_best_effort(path), &root))
        {
            return Err(invalid_policy("系统运行库与插件或受保护目录重叠"));
        }
        out.extend(["--ro-bind-try".into(), (*dir).into(), (*dir).into()]);
    }
    let private = policy
        .private_dir
        .to_str()
        .ok_or_else(|| invalid_policy("私有目录不是 UTF-8"))?;
    let package = policy
        .plugin_root
        .to_str()
        .ok_or_else(|| invalid_policy("插件目录不是 UTF-8"))?;
    if let Some(ws) = &policy.allowed_workspace_rw {
        let ws_str = ws
            .to_str()
            .ok_or_else(|| invalid_policy("工作副本目录不是 UTF-8"))?;
        out.extend(["--bind".into(), ws_str.into(), ws_str.into()]);
    }
    out.extend(
        [
            "--ro-bind",
            package,
            package,
            "--bind",
            private,
            private,
            "--dev-bind",
            "/dev/null",
            "/dev/null",
            "--ro-bind",
            "/dev/urandom",
            "/dev/urandom",
            "--remount-ro",
            "/",
            "--chdir",
            private,
            "--",
            program,
        ]
        .into_iter()
        .map(str::to_owned),
    );
    out.extend(args.iter().cloned());
    Ok(out)
}

/// 描述 Windows AppContainer 插件隔离边界（仅写私有目录、默认无网络 SID、不授工作区 ACL）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsPluginIsolation {
    pub read_only_roots: Vec<PathBuf>,
    pub writable_root: PathBuf,
    pub internet_capability: bool,
    pub workspace_acl_granted: bool,
    pub allow_child_processes: bool,
}

pub fn describe_windows_plugin_isolation(policy: &PluginSandboxPolicy) -> WindowsPluginIsolation {
    WindowsPluginIsolation {
        read_only_roots: vec![policy.plugin_root.clone()],
        writable_root: policy.private_dir.clone(),
        internet_capability: policy.allow_network,
        workspace_acl_granted: false,
        allow_child_processes: policy.allow_subprocess,
    }
}

/// 在宿主上静态探测可执行文件是否存在，**绝不执行该程序**。
pub fn probe_host_tool(program: &str) -> bool {
    let p = Path::new(program);
    let is_exec = |candidate: &Path| {
        let Ok(meta) = fs::metadata(candidate) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    };
    if p.is_absolute() || program.contains(std::path::MAIN_SEPARATOR) {
        return is_exec(p);
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| is_exec(&dir.join(program)))
}

fn plugin_env(policy: &PluginSandboxPolicy) -> Vec<(String, String)> {
    let base = SandboxPolicy::default_for_workspace(
        policy.private_dir.clone(),
        policy.private_dir.clone(),
    );
    let mut env = build_scrubbed_env(&base);
    env.retain(|(key, _)| {
        matches!(
            key.to_ascii_uppercase().as_str(),
            "LANG" | "LC_ALL" | "LC_CTYPE" | "SYSTEMROOT" | "WINDIR"
        )
    });
    let home = policy.private_dir.display().to_string();
    for key in ["TMPDIR", "TEMP", "TMP", "HOME", "USERPROFILE"] {
        env.push((key.to_string(), home.clone()));
    }
    #[cfg(unix)]
    env.push(("PATH".into(), "/usr/bin:/bin".into()));
    env
}

pub struct PluginSandbox;

impl PluginSandbox {
    pub fn check_isolation(
        policy: &PluginSandboxPolicy,
        forced_unavailable: bool,
    ) -> Result<(), PluginError> {
        if forced_unavailable {
            return Err(PluginError::new(
                "SANDBOX_UNAVAILABLE",
                "缺少插件专用 OS 隔离，拒绝启动",
            ));
        }
        let checked = checked_policy(policy)?;
        Self::probe(&checked)
    }

    fn probe(_policy: &PluginSandboxPolicy) -> Result<(), PluginError> {
        #[cfg(target_os = "macos")]
        if Path::new(MACOS_SANDBOX_EXEC).is_file() {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if linux::probe(_policy)? {
            return Ok(());
        }
        #[cfg(windows)]
        if harnix_win_sandbox::is_available() {
            return Ok(());
        }
        Err(PluginError::new(
            "SANDBOX_UNAVAILABLE",
            "无法建立插件专用隔离，拒绝启动",
        ))
    }

    /// 在插件沙箱里保留三条独立的原始管道，避免混入协议以外的输出。
    pub fn spawn_stdio(
        policy: &PluginSandboxPolicy,
        program: &str,
        args: &[String],
    ) -> Result<SandboxChild, PluginError> {
        let policy = checked_policy(policy)?;
        Self::probe(&policy)?;
        let env = plugin_env(&policy);
        let spawn_error = |e: String| PluginError::new("SANDBOX_SPAWN_FAILED", e);
        #[cfg(windows)]
        {
            harnix_win_sandbox::spawn_plugin(
                &policy.plugin_root,
                &policy.private_dir,
                program,
                args,
                &env,
            )
            .map(SandboxChild::Win)
            .map_err(spawn_error)
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            #[cfg(target_os = "linux")]
            let mut cmd = linux::command(&policy, program, args)?;
            #[cfg(target_os = "macos")]
            let mut cmd = {
                let (sbpl, params) = build_macos_plugin_sbpl(&policy)?;
                let mut cmd = Command::new(MACOS_SANDBOX_EXEC);
                cmd.arg("-p").arg(sbpl);
                for (k, v) in params {
                    cmd.arg(format!("-D{k}={}", v.to_string_lossy()));
                }
                cmd.arg("--").arg(program).args(args);
                cmd
            };
            cmd.current_dir(&policy.private_dir)
                .env_clear()
                .envs(env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map(SandboxChild::Std)
                .map_err(|e| spawn_error(e.to_string()))
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (env, program, args);
            Err(spawn_error("当前平台不支持插件隔离".into()))
        }
    }

    /// 在插件专用沙箱中执行一次性命令，支持超时与取消令牌中止。
    pub fn run(
        policy: &PluginSandboxPolicy,
        program: &str,
        args: &[String],
        stdin_bytes: &[u8],
        cancel_token: Option<&AtomicBool>,
    ) -> Result<PluginExecOutput, PluginError> {
        if cancel_token.is_some_and(|t| t.load(Ordering::Acquire)) {
            return Ok(PluginExecOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                cancelled: true,
            });
        }
        let child = Self::spawn_stdio(policy, program, args)?;
        capture_child(
            child,
            stdin_bytes,
            policy.timeout.min(MAX_PLUGIN_TIMEOUT),
            cancel_token,
            MAX_PLUGIN_OUTPUT_BYTES,
        )
    }
}

// 三条管道同时读写。等待退出后才读输出，可能让写满管道的子进程一直等到超时。
pub(super) fn capture_child(
    mut child: SandboxChild,
    input: &[u8],
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    limit: usize,
) -> Result<PluginExecOutput, PluginError> {
    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    for (is_stderr, mut stream) in [
        (false, child.take_stdout().expect("stdout piped")),
        (true, child.take_stderr().expect("stderr piped")),
    ] {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let result = stream
                .by_ref()
                .take(limit as u64 + 1)
                .read_to_end(&mut buf)
                .map(|_| buf);
            let _ = tx.send((is_stderr, result));
        });
    }
    drop(tx);
    if let Some(mut stdin) = child.take_stdin() {
        let bytes = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    let mut stdout = None;
    let mut stderr = None;
    let mut status = None;
    let mut error = None;
    let (timed_out, cancelled) = loop {
        let cancelled = cancel.is_some_and(|t| t.load(Ordering::Acquire));
        if cancelled || started.elapsed() >= timeout || error.is_some() {
            let _ = child.kill_child();
            let _ = child.wait_code();
            break (!cancelled, cancelled);
        }
        if status.is_none() {
            match child.try_wait_code() {
                Ok(exit) => status = exit,
                Err(e) => {
                    error = Some(e.to_string());
                    continue;
                }
            }
        }
        if stdout.is_some() && stderr.is_some() {
            if status.is_some() {
                break (false, false);
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok((err, Ok(buf))) if buf.len() <= limit => {
                let text = String::from_utf8_lossy(&buf).into_owned();
                if err {
                    stderr = Some(text)
                } else {
                    stdout = Some(text)
                }
            }
            Ok((_, Ok(_))) => error = Some("程序输出超过上限".into()),
            Ok((_, Err(e))) => error = Some(e.to_string()),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                error = Some("读取管道已关闭".into())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    if let Some(message) = error {
        return Err(PluginError::new("PLUGIN_IO", message));
    }
    Ok(PluginExecOutput {
        exit_code: status.filter(|code| *code >= 0 && !timed_out && !cancelled),
        stdout: stdout.unwrap_or_default(),
        stderr: stderr.unwrap_or_default(),
        timed_out,
        cancelled,
    })
}
