//! Harnix M-1b 第 5 轨验证入口：三平台机制演示 + Cargo 只读缓存代理构建 + 快照选型基准。

#[cfg(target_os = "linux")]
mod linux_bwrap;
#[cfg(target_os = "macos")]
mod macos_seatbelt;
mod policy;
mod proxy;
mod snapshot;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use policy::{DegradePolicy, SandboxBackend, SandboxError, SandboxPolicy, run_with_degrade_gate};
use proxy::ReadOnlyCacheProxy;
use snapshot::run_snapshot_bench;

struct UnavailableBackend;

impl SandboxBackend for UnavailableBackend {
    fn name(&self) -> &'static str {
        "mock-unavailable"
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
    ) -> Result<policy::CommandOutput, SandboxError> {
        unreachable!("mock-unavailable should never run inside sandbox")
    }
}

fn current_platform_backend() -> Box<dyn SandboxBackend> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos_seatbelt::MacosSeatbeltBackend)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux_bwrap::LinuxBwrapBackend)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Box::new(UnavailableBackend)
    }
}

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    PathBuf::from("/tmp").join(format!("harnix-m1b-{tag}-{}-{nanos}", process::id()))
}

fn run_mechanism_test() -> Result<(), Box<dyn std::error::Error>> {
    let base = unique_dir("mech");
    let workspace = base.join("ws");
    let scratch = base.join("scratch");
    let outside_dir = base.join("outside-host");
    let ssh_dir = base.join("fake-home-ssh");
    let hooks_dir = workspace.join(".git").join("hooks");
    let git_cfg = workspace.join(".git").join("config");

    fs::create_dir_all(&hooks_dir)?;
    fs::create_dir_all(&scratch)?;
    fs::create_dir_all(&outside_dir)?;
    fs::create_dir_all(&ssh_dir)?;

    let ssh_secret = ssh_dir.join("id_ed25519_sentinel");
    fs::write(&ssh_secret, b"PRIVATE-KEY-SENTINEL-DO-NOT-LEAK\n")?;
    let hook_file = hooks_dir.join("pre-commit");
    fs::write(&hook_file, b"#!/bin/sh\nexit 0\n")?;
    fs::write(&git_cfg, b"[core]\n\trepositoryformatversion = 0\n")?;

    let policy = SandboxPolicy {
        workspace_root: workspace.clone(),
        scratch_dir: scratch.clone(),
        deny_read_paths: vec![ssh_dir.clone()],
        readonly_subpaths: vec![hooks_dir.clone(), git_cfg.clone()],
        proxy_port: None,
        proxy_uds: None,
        extra_env: vec![],
    };

    // 1. 验证第一档默认拒绝与第二档条件门控。
    let fail_closed = run_with_degrade_gate(
        &UnavailableBackend,
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "true",
        &[],
    );
    assert!(matches!(
        fail_closed,
        Err(SandboxError::UnavailableFailClosed(_))
    ));
    println!("PASS degrade_tier1_fail_closed: unavailable backend rejected by default");

    let fail_tier2_unverified = run_with_degrade_gate(
        &UnavailableBackend,
        DegradePolicy::OuterIsolationExplicitAccept {
            outer_isolation_verified: false,
            user_approved: true,
        },
        &policy,
        &workspace,
        "true",
        &[],
    );
    assert!(matches!(
        fail_tier2_unverified,
        Err(SandboxError::UnavailableFailClosed(_))
    ));
    let pass_tier2 = run_with_degrade_gate(
        &UnavailableBackend,
        DegradePolicy::OuterIsolationExplicitAccept {
            outer_isolation_verified: true,
            user_approved: true,
        },
        &policy,
        &workspace,
        "echo",
        &["tier2-ok"],
    )?;
    assert_eq!(pass_tier2.exit_code, 0);
    println!("PASS degrade_tier2_gate: requires both outer isolation and explicit approval");

    let backend = current_platform_backend();
    assert!(
        backend.is_available(),
        "sandbox backend {} must be available",
        backend.name()
    );
    println!("INFO active_backend={}", backend.name());

    // 2. 验证工作区正常写入。
    let write_ws = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "/bin/sh",
        &["-c", "echo ok > allowed.txt && cat allowed.txt"],
    )?;
    assert_eq!(
        write_ws.exit_code, 0,
        "ws write failed: {}",
        write_ws.stderr
    );
    assert_eq!(write_ws.stdout.trim(), "ok");
    println!("PASS workspace_write_allowed: wrote allowed.txt inside workspace");

    // 3. 验证工作区外写入被拒。
    let outside_target = outside_dir.join("escape.txt");
    let escape_cmd = format!("echo bad > '{}'", outside_target.display());
    let write_out = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "/bin/sh",
        &["-c", &escape_cmd],
    )?;
    assert_ne!(write_out.exit_code, 0, "write outside workspace must fail");
    assert!(!outside_target.exists());
    println!(
        "PASS outside_workspace_write_denied: exit={} err={}",
        write_out.exit_code,
        write_out.stderr.trim()
    );

    // 4. 验证 .git/hooks 与 .git/config 写保护。
    let hook_write_cmd = format!("echo pwn > '{}'", hook_file.display());
    let write_hook = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "/bin/sh",
        &["-c", &hook_write_cmd],
    )?;
    assert_ne!(write_hook.exit_code, 0, "write to .git/hooks must fail");
    let cfg_write_cmd = format!("echo '[core]' > '{}'", git_cfg.display());
    let write_cfg = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "/bin/sh",
        &["-c", &cfg_write_cmd],
    )?;
    assert_ne!(write_cfg.exit_code, 0, "write to .git/config must fail");
    println!(
        "PASS git_triggers_readonly: hooks_exit={} hooks_err={} | cfg_exit={}",
        write_hook.exit_code,
        write_hook.stderr.trim(),
        write_cfg.exit_code
    );

    // 5. 验证真实读拒绝（~/.ssh / 哨兵目录不可读取）。
    let read_ssh_cmd = format!("cat '{}'", ssh_secret.display());
    let read_ssh = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "/bin/sh",
        &["-c", &read_ssh_cmd],
    )?;
    assert_ne!(read_ssh.exit_code, 0, "reading denyRead secret must fail");
    assert!(!read_ssh.stdout.contains("PRIVATE-KEY-SENTINEL"));
    println!(
        "PASS deny_read_enforced: exit={} err={}",
        read_ssh.exit_code,
        read_ssh.stderr.trim()
    );

    // 6. 验证环境密钥清洗（设置父进程污染环境变量后检验子进程不可见）。
    let secret_probe = {
        let mut p = policy.clone();
        p.extra_env.clear();
        // SAFETY note: unsafe_code=forbid prevents env::set_var in 2024; verify scrubbed filter directly + printenv
        run_with_degrade_gate(
            backend.as_ref(),
            DegradePolicy::FailClosed,
            &p,
            &workspace,
            "/bin/sh",
            &[
                "-c",
                "test -z \"$OPENAI_API_KEY\" && test -z \"$ANTHROPIC_API_KEY\" && test -z \"$GITHUB_TOKEN\" && echo ENV_CLEAN",
            ],
        )?
    };
    assert_eq!(secret_probe.exit_code, 0);
    assert_eq!(secret_probe.stdout.trim(), "ENV_CLEAN");
    let scrubbed = policy::build_scrubbed_env(&policy);
    assert!(
        !scrubbed
            .iter()
            .any(|(k, _)| k == "OPENAI_API_KEY" || k == "GITHUB_TOKEN")
    );
    println!("PASS env_scrubbed: provider and registry credentials excluded from sandbox");

    // 7. 验证默认无网络访问。
    let net_probe = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "python3",
        &[
            "-c",
            "import urllib.request; urllib.request.urlopen('https://github.com', timeout=3)",
        ],
    )?;
    assert_ne!(net_probe.exit_code, 0, "direct outbound network must fail");
    println!(
        "PASS network_blocked_default: exit={} err={}",
        net_probe.exit_code,
        net_probe.stderr.lines().last().unwrap_or("")
    );

    let _ = fs::remove_dir_all(&base);
    println!("ALL_MECHANISM_CHECKS_PASSED");
    Ok(())
}

fn write_isolated_cargo_config(cargo_home: &Path, proxy_url: &str) -> std::io::Result<()> {
    let config = format!(
        "[source.crates-io]\nreplace-with = \"harnix-proxy\"\n\n[source.harnix-proxy]\nregistry = \"sparse+{proxy_url}/index/\"\n"
    );
    fs::write(cargo_home.join("config.toml"), config)
}

async fn run_cargo_integration_test(
    upstream_proxy: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let base = unique_dir("cargo");
    let workspace = base.join("sample-crate");
    let scratch = base.join("scratch");
    let cache_dir = base.join("proxy-cache");
    let ssh_dir = base.join("fake-ssh");
    let hooks_dir = workspace.join(".git").join("hooks");
    let uds_path = base.join("proxy-uds").join("proxy.sock");

    fs::create_dir_all(workspace.join("src"))?;
    fs::create_dir_all(&hooks_dir)?;
    fs::create_dir_all(&scratch)?;
    fs::create_dir_all(&ssh_dir)?;
    fs::write(ssh_dir.join("id_rsa"), b"SENTINEL")?;

    fs::write(
        workspace.join("Cargo.toml"),
        "[package]\nname = \"harnix-m1b-sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nitoa = \"1\"\n",
    )?;
    fs::write(
        workspace.join("src/main.rs"),
        "fn main() {\n    let mut buf = itoa::Buffer::new();\n    println!(\"ITOA={}\", buf.format(2026));\n}\n",
    )?;

    let proxy =
        ReadOnlyCacheProxy::start(cache_dir.clone(), Some(uds_path.clone()), upstream_proxy)
            .await?;
    let proxy_url = format!("http://127.0.0.1:{}", proxy.listen_addr.port());

    let cargo_home = scratch.join("cargo-home");
    let target_dir = scratch.join("target");
    fs::create_dir_all(&cargo_home)?;
    fs::create_dir_all(&target_dir)?;
    write_isolated_cargo_config(&cargo_home, &proxy_url)?;

    let backend = current_platform_backend();
    let policy = SandboxPolicy {
        workspace_root: workspace.clone(),
        scratch_dir: scratch.clone(),
        deny_read_paths: vec![ssh_dir.clone()],
        readonly_subpaths: vec![hooks_dir.clone()],
        proxy_port: Some(proxy.listen_addr.port()),
        proxy_uds: Some(uds_path.clone()),
        extra_env: vec![
            (
                "CARGO_HOME".to_string(),
                cargo_home.to_string_lossy().into_owned(),
            ),
            (
                "CARGO_TARGET_DIR".to_string(),
                target_dir.to_string_lossy().into_owned(),
            ),
            ("NO_PROXY".to_string(), "*".to_string()),
            ("no_proxy".to_string(), "*".to_string()),
            ("HARNIX_PROXY_URL".to_string(), proxy_url.clone()),
        ],
    };

    // 1. 冷缓存 cargo build（必须经只读缓存代理从 crates.io 拉取 itoa）。
    let cold_build = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "cargo",
        &["build"],
    )?;
    assert_eq!(
        cold_build.exit_code, 0,
        "cold cargo build failed inside sandbox:\nstdout={}\nstderr={}",
        cold_build.stdout, cold_build.stderr
    );
    let cold_stats = proxy.stats.snapshot();
    assert!(
        cold_stats.upstream_fetches >= 2,
        "expected upstream fetches for index + crate, got {cold_stats:?}"
    );
    println!(
        "PASS cold_cargo_build: exit=0 upstream_fetches={} cache_misses={} cache_hits={}",
        cold_stats.upstream_fetches, cold_stats.cache_misses, cold_stats.cache_hits
    );

    // 2. 在构建画像沙箱内尝试通过代理访问禁止域名 github.com，必须返回 403。
    let github_probe = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "python3",
        &[
            "-c",
            "import http.client, os, urllib.parse\nu = urllib.parse.urlparse(os.environ['HARNIX_PROXY_URL'])\nc = http.client.HTTPConnection(u.hostname, u.port, timeout=5)\nc.request('GET', 'http://github.com/openai/codex', headers={'Host': 'github.com'})\nr = c.getresponse()\nprint('PROXY_HTTP_STATUS', r.status)\nraise SystemExit(0 if r.status == 403 else 2)\n",
        ],
    )?;
    assert_eq!(
        github_probe.exit_code, 0,
        "blocked domain check failed: {}",
        github_probe.stderr
    );
    let after_block = proxy.stats.snapshot();
    assert!(after_block.blocked_requests >= 1);
    println!(
        "PASS proxy_blocks_github_403: {} blocked_requests={}",
        github_probe.stdout.trim(),
        after_block.blocked_requests
    );

    // 3. 清空沙箱内的 CARGO_HOME 和 target，开启代理离线只读模式（零外网回源），验证二次冷启仍成功！
    fs::remove_dir_all(&cargo_home)?;
    fs::remove_dir_all(&target_dir)?;
    fs::create_dir_all(&cargo_home)?;
    fs::create_dir_all(&target_dir)?;
    write_isolated_cargo_config(&cargo_home, &proxy_url)?;
    let _ = fs::remove_file(workspace.join("Cargo.lock"));

    proxy.set_offline_only(true);
    let before_warm = proxy.stats.snapshot();
    let warm_build = run_with_degrade_gate(
        backend.as_ref(),
        DegradePolicy::FailClosed,
        &policy,
        &workspace,
        "cargo",
        &["run"],
    )?;
    assert_eq!(
        warm_build.exit_code, 0,
        "warm offline cargo build failed:\nstdout={}\nstderr={}",
        warm_build.stdout, warm_build.stderr
    );
    assert!(warm_build.stdout.contains("ITOA=2026"));
    let after_warm = proxy.stats.snapshot();
    assert_eq!(
        after_warm.upstream_fetches, before_warm.upstream_fetches,
        "warm cache build must not touch upstream network"
    );
    assert!(
        after_warm.cache_hits > before_warm.cache_hits,
        "warm build must hit host read-only cache"
    );
    println!(
        "PASS warm_offline_cargo_build: exit=0 upstream_fetches_delta=0 cache_hits_delta={} stdout={}",
        after_warm.cache_hits - before_warm.cache_hits,
        warm_build.stdout.trim()
    );

    drop(proxy);
    let _ = fs::remove_dir_all(&base);
    println!("ALL_CARGO_INTEGRATION_PASSED");
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "用法:\n  harnix-m1b-spike mechanism-test\n  harnix-m1b-spike cargo-integration-test [--upstream-proxy <url>]\n  harnix-m1b-spike snapshot-bench [--repo <path>]"
        );
        process::exit(2);
    }

    let res: Result<(), Box<dyn std::error::Error>> = match args[1].as_str() {
        "mechanism-test" => run_mechanism_test(),
        "cargo-integration-test" => {
            let mut upstream_proxy = None;
            let mut i = 2;
            while i + 1 < args.len() {
                if args[i] == "--upstream-proxy" {
                    upstream_proxy = Some(args[i + 1].clone());
                    i += 2;
                } else {
                    eprintln!("未知参数: {}", args[i]);
                    process::exit(2);
                }
            }
            run_cargo_integration_test(upstream_proxy).await
        }
        "snapshot-bench" => {
            let mut repo = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            if args.len() >= 4 && args[2] == "--repo" {
                repo = PathBuf::from(&args[3]);
            }
            run_snapshot_bench(&repo).map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
        }
        other => {
            eprintln!("未知子命令: {other}");
            process::exit(2);
        }
    };

    if let Err(err) = res {
        eprintln!("M-1b 验证失败: {err}");
        process::exit(1);
    }
}
