//! Linux Bubblewrap (`bwrap`) 后端实现（ADR 0002 转正，摘录并精简改造自 `openai/codex`）。

#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::Command;

use crate::sandbox::policy::{
    CommandOutput, CommandRunOptions, SandboxBackend, SandboxError, SandboxPolicy,
    build_scrubbed_env, spawn_and_wait_cancellable,
};

const LINUX_BWRAP_BIN: &str = "/usr/bin/bwrap";

const NETNS_UDS_BRIDGE_PY: &str = r#"
import os, socket, subprocess, sys, threading

uds_path = sys.argv[1]
target_cmd = sys.argv[2:]

srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 0))
srv.listen(128)
port = srv.getsockname()[1]

def pipe(src, dst):
    try:
        while True:
            data = src.recv(65536)
            if not data:
                break
            dst.sendall(data)
    except OSError:
        pass
    finally:
        try:
            src.close()
        except OSError:
            pass
        try:
            dst.close()
        except OSError:
            pass

def accept_loop():
    while True:
        try:
            c, _ = srv.accept()
        except OSError:
            break
        u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            u.connect(uds_path)
        except OSError:
            c.close()
            u.close()
            continue
        threading.Thread(target=pipe, args=(c, u), daemon=True).start()
        threading.Thread(target=pipe, args=(u, c), daemon=True).start()

threading.Thread(target=accept_loop, daemon=True).start()
os.environ["HARNIX_PROXY_URL"] = f"http://127.0.0.1:{port}"
cargo_home = os.environ.get("CARGO_HOME")
if cargo_home:
    os.makedirs(cargo_home, exist_ok=True)
    with open(os.path.join(cargo_home, "config.toml"), "w", encoding="utf-8") as fh:
        fh.write(f'[source.crates-io]\nreplace-with = "harnix-proxy"\n\n[source.harnix-proxy]\nregistry = "sparse+http://127.0.0.1:{port}/index/"\n')
sys.exit(subprocess.call(target_cmd))
"#;

pub struct LinuxBwrapBackend;

impl SandboxBackend for LinuxBwrapBackend {
    fn name(&self) -> &'static str {
        "linux-bwrap"
    }

    fn is_available(&self) -> bool {
        if !Path::new(LINUX_BWRAP_BIN).is_file() {
            return false;
        }
        Command::new(LINUX_BWRAP_BIN)
            .args([
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--unshare-net",
                "--",
                "/bin/true",
            ])
            .status()
            .is_ok_and(|s| s.success())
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
        if !policy.workspace_root.is_absolute() || !policy.scratch_dir.is_absolute() {
            return Err(SandboxError::PolicyInvalid(
                "workspace_root 和 scratch_dir 必须为绝对路径".to_string(),
            ));
        }

        let mut bwrap_args: Vec<String> = vec![
            "--new-session".to_string(),
            "--die-with-parent".to_string(),
            "--ro-bind".to_string(),
            "/".to_string(),
            "/".to_string(),
            "--dev".to_string(),
            "/dev".to_string(),
            "--proc".to_string(),
            "/proc".to_string(),
            "--tmpfs".to_string(),
            "/tmp".to_string(),
            "--bind".to_string(),
            policy.workspace_root.to_string_lossy().into_owned(),
            policy.workspace_root.to_string_lossy().into_owned(),
            "--bind".to_string(),
            policy.scratch_dir.to_string_lossy().into_owned(),
            policy.scratch_dir.to_string_lossy().into_owned(),
        ];

        for ro in &policy.readonly_subpaths {
            if ro.exists() {
                let s = ro.to_string_lossy().into_owned();
                bwrap_args.push("--ro-bind".to_string());
                bwrap_args.push(s.clone());
                bwrap_args.push(s);
            }
        }

        for deny in &policy.deny_read_paths {
            if deny.is_dir() {
                bwrap_args.push("--tmpfs".to_string());
                bwrap_args.push(deny.to_string_lossy().into_owned());
            } else if deny.exists() {
                bwrap_args.push("--ro-bind".to_string());
                bwrap_args.push("/dev/null".to_string());
                bwrap_args.push(deny.to_string_lossy().into_owned());
            }
        }

        if let Some(uds_path) = &policy.proxy_uds
            && let Some(uds_parent) = uds_path.parent()
        {
            let parent_str = uds_parent.to_string_lossy().into_owned();
            bwrap_args.push("--bind".to_string());
            bwrap_args.push(parent_str.clone());
            bwrap_args.push(parent_str);
        }

        bwrap_args.extend([
            "--unshare-user".to_string(),
            "--unshare-pid".to_string(),
            "--unshare-ipc".to_string(),
            "--unshare-net".to_string(),
            "--chdir".to_string(),
            cwd.to_string_lossy().into_owned(),
            "--cap-drop".to_string(),
            "ALL".to_string(),
            "--".to_string(),
        ]);

        if let Some(uds_path) = &policy.proxy_uds {
            bwrap_args.push("python3".to_string());
            bwrap_args.push("-c".to_string());
            bwrap_args.push(NETNS_UDS_BRIDGE_PY.to_string());
            bwrap_args.push(uds_path.to_string_lossy().into_owned());
        }
        bwrap_args.push(program.to_string());
        for a in args {
            bwrap_args.push((*a).to_string());
        }

        let mut cmd = Command::new(LINUX_BWRAP_BIN);
        cmd.args(&bwrap_args).env_clear();
        for (k, v) in build_scrubbed_env(policy) {
            cmd.env(k, v);
        }

        spawn_and_wait_cancellable(&mut cmd, opts)
    }
}
