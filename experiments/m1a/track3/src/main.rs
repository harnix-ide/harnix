//! M-1a 第 3 轨：系统 `ssh` 单隧道 + `0600` UDS 转发 + `yamux`/protobuf 复用 + 断线 PTY 保活原型。

mod bench;
mod proto;
mod server;

use std::env;
use std::io;
use std::path::PathBuf;

use bench::{run_bench, BenchConfig};
use server::run_server;

#[tokio::main]
async fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "Usage:\n  {} server --socket <remote_sock>\n  {} bench --ssh-config <cfg> --host <alias> --remote-socket <sock> --identity <key>",
            args.first().map(String::as_str).unwrap_or("harnix-track3-spike"),
            args.first().map(String::as_str).unwrap_or("harnix-track3-spike"),
        );
        std::process::exit(2);
    }

    match args[1].as_str() {
        "server" => {
            let mut socket = None;
            let mut i = 2;
            while i + 1 < args.len() {
                if args[i] == "--socket" {
                    socket = Some(PathBuf::from(&args[i + 1]));
                    i += 2;
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("unknown flag: {}", args[i]),
                    ));
                }
            }
            let socket = socket.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "missing --socket <path>")
            })?;
            run_server(&socket).await
        }
        "bench" => {
            let mut ssh_config = None;
            let mut host = None;
            let mut remote_socket = None;
            let mut identity = None;
            let mut i = 2;
            while i + 1 < args.len() {
                match args[i].as_str() {
                    "--ssh-config" => ssh_config = Some(PathBuf::from(&args[i + 1])),
                    "--host" => host = Some(args[i + 1].clone()),
                    "--remote-socket" => remote_socket = Some(args[i + 1].clone()),
                    "--identity" => identity = Some(PathBuf::from(&args[i + 1])),
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("unknown flag: {other}"),
                        ));
                    }
                }
                i += 2;
            }
            let cfg = BenchConfig {
                ssh_config: ssh_config.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "missing --ssh-config")
                })?,
                host: host
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing --host"))?,
                remote_socket: remote_socket.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "missing --remote-socket")
                })?,
                identity: identity.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "missing --identity")
                })?,
            };
            run_bench(cfg).await
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown subcommand: {other}"),
        )),
    }
}
