//! 命令行沿用桌面连接。只有明确确认的预览才能提交。
use crate::client::{connect_or_spawn, send_control_envelope};
use harnix_protocol::{
    ChangeOp as Action, ManageOp as Op, MuxStream, PluginManageReq as Req,
    PluginManageResp as Resp, StreamKind, WorkspaceAccess, WorkspaceRequest,
    control_envelope::Payload as P, read_frame, write_frame,
};
use std::{
    io::{self, IsTerminal},
    path::Path,
    time::Duration,
};

use std::sync::atomic::{AtomicU64, Ordering};

static CLI_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_request_id() -> String {
    let seq = CLI_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand = [0u8; 4];
    let _ = getrandom::fill(&mut rand);
    format!(
        "cli-{}-{seq}-{:02x}{:02x}{:02x}{:02x}",
        std::process::id(),
        rand[0],
        rand[1],
        rand[2],
        rand[3]
    )
}

pub fn run_plugin_cli(args: &[String]) -> i32 {
    if matches!(
        args.first().map(String::as_str),
        Some("new" | "check" | "pack")
    ) {
        return match author_command(args) {
            Ok(result) => result,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|rt| rt.block_on(run(args)));
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}
fn argument(args: &[String], key: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == key).map(|w| w[1].clone())
}
pub fn approved(digest: &str, supplied: Option<&str>, interactive: bool) -> bool {
    if let Some(given) = supplied {
        return !digest.is_empty() && given == digest;
    }
    if !interactive {
        return false;
    }
    eprintln!("确认应用上面的变更？输入 yes 继续");
    let mut line = String::new();
    io::stdin().read_line(&mut line).is_ok() && line.trim() == "yes"
}
pub fn confirm_request(root: &str, id: &str, preview: &Resp) -> Req {
    Req {
        workspace_root: root.into(),
        request_id: id.into(),
        op: Op::Confirm as i32,
        ticket: preview.ticket.clone(),
        digest: preview.digest.clone(),
        ..Default::default()
    }
}
async fn call(ctrl: &mut MuxStream, id: &mut u64, r: Req) -> Result<Resp, String> {
    let reply = tokio::time::timeout(
        Duration::from_secs(95),
        send_control_envelope(ctrl, id, P::PluginManageReq(r)),
    )
    .await
    .map_err(|_| "请求超时".to_string())??;
    match reply {
        P::PluginManageResp(r) => Ok(r),
        P::Error(e) => Err(format!("{} {}", e.code, e.message)),
        _ => Err("管理响应类型错误".into()),
    }
}
async fn run(args: &[String]) -> Result<(), String> {
    let command = args.first().map(String::as_str).unwrap_or("help");
    if matches!(command, "help" | "--help" | "-h") {
        println!(
            "harnix plugin new|check|pack|list|inspect|add|link|remove|update|rollback|enable|disable|reload|grant|revoke|dev|status [目标] --workspace <目录> [--check] [--scope <范围>] [--trust-key <发布者>=<公钥hex>] [--confirm <摘要>]（update 不带目标时仅检查更新）"
        );
        println!("示例:");
        println!(
            "  harnix plugin add github:owner/repo#v1.0.0 --subdir plugins/review --workspace ."
        );
        println!("  harnix plugin update --check --workspace .");
        println!("  harnix plugin rollback acme.review --workspace . --confirm <摘要>");
        println!(
            "  harnix plugin grant acme.review --capability fs.read --scope workspace/src/** --workspace . --confirm <摘要>"
        );
        println!("  harnix plugin pack ./pkg --out ./pkg.hpx --trust-key acme=<64位公钥hex>");
        return Ok(());
    }
    let target = args
        .get(1)
        .filter(|s| !s.starts_with('-'))
        .cloned()
        .unwrap_or_default();
    let root = argument(args, "--workspace").ok_or("请用 --workspace 指定工作区")?;
    let root = Path::new(&root)
        .canonicalize()
        .map_err(|e| e.to_string())?
        .display()
        .to_string();
    let path = harnix_protocol::default_runtime_dir().map_err(|e| e.to_string())?;
    let mut req = Req {
        workspace_root: root.clone(),
        op: Op::Preview as i32,
        target: target.clone(),
        ..Default::default()
    };
    let action = match command {
        "list" => {
            req.op = Op::List as i32;
            Action::None
        }
        "inspect" => {
            req.op = Op::Inspect as i32;
            Action::None
        }
        "status" => {
            req.op = Op::Status as i32;
            req.request_id = std::mem::take(&mut req.target);
            Action::None
        }
        "update" if args.iter().any(|s| s == "--check") || target.is_empty() => {
            req.op = Op::CheckUpdates as i32;
            Action::None
        }
        "update" => Action::Update,
        "add" | "link" => {
            if target.is_empty() {
                return Err("请指定插件来源".into());
            }
            req.target = argument(args, "--id").unwrap_or_default();
            req.subdir = argument(args, "--subdir").unwrap_or_default();
            req.argument = argument(args, "--version").unwrap_or_default();
            req.source = if target.starts_with("https://")
                || target.starts_with("github:")
                || target.starts_with("registry:")
            {
                target.clone()
            } else {
                Path::new(&target)
                    .canonicalize()
                    .map_err(|e| e.to_string())?
                    .display()
                    .to_string()
            };
            if command == "link" {
                Action::Link
            } else {
                Action::Install
            }
        }
        "remove" => Action::Remove,
        "rollback" => Action::Rollback,
        "enable" => Action::Enable,
        "disable" => Action::Disable,
        "reload" => Action::Reload,
        "grant" | "revoke" => {
            let cap = argument(args, "--capability").ok_or("请提供 --capability <资源.动作>")?;
            req.argument = match argument(args, "--scope") {
                Some(scope) => format!("{cap}@{scope}"),
                None => cap,
            };
            if command == "grant" {
                Action::Grant
            } else {
                Action::Revoke
            }
        }
        "dev" if matches!(target.as_str(), "on" | "off") => {
            req.target.clear();
            if target == "on" {
                Action::DevOn
            } else {
                Action::DevOff
            }
        }
        _ => return Err("未知插件命令，请运行 harnix plugin help".into()),
    };
    req.change = action as i32;
    let (mux, mut ctrl, _, hello) = connect_or_spawn(&path, None)
        .await
        .map_err(|e| e.to_string())?;
    if !hello
        .features
        .iter()
        .any(|s| s == harnix_protocol::FEATURE_PLUGIN_DISTRIBUTION_V1)
    {
        return Err("服务端未启用插件分发".into());
    }
    let mut watch = mux
        .open_stream(StreamKind::Workspace, 0)
        .await
        .map_err(|e| e.to_string())?;
    write_frame(
        &mut watch,
        &WorkspaceRequest {
            workspace_root: root.clone(),
            action: "watch".into(),
            watch_plugins: true,
            ..Default::default()
        },
        &mut Vec::new(),
    )
    .await
    .map_err(|e| e.to_string())?;
    let access = read_frame::<_, WorkspaceAccess>(&mut watch, &mut Vec::new())
        .await
        .map_err(|e| e.to_string())?
        .ok_or("无法订阅工作区")?;
    if !access.error.is_empty() {
        return Err(access.error);
    }
    let mut id = 1;
    if action != Action::None {
        if access.writer_id != access.client_id {
            return Err("当前连接只读，请先取得工作区控制权".into());
        }
        if Path::new(&req.source).is_absolute() {
            req.local_proof = std::fs::read_to_string(path.join("plugin-import.token"))
                .map_err(|e| e.to_string())?
                .trim()
                .into()
        }
        let list = call(
            &mut ctrl,
            &mut id,
            Req {
                workspace_root: root.clone(),
                op: Op::List as i32,
                ..Default::default()
            },
        )
        .await?;
        req.expected_revision = Some(list.revision);
    }
    let preview = loop {
        let r = call(&mut ctrl, &mut id, req.clone()).await?;
        for item in &r.items {
            println!("{item}")
        }
        if let Some(next) = r.next_cursor {
            req.cursor = next
        } else {
            break r;
        }
    };
    if action == Action::None {
        if !preview.state.is_empty() {
            println!("{}", preview.state)
        }
        return Ok(());
    }
    let supplied = argument(args, "--confirm");
    println!("变更摘要 {}", preview.digest);
    if !approved(
        &preview.digest,
        supplied.as_deref(),
        io::stdin().is_terminal(),
    ) {
        call(
            &mut ctrl,
            &mut id,
            Req {
                workspace_root: root,
                op: Op::Cancel as i32,
                ticket: preview.ticket,
                ..Default::default()
            },
        )
        .await?;
        return Err("已取消。非交互执行需要 --confirm <变更摘要>".into());
    }
    let rid = next_request_id();
    println!("请求号 {rid}");
    let result = call(&mut ctrl, &mut id, confirm_request(&root, &rid, &preview)).await;
    match result {
        Ok(r) => {
            println!("{} {}", r.state, r.revision);
            Ok(())
        }
        Err(e) => Err(format!(
            "{e}。可用 harnix plugin status {rid} --workspace {root} 查询，未自动再次提交"
        )),
    }
}

fn author_command(args: &[String]) -> Result<i32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("安装目录无效")?;
    let server = dir.join(if cfg!(windows) {
        "harnixd.exe"
    } else {
        "harnixd"
    });
    let meta = std::fs::symlink_metadata(&server).map_err(|_| "安装目录中没有同版本的 harnixd")?;
    if !meta.is_file() {
        return Err("配套 harnixd 必须是普通文件".into());
    }
    let result = std::process::Command::new(server)
        .arg("--plugin-author")
        .arg(env!("CARGO_PKG_VERSION"))
        .args(args)
        .status()
        .map_err(|e| e.to_string())?;
    Ok(result.code().unwrap_or(1))
}
