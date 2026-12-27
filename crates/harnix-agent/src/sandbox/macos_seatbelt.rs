//! macOS Seatbelt 后端实现（ADR 0002 转正，摘录并精简改造自 `openai/codex`）。

#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::sandbox::policy::{
    BackgroundSandboxProcess, CommandOutput, CommandRunOptions, SandboxBackend, SandboxError,
    SandboxPolicy, build_scrubbed_env, spawn_and_wait_cancellable,
};

const MACOS_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

// 摘录自 codex-rs/sandboxing/src/seatbelt_base_policy.sbpl
const SEATBELT_BASE_POLICY: &str = r#"
(version 1)
(deny default)

(allow process-exec)
(allow process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))

(allow file-write-data
  (require-all
    (path "/dev/null")
    (vnode-type CHARACTER-DEVICE)))

(allow sysctl-read
  (sysctl-name "hw.activecpu")
  (sysctl-name "hw.byteorder")
  (sysctl-name "hw.cpufamily")
  (sysctl-name "hw.cputype")
  (sysctl-name "hw.logicalcpu")
  (sysctl-name "hw.logicalcpu_max")
  (sysctl-name "hw.machine")
  (sysctl-name "hw.memsize")
  (sysctl-name "hw.model")
  (sysctl-name "hw.ncpu")
  (sysctl-name "hw.nperflevels")
  (sysctl-name-prefix "hw.optional.arm.")
  (sysctl-name-prefix "hw.optional.armv8_")
  (sysctl-name "hw.pagesize")
  (sysctl-name "hw.pagesize_compat")
  (sysctl-name "hw.physicalcpu")
  (sysctl-name "hw.physicalcpu_max")
  (sysctl-name "kern.argmax")
  (sysctl-name "kern.hostname")
  (sysctl-name "kern.maxfilesperproc")
  (sysctl-name "kern.maxproc")
  (sysctl-name "kern.osproductversion")
  (sysctl-name "kern.osrelease")
  (sysctl-name "kern.ostype")
  (sysctl-name "kern.osversion")
  (sysctl-name "kern.usrstack64")
  (sysctl-name "kern.version")
  (sysctl-name "machdep.cpu.brand_string")
  (sysctl-name-prefix "hw.perflevel")
  (sysctl-name-prefix "kern.proc.pgrp.")
  (sysctl-name-prefix "kern.proc.pid."))

(allow mach-lookup
  (global-name "com.apple.system.opendirectoryd.libinfo"))

(allow ipc-posix-sem)
(allow user-preference-read)
(allow file-read*)
"#;

pub struct MacosSeatbeltBackend;

impl MacosSeatbeltBackend {
    /// 生成 Seatbelt `.sbpl` 策略脚本及 `-D` 参数列表（独立函数便于离线单元测试）。
    pub fn build_profile(
        policy: &SandboxPolicy,
    ) -> Result<(String, Vec<(String, PathBuf)>), SandboxError> {
        if !policy.workspace_root.is_absolute() || !policy.scratch_dir.is_absolute() {
            return Err(SandboxError::PolicyInvalid(
                "workspace_root 和 scratch_dir 必须为绝对路径".to_string(),
            ));
        }

        let ws_canon = normalize_for_seatbelt(&policy.workspace_root);
        let scratch_canon = normalize_for_seatbelt(&policy.scratch_dir);
        let mut params: Vec<(String, PathBuf)> = vec![
            ("WORKSPACE_ROOT".to_string(), ws_canon),
            ("SCRATCH_ROOT".to_string(), scratch_canon),
        ];

        let mut sbpl = String::from(SEATBELT_BASE_POLICY);

        let mut ro_parts = Vec::new();
        for (idx, ro_path) in policy.readonly_subpaths.iter().enumerate() {
            let key = format!("RO_SUBPATH_{idx}");
            let canon = normalize_for_seatbelt(ro_path);
            params.push((key.clone(), canon));
            ro_parts.push(format!("(require-not (literal (param \"{key}\")))"));
            ro_parts.push(format!("(require-not (subpath (param \"{key}\")))"));
        }

        if ro_parts.is_empty() {
            sbpl.push_str("(allow file-write* (subpath (param \"WORKSPACE_ROOT\")))\n");
        } else {
            sbpl.push_str(&format!(
                "(allow file-write* (require-all (subpath (param \"WORKSPACE_ROOT\")) {}))\n",
                ro_parts.join(" ")
            ));
        }
        sbpl.push_str("(allow file-write* (subpath (param \"SCRATCH_ROOT\")))\n");

        sbpl.push_str(
            "(deny file-write-unlink (require-all (literal (param \"WORKSPACE_ROOT\")) (vnode-type DIRECTORY)))\n",
        );
        sbpl.push_str("(deny system-fcntl (fcntl-command 80 110))\n");

        for (idx, deny_path) in policy.deny_read_paths.iter().enumerate() {
            let key = format!("DENY_READ_{idx}");
            let canon = normalize_for_seatbelt(deny_path);
            params.push((key.clone(), canon));
            sbpl.push_str(&format!(
                "(deny file-read* (literal (param \"{key}\")) (subpath (param \"{key}\")))\n"
            ));
        }

        if let Some(port) = policy.proxy_port {
            sbpl.push_str(&format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
            ));
        }

        Ok((sbpl, params))
    }

    /// 为 MCP stdio 子进程构建 Seatbelt 策略：按 `allow_network` 开关出网能力，强制保持 `deny_read_paths`。
    pub fn build_mcp_profile(
        policy: &SandboxPolicy,
        allow_network: bool,
    ) -> Result<(String, Vec<(String, PathBuf)>), SandboxError> {
        let (mut sbpl, params) = Self::build_profile(policy)?;
        if allow_network {
            sbpl.push_str("(allow network-outbound)\n(allow network-inbound)\n");
        }
        Ok((sbpl, params))
    }
}

fn build_seatbelt_command(
    policy: &SandboxPolicy,
    cwd: &Path,
    program: &str,
    args: &[&str],
) -> Result<Command, SandboxError> {
    let (sbpl, params) = MacosSeatbeltBackend::build_profile(policy)?;
    let mut cmd = Command::new(MACOS_SANDBOX_EXEC);
    cmd.arg("-p").arg(&sbpl);
    for (key, value) in &params {
        cmd.arg(format!("-D{key}={}", value.to_string_lossy()));
    }
    cmd.arg("--").arg(program).args(args);
    cmd.current_dir(cwd).env_clear();
    for (k, v) in build_scrubbed_env(policy) {
        cmd.env(k, v);
    }
    Ok(cmd)
}

impl SandboxBackend for MacosSeatbeltBackend {
    fn name(&self) -> &'static str {
        "macos-seatbelt"
    }

    fn is_available(&self) -> bool {
        Path::new(MACOS_SANDBOX_EXEC).is_file()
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
        let mut cmd = build_seatbelt_command(policy, cwd, program, args)?;
        spawn_and_wait_cancellable(&mut cmd, opts)
    }

    fn spawn_background(
        &self,
        policy: &SandboxPolicy,
        cwd: &Path,
        program: &str,
        args: &[&str],
        timeout: std::time::Duration,
        keepalive_dirs: Vec<tempfile::TempDir>,
    ) -> Result<BackgroundSandboxProcess, SandboxError> {
        let mut cmd = build_seatbelt_command(policy, cwd, program, args)?;
        BackgroundSandboxProcess::spawn_with_stdin(
            &mut cmd,
            timeout,
            keepalive_dirs,
            policy.interactive_stdin,
        )
    }
}

fn normalize_for_seatbelt(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = parent.canonicalize()
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_profile_toggles_network_and_keeps_deny_read() {
        let ws = std::env::temp_dir().join("hx_mcp_sb_ws");
        let scratch = std::env::temp_dir().join("hx_mcp_sb_scratch");
        let policy = SandboxPolicy::default_for_workspace(ws, scratch);

        let (no_net_sbpl, no_net_params) =
            MacosSeatbeltBackend::build_mcp_profile(&policy, false).expect("no-net sbpl");
        assert!(!no_net_sbpl.contains("network-outbound"));
        assert!(
            no_net_params
                .iter()
                .any(|(k, _)| k.starts_with("DENY_READ_"))
        );

        let (net_sbpl, _) =
            MacosSeatbeltBackend::build_mcp_profile(&policy, true).expect("net sbpl");
        assert!(net_sbpl.contains("(allow network-outbound)"));
    }
}
