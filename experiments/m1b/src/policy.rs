//! 沙箱策略模型、环境清洗、两档降级门控与后端抽象。

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// 沙箱不可用时的降级策略（D65 两档 UX）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegradePolicy {
    /// 第一档默认拒绝：未建立 OS 沙箱绝不执行命令。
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
            Self::UnavailableFailClosed(msg) => write!(f, "沙箱不可用已默认拒绝（第一档）: {msg}"),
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
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub proxy_port: Option<u16>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub proxy_uds: Option<PathBuf>,
    pub extra_env: Vec<(String, String)>,
}

/// 沙箱执行返回结果。
#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// 沙箱后端统一抽象，隔离底层平台实现细节。
pub trait SandboxBackend {
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn run(
        &self,
        policy: &SandboxPolicy,
        cwd: &Path,
        program: &str,
        args: &[&str],
    ) -> Result<CommandOutput, SandboxError>;
}

const SENSITIVE_ENV_KEYS: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "NPM_TOKEN",
    "PYPI_TOKEN",
    "ALL_PROXY",
    "all_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
];

/// 从基础系统环境构建干净的子进程环境变量列表：剥离密钥和外网代理变量。
pub fn build_scrubbed_env(policy: &SandboxPolicy) -> Vec<(String, String)> {
    let mut env_pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| !SENSITIVE_ENV_KEYS.contains(&key.as_str()))
        .collect();

    // 临时目录隔离到沙箱 scratch_dir 内部，避免污染宿主 /tmp。
    let tmp_dir = policy.scratch_dir.join("tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);
    env_pairs.retain(|(k, _)| k != "TMPDIR" && k != "TMP" && k != "TEMP");
    env_pairs.push(("TMPDIR".to_string(), tmp_dir.to_string_lossy().into_owned()));

    for (k, v) in &policy.extra_env {
        env_pairs.retain(|(existing, _)| existing != k);
        env_pairs.push((k.clone(), v.clone()));
    }
    env_pairs
}

/// 通过两档降级门控调起沙箱或返回明确拒绝。
pub fn run_with_degrade_gate(
    backend: &dyn SandboxBackend,
    degrade: DegradePolicy,
    policy: &SandboxPolicy,
    cwd: &Path,
    program: &str,
    args: &[&str],
) -> Result<CommandOutput, SandboxError> {
    if backend.is_available() {
        return backend.run(policy, cwd, program, args);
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
            let mut cmd = std::process::Command::new(program);
            cmd.args(args).current_dir(cwd).env_clear();
            for (k, v) in build_scrubbed_env(policy) {
                cmd.env(k, v);
            }
            let out = cmd.output()?;
            Ok(CommandOutput {
                exit_code: out.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        }
    }
}
