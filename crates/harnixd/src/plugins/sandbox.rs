//! 插件专用平台隔离策略：默认禁写工作区、禁网络、禁创建子进程，缺少隔离时 fail-closed。
use super::{PluginError, journal::sha256_hex};
use harnix_agent::sandbox::{SandboxPolicy, build_scrubbed_env};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const MAX_PLUGIN_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_PLUGIN_TIMEOUT: Duration = Duration::from_secs(30);
const MACOS_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[derive(Debug, Clone)]
pub struct PluginSandboxPolicy {
    pub plugin_root: PathBuf,
    pub private_dir: PathBuf,
    pub deny_read_paths: Vec<PathBuf>,
    pub allow_network: bool,
    pub allow_subprocess: bool,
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
            timeout: Duration::from_secs(5),
        }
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
    let dir = home
        .join("plugins/private")
        .join(u)
        .join(w)
        .join(safe_id)
        .join(s);
    fs::create_dir_all(&dir)
        .map_err(|e| PluginError::new("IO_ERROR", format!("创建插件私有目录失败: {e}")))?;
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

/// 生成 Linux Bubblewrap 插件隔离参数（不挂载工作区，默认 `--unshare-net`）。
pub fn build_linux_bwrap_args(
    policy: &PluginSandboxPolicy,
    program: &str,
    args: &[String],
) -> Result<Vec<String>, PluginError> {
    if !policy.plugin_root.is_absolute() || !policy.private_dir.is_absolute() {
        return Err(PluginError::new(
            "INVALID_SANDBOX_POLICY",
            "插件根与私有目录必须是绝对路径",
        ));
    }
    let mut out = vec![
        "--die-with-parent".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--ro-bind".into(),
        "/usr".into(),
        "/usr".into(),
        "--ro-bind".into(),
        "/lib".into(),
        "/lib".into(),
        "--ro-bind".into(),
        "/bin".into(),
        "/bin".into(),
        "--ro-bind".into(),
        policy.plugin_root.display().to_string(),
        policy.plugin_root.display().to_string(),
        "--bind".into(),
        policy.private_dir.display().to_string(),
        policy.private_dir.display().to_string(),
        "--dev".into(),
        "/dev".into(),
        "--proc".into(),
        "/proc".into(),
        "--chdir".into(),
        policy.private_dir.display().to_string(),
    ];
    if !policy.allow_network {
        out.push("--unshare-net".into());
    }
    out.push("--".into());
    out.push(program.to_string());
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

pub struct PluginSandbox;

impl PluginSandbox {
    pub fn check_isolation(
        _policy: &PluginSandboxPolicy,
        forced_unavailable: bool,
    ) -> Result<(), PluginError> {
        if forced_unavailable {
            return Err(PluginError::new(
                "SANDBOX_UNAVAILABLE",
                "缺少插件专用 OS 隔离（写/网/子进程），拒绝启动",
            ));
        }
        #[cfg(target_os = "macos")]
        {
            if Path::new(MACOS_SANDBOX_EXEC).is_file() {
                return Ok(());
            }
            Err(PluginError::new(
                "SANDBOX_UNAVAILABLE",
                "缺少 macOS sandbox-exec，拒绝启动插件进程",
            ))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(PluginError::new(
                "SANDBOX_UNAVAILABLE",
                "当前平台插件专用 OS 隔离尚未就绪，拒绝启动",
            ))
        }
    }

    fn build_command(
        policy: &PluginSandboxPolicy,
        program: &str,
        args: &[String],
    ) -> Result<Command, PluginError> {
        Self::check_isolation(policy, false)?;
        let _ = fs::create_dir_all(&policy.private_dir);
        #[cfg(target_os = "macos")]
        {
            let (sbpl, params) = build_macos_plugin_sbpl(policy)?;
            let mut cmd = Command::new(MACOS_SANDBOX_EXEC);
            cmd.arg("-p").arg(&sbpl);
            for (k, v) in params {
                cmd.arg(format!("-D{k}={}", v.to_string_lossy()));
            }
            cmd.arg("--").arg(program).args(args);
            cmd.current_dir(&policy.private_dir).env_clear();
            let env_policy = SandboxPolicy::default_for_workspace(
                policy.private_dir.clone(),
                policy.private_dir.clone(),
            );
            for (k, v) in build_scrubbed_env(&env_policy) {
                cmd.env(k, v);
            }
            cmd.env("HOME", &policy.private_dir);
            Ok(cmd)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (program, args);
            Err(PluginError::new(
                "SANDBOX_UNAVAILABLE",
                "当前平台插件专用 OS 隔离尚未就绪，拒绝启动",
            ))
        }
    }

    /// 在插件专用沙箱中拉起带独立 stdin/stdout/stderr 原始管道的子进程。
    pub fn spawn_stdio(
        policy: &PluginSandboxPolicy,
        program: &str,
        args: &[String],
    ) -> Result<Child, PluginError> {
        let mut cmd = Self::build_command(policy, program, args)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| PluginError::new("SANDBOX_SPAWN_FAILED", format!("启动沙箱进程失败: {e}")))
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
        let mut child = Self::spawn_stdio(policy, program, args)?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(stdin_bytes);
        }
        let timeout = policy.timeout.min(MAX_PLUGIN_TIMEOUT);
        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        let mut cancelled = false;
        let status = loop {
            if cancel_token.is_some_and(|t| t.load(Ordering::Acquire)) {
                cancelled = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        let _ = child.kill();
                        break child.wait().ok();
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break None,
            }
        };
        let mut stdout = Vec::new();
        if let Some(out) = child.stdout.take() {
            let _ = out
                .take(MAX_PLUGIN_OUTPUT_BYTES as u64)
                .read_to_end(&mut stdout);
        }
        let mut stderr = Vec::new();
        if let Some(err) = child.stderr.take() {
            let _ = err
                .take(MAX_PLUGIN_OUTPUT_BYTES as u64)
                .read_to_end(&mut stderr);
        }
        Ok(PluginExecOutput {
            exit_code: status.and_then(|s| s.code()),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            timed_out,
            cancelled,
        })
    }
}
