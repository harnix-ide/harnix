//! Linux Bubblewrap (`bwrap`) 后端实现（ADR 0002 转正，摘录并精简改造自 `openai/codex`）。

#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::Command;

use crate::sandbox::policy::{
    BackgroundSandboxProcess, CommandOutput, CommandRunOptions, SandboxBackend, SandboxError,
    SandboxPolicy, build_scrubbed_env, spawn_and_wait_cancellable,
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

fn build_bwrap_command(
    policy: &SandboxPolicy,
    cwd: &Path,
    program: &str,
    args: &[&str],
) -> Result<Command, SandboxError> {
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
    Ok(cmd)
}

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
        let mut cmd = build_bwrap_command(policy, cwd, program, args)?;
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
        let mut cmd = build_bwrap_command(policy, cwd, program, args)?;
        BackgroundSandboxProcess::spawn_with_stdin(
            &mut cmd,
            timeout,
            keepalive_dirs,
            policy.interactive_stdin,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    #[test]
    fn bwrap_enforces_workspace_rw_deny_read_offline_and_kills_descendants() {
        let backend = LinuxBwrapBackend;
        if !backend.is_available() {
            println!("跳过真实 Linux bwrap 测试，当前环境不可用");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let base = fs::canonicalize(temp.path()).unwrap_or_else(|_| temp.path().to_path_buf());
        let ws = base.join("ws");
        let scratch = base.join("scratch");
        let hooks = ws.join(".git/hooks");
        let secret = base.join("secret.txt");
        fs::create_dir_all(&hooks).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::write(&secret, "TOP_SECRET_VALUE").unwrap();

        let mut policy = SandboxPolicy::default_for_workspace(ws.clone(), scratch);
        policy.deny_read_paths.push(secret.clone());

        // 1. 工作区内可写
        let ok = backend
            .run(
                &policy,
                &ws,
                "sh",
                &["-c", "echo hello > ok.txt && cat ok.txt"],
            )
            .expect("workspace write");
        assert_eq!(ok.exit_code, 0, "stderr={}", ok.stderr);
        assert!(ok.stdout.contains("hello"));

        // 2. 只读子路径不可写
        let ro = backend
            .run(
                &policy,
                &ws,
                "sh",
                &["-c", "echo bad > .git/hooks/pre-commit"],
            )
            .expect("readonly check");
        assert_ne!(ro.exit_code, 0, "预期写入 .git/hooks 失败");

        // 3. deny_read_paths 敏感文件被 /dev/null 掩蔽
        let masked = backend
            .run(&policy, &ws, "cat", &[secret.to_str().expect("utf8 path")])
            .expect("deny read check");
        assert!(
            !masked.stdout.contains("TOP_SECRET_VALUE"),
            "敏感文件不应被读出: {}",
            masked.stdout
        );

        // 4. --unshare-net 阻断外网（仅回环接口或无法建立外连）
        let net = backend
            .run(
                &policy,
                &ws,
                "python3",
                &[
                    "-c",
                    "import socket,sys; s=socket.socket(); s.settimeout(1.0)\ntry:\n s.connect(('1.1.1.1', 443)); sys.exit(1)\nexcept OSError:\n sys.exit(0)",
                ],
            )
            .expect("unshare net check");
        assert_eq!(net.exit_code, 0, "外网连接应被阻断: stderr={}", net.stderr);

        // 5. 超时终止并清理后代进程树，不挂死管道
        let t0 = Instant::now();
        let timed = backend
            .run_with_options(
                &policy,
                &ws,
                "sh",
                &["-c", "echo bwrap_started; sleep 30 & wait"],
                &CommandRunOptions {
                    timeout: Some(Duration::from_millis(250)),
                    cancel_flag: None,
                    on_output: None,
                },
            )
            .expect("bwrap timeout");
        assert!(timed.timed_out);
        assert!(
            timed.stdout.contains("bwrap_started"),
            "stdout={}",
            timed.stdout
        );
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "bwrap 超时命令挂起 {:?}",
            t0.elapsed()
        );

        // 6. 后台长驻进程启动、增量轮询与停止清理
        let bg = backend
            .spawn_background(
                &policy,
                &ws,
                "sh",
                &["-c", "echo bg_ready; sleep 30"],
                Duration::from_secs(10),
                Vec::new(),
            )
            .expect("bwrap spawn background");
        let p1 = bg.poll(1500, 4096);
        assert!(p1.running, "background process should stay running");
        assert!(
            p1.output_delta.contains("bg_ready"),
            "delta={}",
            p1.output_delta
        );
        let stopped = bg.stop();
        assert!(!stopped.running);
    }
}
