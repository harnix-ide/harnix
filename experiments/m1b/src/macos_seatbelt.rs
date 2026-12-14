//! macOS Seatbelt 后端实现。
//!
//! 摘录并精简改造自 `openai/codex`（commit `179e18d246cca3aa83927f0d91f0a4437204ebb6`）：
//! - `codex-rs/sandboxing/src/seatbelt_base_policy.sbpl`
//! - `codex-rs/sandboxing/src/seatbelt_network_policy.sbpl`
//! - `codex-rs/sandboxing/src/seatbelt.rs`

#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::policy::{
    CommandOutput, SandboxBackend, SandboxError, SandboxPolicy, build_scrubbed_env,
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

        // 工作区与 scratch 可写，但排除只读保护子路径（如 .git/hooks、.git/config）。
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

        // 防止通过重命名父目录绕过路径规则（来自 codex seatbelt.rs）。
        sbpl.push_str(
            "(deny file-write-unlink (require-all (literal (param \"WORKSPACE_ROOT\")) (vnode-type DIRECTORY)))\n",
        );
        sbpl.push_str("(deny system-fcntl (fcntl-command 80 110))\n");

        // 读拒绝路径（~/.ssh、凭据哨兵等），放在 allow file-read* 之后由更具体规则覆盖。
        for (idx, deny_path) in policy.deny_read_paths.iter().enumerate() {
            let key = format!("DENY_READ_{idx}");
            let canon = normalize_for_seatbelt(deny_path);
            params.push((key.clone(), canon));
            sbpl.push_str(&format!(
                "(deny file-read* (literal (param \"{key}\")) (subpath (param \"{key}\")))\n"
            ));
        }

        // 网络默认拒绝；仅允许访问本地回环上跑着的策略缓存代理端口。
        if let Some(port) = policy.proxy_port {
            sbpl.push_str(&format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
            ));
        }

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

        let out = cmd.output()?;
        Ok(CommandOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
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
