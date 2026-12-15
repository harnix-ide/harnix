//! Harnix 服务端二进制入口。

use std::env;
use std::io;
use std::path::PathBuf;
use std::process;

use harnixd::{DaemonConfig, ensure_daemon_running, run_daemon, run_health_check};

fn print_usage(bin: &str) {
    eprintln!(
        "用法:\n  {bin} [--runtime-dir <dir>] [--exit-with-clients]\n  {bin} --health-check [--runtime-dir <dir>]\n  {bin} --ensure-daemon [--runtime-dir <dir>]"
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().collect();
    let bin = args.first().map(String::as_str).unwrap_or("harnixd");

    let mut runtime_dir: Option<PathBuf> = None;
    let mut exit_with_clients = false;
    let mut health_check = false;
    let mut ensure_daemon = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--runtime-dir" => {
                if i + 1 >= args.len() {
                    eprintln!("缺少 --runtime-dir 参数值");
                    process::exit(2);
                }
                runtime_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--exit-with-clients" => {
                exit_with_clients = true;
                i += 1;
            }
            "--health-check" => {
                health_check = true;
                i += 1;
            }
            "--ensure-daemon" => {
                ensure_daemon = true;
                i += 1;
            }
            "-h" | "--help" => {
                print_usage(bin);
                return;
            }
            other => {
                eprintln!("未知参数: {other}");
                print_usage(bin);
                process::exit(2);
            }
        }
    }

    let config = match runtime_dir {
        Some(dir) => DaemonConfig {
            runtime_dir: dir,
            exit_with_clients,
        },
        None => match DaemonConfig::with_default_dir(exit_with_clients) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("定位运行目录失败: {err}");
                process::exit(1);
            }
        },
    };

    let result: io::Result<()> = if ensure_daemon {
        match ensure_daemon_running(&config.runtime_dir).await {
            Ok(info) => {
                println!("{}", info.to_json_line());
                Ok(())
            }
            Err(err) => Err(err),
        }
    } else if health_check {
        match run_health_check(&config.runtime_dir).await {
            Ok(info) => {
                println!(
                    "healthy pid={} version={} proto={} os={}/{} uptime_ms={}",
                    info.pid,
                    info.version,
                    info.protocol_version,
                    info.os,
                    info.arch,
                    info.uptime_ms
                );
                Ok(())
            }
            Err(err) => Err(err),
        }
    } else {
        run_daemon(config).await
    };

    if let Err(err) = result {
        eprintln!("harnixd 运行失败: {err}");
        process::exit(1);
    }
}
