//! 沙箱策略模型、环境变量清洗、两档降级门控与后端抽象（ADR 0002 转正）。

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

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
        if let Ok(home) = std::env::var("HOME") {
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
pub fn is_sensitive_env_key(key: &str) -> bool {
    if SENSITIVE_ENV_EXACT.contains(&key) {
        return true;
    }
    SENSITIVE_ENV_PREFIXES
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

/// 从基础系统环境构建干净的子进程环境变量列表：剥离密钥和外网代理变量。
pub fn build_scrubbed_env(policy: &SandboxPolicy) -> Vec<(String, String)> {
    let mut env_pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| !is_sensitive_env_key(key))
        .collect();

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

/// 通过两档降级门控调起沙箱或返回明确拒绝（ADR 0002 / D65）。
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
