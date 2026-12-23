//! Harnix 服务端二进制入口。

use std::env;
use std::io;
use std::path::PathBuf;
use std::process;

use harnixd::agent::{HeadlessAgentRunOptions, run_headless_agent_task};
use harnixd::{DaemonConfig, ensure_daemon_running, run_daemon, run_health_check};

fn print_usage(bin: &str) {
    eprintln!(
        "用法:\n  {bin} [--runtime-dir <dir>] [--exit-with-clients]\n  {bin} --health-check [--runtime-dir <dir>]\n  {bin} --ensure-daemon [--runtime-dir <dir>]\n  {bin} --agent-run --workspace <dir> --prompt <text> [--image <path> ...] [--session-id <id>] [--provider <id>] [--model <id>] [--base-url <url>] [--api-key-env <VAR>] [--use-saved-credentials] [--egress local_only|client_proxy|cloud_direct] [--mode plan|advisor|execute] [--max-steps <n>] [--out <file>] [--require-verification] [--runtime-dir <dir>]"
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
    let mut agent_run = false;
    let mut ws_dir: Option<PathBuf> = None;
    let mut prompt: Option<String> = None;
    let mut provider = String::new();
    let mut model = String::new();
    let mut base_url: Option<String> = None;
    let mut api_key_env: Option<String> = None;
    let mut egress = "local_only".to_string();
    let mut exec_mode = "execute".to_string();
    let mut max_steps: Option<u32> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut require_verification = false;
    let mut use_saved_credentials = false;
    let mut session_id: Option<String> = None;
    let mut image_paths: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        let take_val = |flag: &str, idx: usize| -> String {
            if idx + 1 >= args.len() {
                eprintln!("缺少 {flag} 参数值");
                process::exit(2);
            }
            args[idx + 1].clone()
        };
        match args[i].as_str() {
            "--runtime-dir" => {
                runtime_dir = Some(PathBuf::from(take_val("--runtime-dir", i)));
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
            "--agent-run" => {
                agent_run = true;
                i += 1;
            }
            "--workspace" => {
                ws_dir = Some(PathBuf::from(take_val("--workspace", i)));
                i += 2;
            }
            "--prompt" => {
                prompt = Some(take_val("--prompt", i));
                i += 2;
            }
            "--provider" => {
                provider = take_val("--provider", i);
                i += 2;
            }
            "--model" => {
                model = take_val("--model", i);
                i += 2;
            }
            "--base-url" => {
                base_url = Some(take_val("--base-url", i));
                i += 2;
            }
            "--api-key-env" => {
                api_key_env = Some(take_val("--api-key-env", i));
                i += 2;
            }
            "--egress" => {
                egress = take_val("--egress", i);
                i += 2;
            }
            "--mode" => {
                exec_mode = take_val("--mode", i);
                i += 2;
            }
            "--max-steps" => {
                let raw = take_val("--max-steps", i);
                max_steps = Some(raw.parse::<u32>().unwrap_or_else(|_| {
                    eprintln!("--max-steps 必须是正整数: {raw}");
                    process::exit(2);
                }));
                i += 2;
            }
            "--out" => {
                out_path = Some(PathBuf::from(take_val("--out", i)));
                i += 2;
            }
            "--require-verification" => {
                require_verification = true;
                i += 1;
            }
            "--use-saved-credentials" => {
                use_saved_credentials = true;
                i += 1;
            }
            "--session-id" => {
                session_id = Some(take_val("--session-id", i));
                i += 2;
            }
            "--image" => {
                image_paths.push(take_val("--image", i));
                i += 2;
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

    if agent_run {
        let Some(workspace_root) = ws_dir else {
            eprintln!("--agent-run 需要指定 --workspace <dir>");
            process::exit(2);
        };
        let Some(prompt_text) = prompt else {
            eprintln!("--agent-run 需要指定 --prompt <text>");
            process::exit(2);
        };
        let Some(egress_mode) = harnix_agent::DataEgressMode::parse_str(&egress) else {
            eprintln!("未知 --egress 值: {egress}");
            process::exit(2);
        };
        let Some(mode) = harnix_agent::ExecutionMode::parse_str(&exec_mode) else {
            eprintln!("未知 --mode 值: {exec_mode}（支持 plan / advisor / execute）");
            process::exit(2);
        };
        let rt_dir = runtime_dir.unwrap_or_else(|| {
            std::env::temp_dir().join(format!("harnixd-agent-run-{}", process::id()))
        });
        match run_headless_agent_task(HeadlessAgentRunOptions {
            workspace_root,
            runtime_dir: rt_dir,
            prompt: prompt_text,
            provider,
            model,
            base_url,
            api_key_env,
            egress_mode,
            mode,
            role: "implementer".to_string(),
            max_steps,
            out_path,
            require_verification,
            use_saved_credentials,
            session_id,
            image_paths,
        })
        .await
        {
            Ok(prov) => {
                println!(
                    "session={} status={} steps={} tools={} tokens={}/{} cache_read={}",
                    prov.session_id.as_deref().unwrap_or(""),
                    prov.status,
                    prov.messages
                        .iter()
                        .filter(|m| m.role == harnix_agent::ChatRole::Assistant)
                        .count(),
                    prov.tool_records.len(),
                    prov.total_input_tokens,
                    prov.total_output_tokens,
                    prov.total_cache_read_tokens
                );
                if prov.status != "completed" {
                    process::exit(1);
                }
                return;
            }
            Err(err) => {
                eprintln!("agent-run 失败: {err}");
                process::exit(1);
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
