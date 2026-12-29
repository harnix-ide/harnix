//! Harnix 服务端二进制入口。

use std::env;
use std::io;
use std::path::PathBuf;
use std::process;

use harnixd::agent::{HeadlessAgentRunOptions, run_headless_agent_task};
use harnixd::cron::{CronAutomation, CronStore};
use harnixd::plugins::RuntimeCapabilities;
use harnixd::{
    DaemonConfig, ensure_daemon_running, run_daemon, run_daemon_until_with_runtimes,
    run_health_check,
};

fn print_usage(bin: &str) {
    eprintln!(
        "用法:\n  {bin} [--runtime-dir <dir>] [--exit-with-clients] [--plugin-runtimes <declarative|all|hooks_mcp,declarative_ui,wasm,process>]\n  {bin} --health-check [--runtime-dir <dir>]\n  {bin} --ensure-daemon [--runtime-dir <dir>]\n  {bin} --cron-list [--runtime-dir <dir>]\n  {bin} --cron-add --name <name> --schedule \"<5-field-cron>\" --workspace <dir> --prompt <text> [--mode plan|advisor|execute|full] [--egress local_only|client_proxy|cloud_direct] [--runtime-dir <dir>]\n  {bin} --cron-remove <id> [--runtime-dir <dir>]\n  {bin} --agent-run --workspace <dir> --prompt <text> [--image <path> ...] [--session-id <id>] [--provider <id>] [--model <id>] [--base-url <url>] [--api-key-env <VAR>] [--use-saved-credentials] [--egress local_only|client_proxy|cloud_direct] [--mode plan|advisor|execute|full] [--out <file>] [--output-schema <file>] [--max-budget-usd <num>] [--max-tokens <num>] [--require-verification] [--runtime-dir <dir>]"
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("--plugin-author") {
        if let Err(e) = harnixd::plugins::author::run(&args[2..]) {
            eprintln!("{e}");
            process::exit(1)
        }
        return;
    }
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
    let mut out_path: Option<PathBuf> = None;
    let mut output_schema_path: Option<PathBuf> = None;
    let mut max_budget_usd: Option<f64> = None;
    let mut max_total_tokens: Option<u64> = None;
    let mut require_verification = false;
    let mut use_saved_credentials = false;
    let mut session_id: Option<String> = None;
    let mut image_paths: Vec<String> = Vec::new();
    let mut cron_list = false;
    let mut cron_add = false;
    let mut cron_remove: Option<String> = None;
    let mut cron_name: Option<String> = None;
    let mut cron_schedule: Option<String> = None;
    let mut plugin_runtimes_arg: Option<String> = None;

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
            "--plugin-runtimes" => {
                plugin_runtimes_arg = Some(take_val("--plugin-runtimes", i));
                i += 2;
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
            "--cron-list" => {
                cron_list = true;
                i += 1;
            }
            "--cron-add" => {
                cron_add = true;
                i += 1;
            }
            "--cron-remove" => {
                cron_remove = Some(take_val("--cron-remove", i));
                i += 2;
            }
            "--name" => {
                cron_name = Some(take_val("--name", i));
                i += 2;
            }
            "--schedule" => {
                cron_schedule = Some(take_val("--schedule", i));
                i += 2;
            }
            "--image" => {
                image_paths.push(take_val("--image", i));
                i += 2;
            }
            "--output-schema" => {
                output_schema_path = Some(PathBuf::from(take_val("--output-schema", i)));
                i += 2;
            }
            "--max-budget-usd" => {
                let raw = take_val("--max-budget-usd", i);
                match raw.parse::<f64>() {
                    Ok(v) if v.is_finite() && v > 0.0 => max_budget_usd = Some(v),
                    _ => {
                        eprintln!("非法 --max-budget-usd 值: {raw}");
                        process::exit(2);
                    }
                }
                i += 2;
            }
            "--max-tokens" => {
                let raw = take_val("--max-tokens", i);
                match raw.parse::<u64>() {
                    Ok(v) if v > 0 => max_total_tokens = Some(v),
                    _ => {
                        eprintln!("非法 --max-tokens 值: {raw}");
                        process::exit(2);
                    }
                }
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

    if cron_list || cron_add || cron_remove.is_some() {
        let rt_dir = match runtime_dir.as_ref() {
            Some(dir) => dir.clone(),
            None => match DaemonConfig::with_default_dir(false) {
                Ok(cfg) => cfg.runtime_dir,
                Err(err) => {
                    eprintln!("定位运行目录失败: {err}");
                    process::exit(1);
                }
            },
        };
        let store = CronStore::new(&rt_dir);
        if cron_list {
            match store.list() {
                Ok(items) if items.is_empty() => println!("当前没有已配置的定时自动化任务。"),
                Ok(items) => {
                    for job in items {
                        println!(
                            "{}\t[{}]\t{}\t{}\tstatus={}\t{}",
                            job.id,
                            if job.enabled { "enabled" } else { "disabled" },
                            job.schedule,
                            job.name,
                            if job.last_status.is_empty() {
                                "never"
                            } else {
                                job.last_status.as_str()
                            },
                            job.workspace
                        );
                    }
                }
                Err(err) => {
                    eprintln!("读取定时任务失败: {err}");
                    process::exit(1);
                }
            }
            return;
        }
        if let Some(rm_id) = cron_remove {
            match store.remove(&rm_id) {
                Ok(true) => println!("已删除定时任务: {rm_id}"),
                Ok(false) => {
                    eprintln!("未找到定时任务: {rm_id}");
                    process::exit(1);
                }
                Err(err) => {
                    eprintln!("删除定时任务失败: {err}");
                    process::exit(1);
                }
            }
            return;
        }
        if cron_add {
            let Some(name) = cron_name else {
                eprintln!("--cron-add 需要指定 --name <name>");
                process::exit(2);
            };
            let Some(schedule) = cron_schedule else {
                eprintln!("--cron-add 需要指定 --schedule \"<5-field-cron>\"");
                process::exit(2);
            };
            let Some(workspace) = ws_dir else {
                eprintln!("--cron-add 需要指定 --workspace <dir>");
                process::exit(2);
            };
            let Some(prompt_text) = prompt else {
                eprintln!("--cron-add 需要指定 --prompt <text>");
                process::exit(2);
            };
            match store.add(CronAutomation {
                id: String::new(),
                name,
                schedule,
                workspace: workspace.display().to_string(),
                prompt: prompt_text,
                mode: exec_mode,
                provider,
                model,
                egress_mode: egress,
                enabled: true,
                last_run_minute: 0,
                last_run_ms: 0,
                last_status: String::new(),
                last_summary: String::new(),
            }) {
                Ok(job) => println!("已添加定时任务: {} ({})", job.id, job.schedule),
                Err(err) => {
                    eprintln!("添加定时任务失败: {err}");
                    process::exit(1);
                }
            }
            return;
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
            eprintln!("未知 --mode 值: {exec_mode}（支持 plan / advisor / execute / full）");
            process::exit(2);
        };
        let output_schema = if let Some(schema_path) = output_schema_path {
            match std::fs::read_to_string(&schema_path)
                .map_err(|e| e.to_string())
                .and_then(|s| {
                    serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())
                }) {
                Ok(val) => Some(val),
                Err(err) => {
                    eprintln!(
                        "读取 --output-schema 失败（{}）: {err}",
                        schema_path.display()
                    );
                    process::exit(2);
                }
            }
        } else {
            None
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
            out_path,
            require_verification,
            use_saved_credentials,
            session_id,
            image_paths,
            output_schema,
            max_budget_usd,
            max_total_tokens,
        })
        .await
        {
            Ok(prov) => {
                println!(
                    "session={} status={} steps={} tools={} tokens={}/{} cache_read={} cost_usd={:.4}",
                    prov.session_id.as_deref().unwrap_or(""),
                    prov.status,
                    prov.messages
                        .iter()
                        .filter(|m| m.role == harnix_agent::ChatRole::Assistant)
                        .count(),
                    prov.tool_records.len(),
                    prov.total_input_tokens,
                    prov.total_output_tokens,
                    prov.total_cache_read_tokens,
                    prov.estimated_cost_usd
                );
                if let Some(ref structured) = prov.structured_output {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(structured).unwrap_or_default()
                    );
                }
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
        let raw_runtimes = plugin_runtimes_arg
            .or_else(|| env::var("HARNIX_PLUGIN_RUNTIMES").ok())
            .unwrap_or_default();
        if raw_runtimes.trim().is_empty() {
            run_daemon(config).await
        } else {
            match RuntimeCapabilities::parse_csv(&raw_runtimes) {
                Ok(caps) => run_daemon_until_with_runtimes(config, caps, None, None).await,
                Err(msg) => {
                    eprintln!("无效的插件运行时配置: {msg}");
                    process::exit(2);
                }
            }
        }
    };

    if let Err(err) = result {
        eprintln!("harnixd 运行失败: {err}");
        process::exit(1);
    }
}
