//! Harnix 桌面客户端二进制入口。

use std::env;
use std::path::Path;
use std::process;
use std::time::{Duration, Instant};

use harnix_desktop::client::{
    DaemonClientHandle, check_connect_blocking, check_remote_connect_blocking,
};
use harnix_desktop::launch::{AppMode, LaunchOptions, parse_launch_args, resolve_workspace_root};
use harnix_desktop::remote::RemoteTarget;
use harnix_desktop::ui::{DesktopState, DrawerTab, run_window};
use harnix_editor::{DocumentBackend, EditorDocument, LocalDiskBackend, OpenPayload};
use harnix_protocol::default_runtime_dir;
use harnix_workspace::WorkspaceTree;

fn print_usage(bin: &str) {
    eprintln!(
        "用法:\n  {bin} [path...] [--lite | --full] [--runtime-dir <dir>] [--server-bin <path>]\n  {bin} --ssh <host> [--ssh-config <cfg>] [--remote-runtime-dir <dir>] [--remote-server-bin <path>] [--sftp-only] [remote_path]\n  {bin} --check-connect [--ssh <host>] [--ssh-config <cfg>] [--runtime-dir <dir>] [--server-bin <path>]\n  {bin} --measure-startup [path...] [--lite | --full]\n  {bin} --bench-open-100mb <file>"
    );
}

fn bench_open_100mb(path: &Path) {
    let t0 = Instant::now();
    let backend = LocalDiskBackend;
    let payload = backend
        .open_document(path)
        .expect("open_document failed for 100mb bench");
    let mut doc = match payload {
        OpenPayload::InMemory { text, meta } => EditorDocument::from_loaded_text(&text, meta),
        OpenPayload::StreamingUtf8 {
            resolved_path,
            meta,
        } => EditorDocument::open_streaming_utf8(&resolved_path, meta)
            .expect("open_streaming_utf8 failed"),
    };
    let first_screen_ms = t0.elapsed().as_secs_f64() * 1000.0;
    while !doc.is_stream_done() {
        let _ = doc.pump_stream();
        std::thread::sleep(Duration::from_millis(1));
    }
    let full_ready_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "BENCH_100MB bytes={} lines={} first_screen_ms={first_screen_ms:.2} full_ready_ms={full_ready_ms:.2}",
        doc.byte_len(),
        doc.line_count()
    );
}

fn build_remote_target(opts: &LaunchOptions) -> Option<RemoteTarget> {
    let host = opts.ssh_host.as_ref()?.clone();
    let remote_workspace = opts
        .targets
        .first()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_string());
    Some(RemoteTarget {
        host,
        remote_workspace,
        ssh_config: opts.ssh_config.clone(),
        remote_runtime_dir: opts.remote_runtime_dir.clone(),
        remote_server_bin: opts.remote_server_bin.clone(),
        extra_ssh_args: Vec::new(),
        connect_timeout_secs: 10,
    })
}

fn main() {
    let proc_start = Instant::now();
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("plugin") {
        std::process::exit(harnix_desktop::plugin_cli::run_plugin_cli(&args[2..]))
    }
    let bin = args.first().map(String::as_str).unwrap_or("harnix");

    let mut opts: LaunchOptions = match parse_launch_args(&args) {
        Ok(opts) => opts,
        Err(msg) if msg == "help" => {
            print_usage(bin);
            return;
        }
        Err(msg) => {
            eprintln!("参数错误: {msg}");
            print_usage(bin);
            process::exit(2);
        }
    };

    if let Some(ref bench_path) = opts.bench_open_100mb {
        bench_open_100mb(bench_path);
        return;
    }

    let runtime_dir = match opts.runtime_dir {
        Some(ref dir) => dir.clone(),
        None => match default_runtime_dir() {
            Ok(dir) => dir,
            Err(err) => {
                eprintln!("定位运行目录失败: {err}");
                process::exit(1);
            }
        },
    };

    let remote_target = build_remote_target(&opts);

    if opts.check_connect {
        if let Some(ref target) = remote_target {
            match check_remote_connect_blocking(target) {
                Ok(snap) => {
                    println!(
                        "CONNECTED endpoint={} pid={} proto={} version={} os={} connect_ms={:.2} rtt_ms={:.2}",
                        snap.endpoint_label,
                        snap.server_pid.unwrap_or(0),
                        snap.protocol_version,
                        snap.server_version,
                        snap.os_arch,
                        snap.connect_ms.unwrap_or(-1.0),
                        snap.last_ping_rtt_ms.unwrap_or(-1.0)
                    );
                    return;
                }
                Err(err) => {
                    eprintln!("远程连接验证失败: {err}");
                    process::exit(1);
                }
            }
        }
        match check_connect_blocking(&runtime_dir, opts.server_bin.as_deref()) {
            Ok(snap) => {
                println!(
                    "CONNECTED endpoint={} pid={} proto={} version={} os={} rtt_ms={:.2}",
                    snap.endpoint_label,
                    snap.server_pid.unwrap_or(0),
                    snap.protocol_version,
                    snap.server_version,
                    snap.os_arch,
                    snap.last_ping_rtt_ms.unwrap_or(-1.0)
                );
                return;
            }
            Err(err) => {
                eprintln!("连接验证失败: {err}");
                process::exit(1);
            }
        }
    }

    let recovery_dir = harnix_desktop::ui::state_directory()
        .filter(|_| remote_target.is_none() && !opts.measure_startup);
    if opts.targets.is_empty()
        && !args
            .iter()
            .any(|a| matches!(a.as_str(), "--full" | "--lite"))
        && let Some((mode, path)) = recovery_dir
            .as_deref()
            .and_then(harnix_desktop::ui::last_location)
    {
        opts.mode = mode;
        opts.targets.push(path);
    }
    // D69：轻量模式绝不启动也不连接 harnixd，直开文件以达标 <500ms 冷启。
    let workspace_start = Some((runtime_dir.clone(), opts.server_bin.clone()));
    let (workspace_tree, client) = match opts.mode {
        AppMode::LiteSingleFile => (None, None),
        AppMode::FullWorkspace => {
            if let Some(ref target) = remote_target {
                let c = DaemonClientHandle::start_remote(
                    runtime_dir.clone(),
                    opts.server_bin.clone(),
                    target.clone(),
                );
                (None, Some(c))
            } else {
                let root = resolve_workspace_root(&opts.targets);
                let tree = WorkspaceTree::open(root.canonicalize().unwrap_or(root)).ok();
                let client = Some(DaemonClientHandle::start(runtime_dir, opts.server_bin));
                (tree, client)
            }
        }
    };

    let mut state = DesktopState::new(
        opts.mode,
        workspace_tree,
        client,
        opts.measure_startup,
        proc_start,
    );
    state.workspace_start = workspace_start;
    if opts.mode == AppMode::FullWorkspace
        && !opts.measure_startup
        && let Some(dir) = harnix_desktop::ui::state_directory()
    {
        state.enable_hosts(&dir);
    }
    if let Some(target) = remote_target {
        state.set_initial_remote(target);
        state.remote_sftp_mode = opts.sftp_only;
        state.drawer_tab = if opts.sftp_only {
            DrawerTab::Transfer
        } else {
            DrawerTab::Remote
        };
    } else {
        for path in &opts.targets {
            if path.is_file() || (opts.mode == AppMode::LiteSingleFile && !path.exists()) {
                state.open_file(path);
            }
        }
    }
    if let Some(dir) = recovery_dir {
        state.enable_recovery(&dir);
    }
    if opts.measure_startup {
        let pre_ms = proc_start.elapsed().as_secs_f64() * 1000.0;
        println!("PRE_WINDOW_MS={pre_ms:.2} MODE={:?}", opts.mode);
    }

    run_window(state);
}
