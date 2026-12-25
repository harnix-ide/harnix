//! Windows 原生沙箱后端：AppContainer 文件系统隔离 + Job Object 进程树回收。

#![cfg(target_os = "windows")]

use std::path::Path;
use std::time::Duration;

use crate::sandbox::policy::{
    BackgroundSandboxProcess, CommandOutput, CommandRunOptions, SandboxBackend, SandboxChild,
    SandboxError, SandboxPolicy, build_scrubbed_env, wait_sandbox_child,
};

pub struct WindowsAppContainerBackend;

fn spawn_win_child(
    policy: &SandboxPolicy,
    cwd: &Path,
    program: &str,
    args: &[&str],
) -> Result<harnix_win_sandbox::WinChild, SandboxError> {
    if !policy.workspace_root.is_absolute() || !policy.scratch_dir.is_absolute() {
        return Err(SandboxError::PolicyInvalid(
            "workspace_root 和 scratch_dir 必须为绝对路径".to_string(),
        ));
    }
    let env = build_scrubbed_env(policy);
    harnix_win_sandbox::spawn(
        &policy.workspace_root,
        &policy.scratch_dir,
        &policy.readonly_subpaths,
        &policy.shared_read_paths,
        &policy.workspace_shared_read_paths,
        &policy.deny_read_paths,
        cwd,
        program,
        args,
        &env,
    )
    .map_err(|msg| SandboxError::Io(std::io::Error::other(msg)))
}

impl SandboxBackend for WindowsAppContainerBackend {
    fn name(&self) -> &'static str {
        "windows-appcontainer"
    }

    fn is_available(&self) -> bool {
        harnix_win_sandbox::is_available()
    }

    fn run(
        &self,
        policy: &SandboxPolicy,
        cwd: &Path,
        program: &str,
        args: &[&str],
    ) -> Result<CommandOutput, SandboxError> {
        self.run_with_options(policy, cwd, program, args, &CommandRunOptions::default())
    }

    fn run_with_options(
        &self,
        policy: &SandboxPolicy,
        cwd: &Path,
        program: &str,
        args: &[&str],
        opts: &CommandRunOptions,
    ) -> Result<CommandOutput, SandboxError> {
        let child = spawn_win_child(policy, cwd, program, args)?;
        wait_sandbox_child(SandboxChild::Win(child), opts)
    }

    fn spawn_background(
        &self,
        policy: &SandboxPolicy,
        cwd: &Path,
        program: &str,
        args: &[&str],
        timeout: Duration,
        keepalive_dirs: Vec<tempfile::TempDir>,
    ) -> Result<BackgroundSandboxProcess, SandboxError> {
        let child = spawn_win_child(policy, cwd, program, args)?;
        BackgroundSandboxProcess::from_child(SandboxChild::Win(child), timeout, keepalive_dirs)
    }
}
