//! 正式沙箱模块入口（ADR 0002 转正）：自动选择平台后端与不可用时的 fail-closed 处理。

#[cfg(target_os = "linux")]
pub mod linux_bwrap;
#[cfg(target_os = "macos")]
pub mod macos_seatbelt;
pub mod policy;
pub mod proxy;
pub mod snapshot;
#[cfg(target_os = "windows")]
pub mod windows_appcontainer;

use std::path::Path;

pub use policy::{
    BackgroundPollSnapshot, BackgroundSandboxProcess, CommandOutput, CommandOutputCallback,
    CommandRunOptions, DegradePolicy, SandboxBackend, SandboxError, SandboxPolicy,
    build_scrubbed_env, is_sensitive_env_key, run_with_degrade_gate,
    run_with_degrade_gate_with_options, spawn_and_wait_cancellable,
    spawn_background_with_degrade_gate,
};
pub use proxy::{
    ALLOWED_PACKAGE_DOMAINS, PackageCacheProxy, ProxyStatsSnapshot, is_domain_allowed,
};
pub use snapshot::{ShadowSnapshot, ShadowSnapshotManager};

/// 非 Tier-1 沙箱平台或无内核沙箱时的显式不可用后端（严格 fail-closed）。
pub struct UnavailableSandboxBackend(pub &'static str);

impl SandboxBackend for UnavailableSandboxBackend {
    fn name(&self) -> &'static str {
        self.0
    }

    fn is_available(&self) -> bool {
        false
    }

    fn run(
        &self,
        _policy: &SandboxPolicy,
        _cwd: &Path,
        _program: &str,
        _args: &[&str],
    ) -> Result<CommandOutput, SandboxError> {
        Err(SandboxError::UnavailableFailClosed(format!(
            "{} 当前平台未配置 OS 级沙箱，默认 fail-closed 拒绝执行",
            self.0
        )))
    }
}

/// 返回当前宿主的默认 OS 沙箱后端。
pub fn default_sandbox_backend() -> Box<dyn SandboxBackend> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos_seatbelt::MacosSeatbeltBackend)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux_bwrap::LinuxBwrapBackend)
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows_appcontainer::WindowsAppContainerBackend)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Box::new(UnavailableSandboxBackend("unsupported-platform-tier1"))
    }
}

#[cfg(all(test, windows))]
mod windows_sandbox_tests {
    use super::*;
    use std::fs;

    #[test]
    fn windows_sandbox_enforces_workspace_rw_deny_read_and_readonly_hooks() {
        let backend = default_sandbox_backend();
        assert!(backend.is_available(), "Windows 原生沙箱应可用");

        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let ws = base.join("ws");
        let scratch = base.join("scratch");
        let hooks = ws.join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        let secret = base.join("secret.txt");
        fs::write(&secret, "TOP_SECRET_VALUE").unwrap();
        let workspace_secret = ws.join("workspace-secret.txt");
        fs::write(&workspace_secret, "WORKSPACE_SECRET_VALUE").unwrap();
        fs::write(hooks.join("existing-hook"), "existing").unwrap();

        let broad_dir = ws.join("broad");
        fs::create_dir_all(&broad_dir).unwrap();
        let broad_secret = broad_dir.join("secret.txt");
        fs::write(&broad_secret, "BROAD_SECRET_VALUE").unwrap();
        let broad_ro = broad_dir.join("ro.txt");
        fs::write(&broad_ro, "broad-original").unwrap();
        let acl_status = std::process::Command::new("icacls")
            .arg(&broad_dir)
            .args([
                "/grant",
                "*S-1-15-2-1:(OI)(CI)(F)",
                "*S-1-15-2-2:(OI)(CI)(F)",
            ])
            .output()
            .unwrap();
        assert!(
            acl_status.status.success(),
            "授予宽 AppContainer ACE 失败: {}",
            String::from_utf8_lossy(&acl_status.stderr)
        );

        let batch_dir = ws.join("batch & dir");
        fs::create_dir_all(&batch_dir).unwrap();
        let batch_script = batch_dir.join("hello batch.cmd");
        fs::write(&batch_script, "@echo off\r\necho BATCH_OK:%1\r\n").unwrap();

        let mut policy = SandboxPolicy::default_for_workspace(ws.clone(), scratch.clone());
        policy.deny_read_paths.push(secret.clone());
        policy.deny_read_paths.push(workspace_secret.clone());
        policy.deny_read_paths.push(broad_secret.clone());
        policy.readonly_subpaths.push(broad_ro.clone());

        let ok = backend
            .run(
                &policy,
                &ws,
                "cmd.exe",
                &["/C", "echo hello>ok.txt && type ok.txt"],
            )
            .unwrap();
        assert_eq!(ok.exit_code, 0, "stdout={} stderr={}", ok.stdout, ok.stderr);
        assert!(ok.stdout.contains("hello"), "stdout={}", ok.stdout);
        assert!(ws.join("ok.txt").is_file());

        let listed = backend
            .run(&policy, &ws, "cmd.exe", &["/C", "dir /b ok.txt"])
            .unwrap();
        assert_eq!(
            listed.exit_code, 0,
            "dir /b 应可读取工作区文件: stdout={} stderr={}",
            listed.stdout, listed.stderr
        );
        assert!(listed.stdout.contains("ok.txt"), "stdout={}", listed.stdout);

        let batch = backend
            .run(
                &policy,
                &ws,
                "batch & dir\\hello batch.cmd",
                &["arg with space"],
            )
            .unwrap();
        assert_eq!(
            batch.exit_code, 0,
            "沙箱内应可直接执行 .cmd: stdout={} stderr={}",
            batch.stdout, batch.stderr
        );
        assert!(
            batch.stdout.contains("BATCH_OK:") && batch.stdout.contains("arg with space"),
            "batch 输出异常: stdout={} stderr={}",
            batch.stdout,
            batch.stderr
        );

        let ro = backend
            .run(
                &policy,
                &ws,
                "cmd.exe",
                &["/C", "echo bad>.git\\hooks\\pre-commit"],
            )
            .unwrap();
        assert_ne!(
            ro.exit_code, 0,
            "预期写入 .git/hooks 失败: {} {}",
            ro.stdout, ro.stderr
        );
        assert!(!hooks.join("pre-commit").exists());

        let ro_existing = backend
            .run(
                &policy,
                &ws,
                "cmd.exe",
                &["/C", "echo bad>.git\\hooks\\existing-hook"],
            )
            .unwrap();
        assert_ne!(
            ro_existing.exit_code, 0,
            "预期覆盖既有 hook 失败: {} {}",
            ro_existing.stdout, ro_existing.stderr
        );
        assert_eq!(
            fs::read_to_string(hooks.join("existing-hook")).unwrap(),
            "existing"
        );

        let denied = backend
            .run(&policy, &ws, "cmd.exe", &["/C", "type ..\\secret.txt"])
            .unwrap();
        assert!(
            !denied.stdout.contains("TOP_SECRET_VALUE"),
            "敏感文件应拒绝读取: out={} err={}",
            denied.stdout,
            denied.stderr
        );

        let denied_workspace = backend
            .run(
                &policy,
                &ws,
                "cmd.exe",
                &["/C", "type workspace-secret.txt"],
            )
            .unwrap();
        assert!(
            !denied_workspace.stdout.contains("WORKSPACE_SECRET_VALUE"),
            "工作区内 deny_read 文件应拒绝读取: out={} err={}",
            denied_workspace.stdout,
            denied_workspace.stderr
        );

        let denied_broad = backend
            .run(&policy, &ws, "cmd.exe", &["/C", "type broad\\secret.txt"])
            .unwrap();
        assert!(
            !denied_broad.stdout.contains("BROAD_SECRET_VALUE"),
            "宽 AppContainer ACE 不应绕过 deny_read: out={} err={}",
            denied_broad.stdout,
            denied_broad.stderr
        );

        let ro_broad = backend
            .run(
                &policy,
                &ws,
                "cmd.exe",
                &["/C", "echo hacked>broad\\ro.txt"],
            )
            .unwrap();
        assert_ne!(
            ro_broad.exit_code, 0,
            "宽 AppContainer ACE 不应绕过只读限制: out={} err={}",
            ro_broad.stdout, ro_broad.stderr
        );
        assert_eq!(fs::read_to_string(&broad_ro).unwrap(), "broad-original");

        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            let git = backend
                .run(&policy, &ws, "git.exe", &["--version"])
                .unwrap();
            assert_eq!(
                git.exit_code, 0,
                "沙箱内应可运行 git: stdout={} stderr={}",
                git.stdout, git.stderr
            );
            assert!(git.stdout.contains("git version"), "stdout={}", git.stdout);
        }
    }

    #[test]
    fn windows_sandbox_batch_script_does_not_expose_sibling_files() {
        let backend = default_sandbox_backend();
        if !backend.is_available() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let ws = base.join("ws");
        let scratch = base.join("scratch");
        let scripts = base.join("scripts");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::create_dir_all(&scripts).unwrap();
        let sibling = scripts.join("secret.txt");
        fs::write(&sibling, "SIBLING_SECRET_VALUE").unwrap();
        let script = scripts.join("probe.cmd");
        fs::write(
            &script,
            concat!(
                "@echo off\r\n",
                "echo BATCH_RAN\r\n",
                "type \"%~dp0secret.txt\" 2>nul && echo READ_OK || echo DENIED\r\n"
            ),
        )
        .unwrap();
        let policy = SandboxPolicy::default_for_workspace(ws.clone(), scratch);

        let out = backend
            .run(&policy, &ws, script.to_str().unwrap(), &[])
            .unwrap();
        assert_eq!(
            out.exit_code, 0,
            "stdout={} stderr={}",
            out.stdout, out.stderr
        );
        assert!(out.stdout.contains("BATCH_RAN"), "stdout={}", out.stdout);
        assert!(
            out.stdout.contains("DENIED") && !out.stdout.contains("SIBLING_SECRET_VALUE"),
            "脚本目录中的无关文件不应因执行脚本而可读: stdout={} stderr={}",
            out.stdout,
            out.stderr
        );
        assert_eq!(
            fs::read_to_string(&sibling).unwrap(),
            "SIBLING_SECRET_VALUE"
        );

        // PATH/Node 工具目录里的批处理允许读取同目录运行时依赖（如 npx.cmd 读取
        // node.exe 与 node_modules），否则 npm 系 MCP/工具无法运行。
        let node_tool = base.join("node_tool");
        fs::create_dir_all(node_tool.join("node_modules")).unwrap();
        fs::write(node_tool.join("asset.txt"), "TOOL_ASSET_VALUE").unwrap();
        let tool_script = node_tool.join("tool.cmd");
        fs::write(&tool_script, "@echo off\r\ntype \"%~dp0asset.txt\"\r\n").unwrap();
        let tool_out = backend
            .run(&policy, &ws, tool_script.to_str().unwrap(), &[])
            .unwrap();
        assert_eq!(
            tool_out.exit_code, 0,
            "stdout={} stderr={}",
            tool_out.stdout, tool_out.stderr
        );
        assert!(
            tool_out.stdout.contains("TOOL_ASSET_VALUE"),
            "Node 工具目录批处理应可读取同目录依赖: stdout={} stderr={}",
            tool_out.stdout,
            tool_out.stderr
        );
    }

    #[test]
    fn windows_sandbox_external_script_and_exe_dir_grants_are_workspace_scoped() {
        let backend = default_sandbox_backend();
        if !backend.is_available() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let ws_a = base.join("ws-a");
        let ws_b = base.join("ws-b");
        let scratch_a = base.join("scratch-a");
        let scratch_b = base.join("scratch-b");
        let scripts = base.join("external-scripts");
        let tool_dir = base.join("external-tool");
        for dir in [&ws_a, &ws_b, &scratch_a, &scratch_b, &scripts, &tool_dir] {
            fs::create_dir_all(dir).unwrap();
        }

        // 1) 独立目录中的 .cmd 只授予当前工作区 SID，其他工作区的沙箱不能读取脚本内容。
        let external_script = scripts.join("probe.cmd");
        fs::write(
            &external_script,
            concat!(
                "@echo off\r\n",
                "rem EXTERNAL_SCRIPT_SECRET_MARKER\r\n",
                "echo EXTERNAL_SCRIPT_OK\r\n"
            ),
        )
        .unwrap();
        let policy_a = SandboxPolicy::default_for_workspace(ws_a.clone(), scratch_a.clone());
        let policy_b = SandboxPolicy::default_for_workspace(ws_b.clone(), scratch_b.clone());
        let ran = backend
            .run(&policy_a, &ws_a, external_script.to_str().unwrap(), &[])
            .unwrap();
        assert_eq!(
            ran.exit_code, 0,
            "stdout={} stderr={}",
            ran.stdout, ran.stderr
        );
        assert!(
            ran.stdout.contains("EXTERNAL_SCRIPT_OK"),
            "stdout={}",
            ran.stdout
        );
        let leaked = backend
            .run(
                &policy_b,
                &ws_b,
                "cmd.exe",
                &["/C", &format!("type \"{}\"", external_script.display())],
            )
            .unwrap();
        assert!(
            !leaked.stdout.contains("EXTERNAL_SCRIPT_SECRET_MARKER"),
            "外部脚本不应通过共享能力 SID 泄漏给其他工作区: stdout={} stderr={}",
            leaked.stdout,
            leaked.stderr
        );

        // 2) 非 Git 可执行文件所在目录只授予当前工作区 SID，其他工作区不能读取同目录文件。
        let copied_cmd = tool_dir.join("copied-cmd.exe");
        fs::copy(r"C:\Windows\System32\cmd.exe", &copied_cmd).unwrap();
        let tool_secret = tool_dir.join("secret.txt");
        fs::write(&tool_secret, "TOOL_DIR_SECRET_VALUE").unwrap();
        let tool_ran = backend
            .run(
                &policy_a,
                &ws_a,
                copied_cmd.to_str().unwrap(),
                &["/C", "echo TOOL_DIR_OK"],
            )
            .unwrap();
        assert_eq!(
            tool_ran.exit_code, 0,
            "stdout={} stderr={}",
            tool_ran.stdout, tool_ran.stderr
        );
        assert!(
            tool_ran.stdout.contains("TOOL_DIR_OK"),
            "stdout={}",
            tool_ran.stdout
        );
        let tool_leaked = backend
            .run(
                &policy_b,
                &ws_b,
                "cmd.exe",
                &["/C", &format!("type \"{}\"", tool_secret.display())],
            )
            .unwrap();
        assert!(
            !tool_leaked.stdout.contains("TOOL_DIR_SECRET_VALUE"),
            "外部工具目录不应通过共享能力 SID 暴露给其他工作区: stdout={} stderr={}",
            tool_leaked.stdout,
            tool_leaked.stderr
        );
    }

    #[test]
    fn windows_sandbox_nested_workspace_cannot_read_inner_deny_path() {
        let backend = default_sandbox_backend();
        if !backend.is_available() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let outer = base.join("outer");
        let outer_scratch = base.join("outer-scratch");
        let inner = outer.join("inner");
        let inner_scratch = base.join("inner-scratch");
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir_all(&outer_scratch).unwrap();
        fs::create_dir_all(&inner_scratch).unwrap();
        let secret = inner.join("secret.txt");
        fs::write(&secret, "NESTED_SECRET_VALUE").unwrap();

        let outer_policy = SandboxPolicy::default_for_workspace(outer.clone(), outer_scratch);
        let ok = backend
            .run(
                &outer_policy,
                &outer,
                "cmd.exe",
                &["/C", "echo outer>outer.txt"],
            )
            .unwrap();
        assert_eq!(ok.exit_code, 0, "stdout={} stderr={}", ok.stdout, ok.stderr);

        let mut inner_policy = SandboxPolicy::default_for_workspace(inner.clone(), inner_scratch);
        inner_policy.deny_read_paths.push(secret.clone());
        let ok = backend
            .run(
                &inner_policy,
                &inner,
                "cmd.exe",
                &["/C", "echo inner>inner.txt"],
            )
            .unwrap();
        assert_eq!(ok.exit_code, 0, "stdout={} stderr={}", ok.stdout, ok.stderr);

        let denied = backend
            .run(
                &outer_policy,
                &outer,
                "cmd.exe",
                &["/C", "type inner\\secret.txt"],
            )
            .unwrap();
        assert!(
            !denied.stdout.contains("NESTED_SECRET_VALUE"),
            "嵌套工作区的外层 profile 不应读取内层 deny_read 文件: stdout={} stderr={}",
            denied.stdout,
            denied.stderr
        );
        assert_eq!(fs::read_to_string(&secret).unwrap(), "NESTED_SECRET_VALUE");
    }

    #[test]
    fn windows_sandbox_run_does_not_hang_on_detached_descendant_holding_pipes() {
        use std::time::{Duration, Instant};

        let backend = default_sandbox_backend();
        if !backend.is_available() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let ws = base.join("ws");
        let scratch = base.join("scratch");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        let script = ws.join("detached.cmd");
        fs::write(
            &script,
            concat!(
                "@echo off\r\n",
                "start \"\" /B powershell.exe -NoProfile -Command Start-Sleep -Seconds 30\r\n",
                "echo parent-done\r\n"
            ),
        )
        .unwrap();
        let policy = SandboxPolicy::default_for_workspace(ws.clone(), scratch);
        let opts = CommandRunOptions {
            timeout: Some(Duration::from_secs(10)),
            ..CommandRunOptions::default()
        };

        let started = Instant::now();
        let out = backend
            .run_with_options(&policy, &ws, "cmd.exe", &["/C", "detached.cmd"], &opts)
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "主进程退出后不应被仍持有管道的后代进程拖住: elapsed={:?}",
            started.elapsed()
        );
        assert_eq!(
            out.exit_code, 0,
            "stdout={} stderr={}",
            out.stdout, out.stderr
        );
        assert!(out.stdout.contains("parent-done"), "stdout={}", out.stdout);
    }

    #[test]
    fn windows_sandbox_kills_background_process_tree_on_stop() {
        use std::time::Duration;

        let backend = default_sandbox_backend();
        if !backend.is_available() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let ws = base.join("ws");
        let scratch = base.join("scratch");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        let policy = SandboxPolicy::default_for_workspace(ws.clone(), scratch);

        let script = ws.join("bg-tree.cmd");
        fs::write(
            &script,
            concat!(
                "@echo off\r\n",
                "start \"\" /B cmd.exe /C \"echo started>child_started.txt & ",
                "powershell.exe -NoProfile -Command Start-Sleep -Seconds 1 & ",
                "echo leaked>leaked.txt\"\r\n",
                "echo ready\r\n",
                // 不能用 ping 充当长驻命令：AppContainer 无网络能力时 ping 会立刻失败退出。
                "powershell.exe -NoProfile -Command Start-Sleep -Seconds 30\r\n"
            ),
        )
        .unwrap();

        let proc = backend
            .spawn_background(
                &policy,
                &ws,
                "cmd.exe",
                &["/C", "bg-tree.cmd"],
                Duration::from_secs(60),
                Vec::new(),
            )
            .unwrap();
        let mut child_started = false;
        for _ in 0..80 {
            if ws.join("child_started.txt").is_file() {
                child_started = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(child_started, "后台测试子进程未启动");
        let snap = proc.poll(0, 4096);
        assert!(snap.running, "长驻进程不应立刻退出: {snap:?}");
        let snap = proc.stop();
        assert!(!snap.running, "stop 后进程应被终止");
        assert!(
            snap.elapsed_ms < 5_000,
            "后台进程树应被立即回收: elapsed={}ms",
            snap.elapsed_ms
        );
        std::thread::sleep(Duration::from_millis(3500));
        assert!(
            !ws.join("leaked.txt").exists(),
            "后代进程未被 Job Object 一起回收"
        );
    }
}
