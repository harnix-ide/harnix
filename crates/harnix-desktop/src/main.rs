//! Harnix 桌面客户端二进制入口。

mod client;
mod launch;
mod ui;

use std::env;
use std::process;
use std::time::Instant;

use harnix_protocol::default_runtime_dir;

use client::{DaemonClientHandle, check_connect_blocking};
use launch::{LaunchOptions, parse_launch_args};
use ui::{DesktopState, run_window};

fn print_usage(bin: &str) {
    eprintln!(
        "用法:\n  {bin} [path] [--lite | --full] [--runtime-dir <dir>] [--server-bin <path>]\n  {bin} --check-connect [--runtime-dir <dir>] [--server-bin <path>]\n  {bin} --measure-startup [--runtime-dir <dir>] [--server-bin <path>]"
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

    let client = DaemonClientHandle::start(runtime_dir, opts.server_bin);
    let state = DesktopState::new(opts.mode, Some(client), opts.measure_startup, proc_start);
    run_window(state);
}
