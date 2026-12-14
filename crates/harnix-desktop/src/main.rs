//! Harnix 桌面客户端二进制入口。

mod client;
mod ime;
mod launch;
mod ui;

use std::env;
use std::path::Path;
use std::process;
use std::time::{Duration, Instant};

use harnix_editor::{DocumentBackend, EditorDocument, LocalDiskBackend, OpenPayload};
use harnix_protocol::default_runtime_dir;
use harnix_workspace::WorkspaceTree;

use client::{DaemonClientHandle, check_connect_blocking};
use launch::{AppMode, LaunchOptions, parse_launch_args, resolve_workspace_root};
use ui::{DesktopState, run_window};

fn print_usage(bin: &str) {
    eprintln!(
        "用法:\n  {bin} [path...] [--lite | --full] [--runtime-dir <dir>] [--server-bin <path>]\n  {bin} --check-connect [--runtime-dir <dir>] [--server-bin <path>]\n  {bin} --measure-startup [path...] [--lite | --full]\n  {bin} --bench-open-100mb <file>"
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

fn main() {
    let proc_start = Instant::now();
    let args: Vec<String> = env::args().collect();
    let bin = args.first().map(String::as_str).unwrap_or("harnix");

    let opts: LaunchOptions = match parse_launch_args(&args) {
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
        Some(dir) => dir,
        None => match default_runtime_dir() {
            Ok(dir) => dir,
            Err(err) => {
                eprintln!("定位运行目录失败: {err}");
                process::exit(1);
            }
        },
    };

    if opts.check_connect {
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

    // D69：轻量模式绝不启动也不连接 harnixd，直开文件以达标 <500ms 冷启。
    let (workspace_tree, client) = match opts.mode {
        AppMode::LiteSingleFile => (None, None),
        AppMode::FullWorkspace => {
            let root = resolve_workspace_root(&opts.targets);
            let tree = WorkspaceTree::open(root).ok();
            let client = Some(DaemonClientHandle::start(runtime_dir, opts.server_bin));
            (tree, client)
        }
    };

    let mut state = DesktopState::new(
        opts.mode,
        workspace_tree,
        client,
        opts.measure_startup,
        proc_start,
    );
    for path in &opts.targets {
        if path.is_file() {
            state.open_file(path);
        }
    }
    state.poll_external_clean_reload();
    if opts.measure_startup {
        let pre_ms = proc_start.elapsed().as_secs_f64() * 1000.0;
        println!("PRE_WINDOW_MS={pre_ms:.2} MODE={:?}", opts.mode);
    }

    run_window(state);
}
