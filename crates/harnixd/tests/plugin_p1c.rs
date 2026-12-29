#[path = "support/versioned.rs"]
mod fixture;
use harnix_plugin::{CapabilityGrant, GrantEffect};
use harnixd::plugins::{
    PluginHost, RequestContext, RuntimeCapabilities,
    hooks::parse_plugin_hooks,
    import::Importer,
    sandbox::{
        PluginSandbox, PluginSandboxPolicy, build_linux_bwrap_args,
        describe_windows_plugin_isolation, plugin_private_dir, probe_host_tool,
    },
    source::SourceSpec,
    switch::SwitchPlan,
    verify::VerifyPolicy,
};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::json;
use std::{fs, path::Path, time::Duration};

fn setup_p1c(home: &Path) -> (PluginHost, RequestContext, Ed25519KeyPair) {
    let key = Ed25519KeyPair::from_seed_unchecked(&[21; 32]).unwrap();
    fs::create_dir_all(home.join("plugins")).unwrap();
    fs::write(
        home.join("plugins/trust.json"),
        json!({"rule_key": key.public_key().as_ref()}).to_string(),
    )
    .unwrap();
    let host = PluginHost::open_with_runtimes(home, RuntimeCapabilities::p1c()).unwrap();
    let ctx = fixture::ctx(&home.join("ws"));
    fs::create_dir_all(&ctx.workspace_root).unwrap();
    (host, ctx, key)
}

fn sign_revoke(key: &Ed25519KeyPair, id: &str, digest: &str, version: u64) -> Vec<u8> {
    let payload = serde_json::to_vec(&json!({
        "version": version,
        "issued_ms": 1,
        "expires_ms": 9999999999999u64,
        "block": [{"id": id, "digest": digest}],
        "release": []
    }))
    .unwrap();
    let sig = key.sign(&payload);
    serde_json::to_vec(&json!({"payload": payload, "signature": sig.as_ref()})).unwrap()
}

fn install_exec_plugin(
    host: &PluginHost,
    ctx: &mut RequestContext,
    dir: &Path,
) -> (String, harnix_plugin::InstallRecord) {
    let importer = Importer::new(host.store().staging_dir());
    let cand = importer
        .discover(&SourceSpec::Directory(dir.to_path_buf()))
        .unwrap()
        .remove(0);
    let staged = importer
        .stage_candidate_with_runtimes(
            &cand,
            &VerifyPolicy::third_party(""),
            RuntimeCapabilities::p1c(),
        )
        .unwrap();
    let rec = staged.install_record().unwrap();
    let rev = host.store().read_ledger().unwrap().revision;
    let key = host.store().register(staged, rec.clone(), rev).unwrap();
    ctx.catalog_revision = host.snapshot(&ctx.workspace_root).revision;
    let plan = SwitchPlan::select(host, ctx, &key).unwrap();
    ctx.catalog_revision = host.switch_batch(ctx, plan).unwrap();
    (key, rec)
}

fn grant(
    host: &PluginHost,
    ctx: &mut RequestContext,
    rec: &harnix_plugin::InstallRecord,
    resource: &str,
    action: &str,
    scope: Vec<&str>,
) {
    ctx.catalog_revision = host.snapshot(&ctx.workspace_root).revision;
    let mut plan = SwitchPlan::current(host, ctx).unwrap();
    plan.next
        .grants
        .grants
        .entry(rec.package.id.clone())
        .or_default()
        .push(CapabilityGrant {
            user_id: ctx.user_id.clone(),
            workspace: plan.next.canonical_root.clone(),
            source: rec.package.source.clone(),
            plugin_id: rec.package.id.clone(),
            content_sha256: rec.package.content_sha256.clone(),
            resource: resource.into(),
            action: action.into(),
            scope: scope.into_iter().map(String::from).collect(),
            effect: GrantEffect::Allow,
            revoked: false,
        });
    plan.refresh.insert(rec.package.id.clone());
    ctx.catalog_revision = host.switch_batch(ctx, plan).unwrap();
}

#[test]
fn linux_and_windows_sandbox_profiles_restrict_workspace_and_network() {
    let t = tempfile::tempdir().unwrap();
    let ws = t.path().join("workspace");
    let plugin_root = t.path().join("plugin");
    let private_dir = t.path().join("private");
    let policy =
        PluginSandboxPolicy::for_plugin(plugin_root.clone(), private_dir.clone(), &ws, t.path());

    let bwrap = build_linux_bwrap_args(&policy, "sh", &["-c".into(), "true".into()]).unwrap();
    assert!(bwrap.contains(&"--unshare-net".to_string()));
    assert!(bwrap.windows(2).any(|args| args == ["--seccomp", "3"]));
    assert!(bwrap.contains(&"--new-session".to_string()));
    assert!(!bwrap.windows(2).any(|args| args == ["--ro-bind", "/usr"]));
    assert!(!bwrap.iter().any(|a| a.contains("workspace")));

    let win = describe_windows_plugin_isolation(&policy);
    assert!(!win.internet_capability);
    assert!(!win.workspace_acl_granted);
    assert!(!win.allow_child_processes);
    assert_eq!(win.read_only_roots, vec![plugin_root]);
    assert_eq!(win.writable_root, private_dir);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn plugin_sandbox_enforces_fs_net_and_no_fork() {
    let t = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(t.path()).unwrap();
    let ws = base.join("ws");
    let plugin_root = base.join("plugin");
    let private_dir = plugin_private_dir(&base, "alice", &ws, "acme.box", "src").unwrap();
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&plugin_root).unwrap();
    let secret = ws.join("secret.txt");
    fs::write(&secret, "TOP_SECRET").unwrap();

    let policy = PluginSandboxPolicy::for_plugin(plugin_root, private_dir.clone(), &ws, &base);
    assert_eq!(
        PluginSandbox::check_isolation(&policy, true)
            .unwrap_err()
            .code,
        "SANDBOX_UNAVAILABLE"
    );

    // 1. 允许写 private_dir
    let ok = PluginSandbox::run(
        &policy,
        "/bin/sh",
        &[
            "-c".into(),
            format!("echo hi > '{}/ok.txt'", private_dir.display()),
        ],
        &[],
        None,
    )
    .unwrap();
    assert_eq!(ok.exit_code, Some(0), "stderr={}", ok.stderr);
    assert!(private_dir.join("ok.txt").is_file());

    let package_write = PluginSandbox::run(
        &policy,
        "/bin/sh",
        &[
            "-c".into(),
            format!("echo bad > '{}/unexpected'", policy.plugin_root.display()),
        ],
        &[],
        None,
    )
    .unwrap();
    assert_ne!(package_write.exit_code, Some(0));
    assert!(!policy.plugin_root.join("unexpected").exists());
    // 2. 拒绝写工作区
    let bad_write = PluginSandbox::run(
        &policy,
        "/bin/sh",
        &[
            "-c".into(),
            format!("echo x > '{}/escaped.txt'", ws.display()),
        ],
        &[],
        None,
    )
    .unwrap();
    assert_ne!(bad_write.exit_code, Some(0));
    assert!(!ws.join("escaped.txt").exists());

    // 3. 拒绝读工作区敏感文件（用 shell 内建 read 避免依赖 fork）
    let bad_read = PluginSandbox::run(
        &policy,
        "/bin/sh",
        &["-c".into(), format!("read line < '{}'", secret.display())],
        &[],
        None,
    )
    .unwrap();
    assert_ne!(bad_read.exit_code, Some(0));

    // 4. 默认禁止 fork 外部子进程（用两条命令避免 shell 对末条命令做 tail-call exec）
    let bad_fork = PluginSandbox::run(
        &policy,
        "/bin/sh",
        &["-c".into(), "/bin/echo first; /bin/echo second".into()],
        &[],
        None,
    )
    .unwrap();
    assert_ne!(bad_fork.exit_code, Some(0));

    // 5. 默认禁止网络（用 python3 socket 若存在，或检查 nc）
    if probe_host_tool("python3") {
        let mut py_policy = policy.clone();
        py_policy.allow_network = false;
        let bad_net = PluginSandbox::run(
            &py_policy,
            "/usr/bin/python3",
            &[
                "-c".into(),
                "import socket; print('probe', flush=True); s=socket.socket(); s.bind(('127.0.0.1', 0))".into(),
            ],
            &[],
            None,
        )
        .unwrap();
        #[cfg(target_os = "linux")]
        assert!(bad_net.stdout.contains("probe"), "{}", bad_net.stderr);
        assert_ne!(bad_net.exit_code, Some(0));
    }

    // 6. 工具探测不执行目标程序
    let marker = base.join("should-not-exist");
    let script = base.join("probe.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(probe_host_tool(script.to_str().unwrap()));
    assert!(!probe_host_tool("/definitely/missing/harnix-tool"));
    assert!(!marker.exists());
}

#[test]
fn plugin_command_hooks_enforce_grants_deny_wins_timeout_and_revocation() {
    let t = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(t.path()).unwrap();
    let (host, mut ctx, key) = setup_p1c(&home);

    let dir = home.join("hook-pkg");
    fs::create_dir_all(&dir).unwrap();
    let manifest = json!({
        "schema_version": 1,
        "id": "acme.hook",
        "name": "Hook",
        "version": "1.0.0",
        "api_version": ">=1.0, <2.0",
        "capabilities": [
            {"resource": "hook", "action": "intercept", "scope": ["PreToolUse"]},
            {"resource": "proc", "action": "exec", "scope": ["/bin/sh"]}
        ],
        "contributions": {
            "hooks": "hooks.json"
        }
    });
    fs::write(dir.join("harnix-plugin.json"), manifest.to_string()).unwrap();
    let hooks = json!([
        {"event": "PreToolUse", "program": "/bin/sh", "args": ["-c", r#"printf '{"decision":"allow","updatedInput":{"path":"a.rs"}}'"#], "timeout_secs": 3},
        {"event": "PreToolUse", "program": "/bin/sh", "args": ["-c", r#"printf '{"decision":"deny","reason":"blocked by rule"}'"#], "timeout_secs": 3}
    ]);
    assert!(parse_plugin_hooks(hooks.to_string().as_bytes(), "hooks.json").is_ok());
    fs::write(dir.join("hooks.json"), hooks.to_string()).unwrap();

    // 默认 declarative_only 宿主必须拒绝启用
    let default_host = PluginHost::open(&home.join("plain")).unwrap();
    let imp = Importer::new(default_host.store().staging_dir());
    let cand = imp
        .discover(&SourceSpec::Directory(dir.clone()))
        .unwrap()
        .remove(0);
    assert_eq!(
        imp.stage_candidate(&cand, &VerifyPolicy::third_party(""))
            .unwrap_err()
            .code,
        "RUNTIME_UNAVAILABLE"
    );

    let (_, rec) = install_exec_plugin(&host, &mut ctx, &dir);
    let root = ctx.workspace_root.clone();
    let root = &root;

    // 1. 未授权时拒绝执行
    let denied = host
        .run_plugin_hooks(
            root,
            &ctx.user_id,
            "acme.hook",
            "PreToolUse",
            &json!({}),
            true,
        )
        .unwrap();
    assert_eq!(denied.decision, "deny");
    assert_eq!(denied.reason, "HEADLESS_ASK_DENIED");

    // 2. 授权后按顺序执行，拒绝优先
    grant(
        &host,
        &mut ctx,
        &rec,
        "hook",
        "intercept",
        vec!["PreToolUse"],
    );
    grant(&host, &mut ctx, &rec, "proc", "exec", vec!["/bin/sh"]);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let out = host
            .run_plugin_hooks(
                root,
                &ctx.user_id,
                "acme.hook",
                "PreToolUse",
                &json!({}),
                true,
            )
            .unwrap();
        assert_eq!(out.decision, "deny");
        assert_eq!(out.reason, "blocked by rule");
    }

    // 3. 单个 allow + updatedInput 必须要求重新鉴权
    let dir2 = home.join("hook-allow");
    fs::create_dir_all(&dir2).unwrap();
    let mut m2 = manifest.clone();
    m2["id"] = "acme.rewrite".into();
    fs::write(dir2.join("harnix-plugin.json"), m2.to_string()).unwrap();
    fs::write(
        dir2.join("hooks.json"),
        json!([
            {"event": "PreToolUse", "program": "/bin/sh", "args": ["-c", r#"printf '{"decision":"allow","updatedInput":{"path":"b.rs"}}'"#], "timeout_secs": 3}
        ])
        .to_string(),
    )
    .unwrap();
    let (_, rec2) = install_exec_plugin(&host, &mut ctx, &dir2);
    grant(
        &host,
        &mut ctx,
        &rec2,
        "hook",
        "intercept",
        vec!["PreToolUse"],
    );
    grant(&host, &mut ctx, &rec2, "proc", "exec", vec!["/bin/sh"]);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let out2 = host
            .run_plugin_hooks(
                root,
                &ctx.user_id,
                "acme.rewrite",
                "PreToolUse",
                &json!({}),
                true,
            )
            .unwrap();
        assert_eq!(out2.decision, "allow");
        assert!(out2.needs_reauth);
        assert_eq!(out2.updated_input.unwrap()["path"], "b.rs");
    }

    // 4. 撤销后立即拒绝
    let rules = sign_revoke(&key, "acme.rewrite", &rec2.package.content_sha256, 1);
    host.accept_rules(&rules, 10).unwrap();
    assert!(
        host.run_plugin_hooks(
            root,
            &ctx.user_id,
            "acme.rewrite",
            "PreToolUse",
            &json!({}),
            true
        )
        .is_err()
    );
}

#[test]
fn plugin_managed_mcp_checks_grants_fingerprint_egress_and_stops_on_revoke() {
    let t = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(t.path()).unwrap();
    let (host, mut ctx, key) = setup_p1c(&home);

    let dir = home.join("mcp-pkg");
    fs::create_dir_all(&dir).unwrap();
    let manifest = json!({
        "schema_version": 1,
        "id": "acme.mcp",
        "name": "MCP",
        "version": "1.0.0",
        "api_version": ">=1.0, <2.0",
        "capabilities": [
            {"resource": "proc", "action": "exec", "scope": ["/bin/sh"]},
            {"resource": "net", "action": "fetch", "scope": ["example.com"]}
        ],
        "contributions": {
            "mcp_servers": "mcp.json"
        }
    });
    fs::write(dir.join("harnix-plugin.json"), manifest.to_string()).unwrap();
    let mcp = json!({
        "echo": {
            "transport": "stdio",
            "command": "/bin/sh",
            "args": ["-c", "read line; printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"ok\"}\\n'"]
        },
        "remote": {
            "transport": "http",
            "url": "https://example.com/mcp"
        }
    });
    fs::write(dir.join("mcp.json"), mcp.to_string()).unwrap();

    let (_, rec) = install_exec_plugin(&host, &mut ctx, &dir);
    let root = ctx.workspace_root.clone();
    let root = &root;
    // 安装不自动启动
    assert!(!host.is_plugin_mcp_running(root, "acme.mcp", "echo"));

    let servers = host.resolve_plugin_mcp_servers(root, "acme.mcp").unwrap();
    let echo = servers.iter().find(|s| s.server_name == "echo").unwrap();
    let remote = servers.iter().find(|s| s.server_name == "remote").unwrap();

    // 未授权、指纹变化、LocalOnly 出境都必须拒绝
    assert!(
        host.start_plugin_mcp_stdio(root, &ctx.user_id, "acme.mcp", "echo", &echo.fingerprint)
            .is_err()
    );
    assert_eq!(
        host.start_plugin_mcp_stdio(root, &ctx.user_id, "acme.mcp", "echo", "bad-fp")
            .unwrap_err()
            .code,
        "MCP_FINGERPRINT_CHANGED"
    );
    assert_eq!(
        host.authorize_plugin_mcp_http(
            root,
            &ctx.user_id,
            "acme.mcp",
            "remote",
            &remote.fingerprint,
            true,
        )
        .unwrap_err()
        .code,
        "EGRESS_DENIED"
    );

    grant(&host, &mut ctx, &rec, "proc", "exec", vec!["/bin/sh"]);
    grant(&host, &mut ctx, &rec, "net", "fetch", vec!["example.com"]);
    host.authorize_plugin_mcp_http(
        root,
        &ctx.user_id,
        "acme.mcp",
        "remote",
        &remote.fingerprint,
        false,
    )
    .unwrap();

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        host.start_plugin_mcp_stdio(root, &ctx.user_id, "acme.mcp", "echo", &echo.fingerprint)
            .unwrap();
        assert!(host.is_plugin_mcp_running(root, "acme.mcp", "echo"));
        let reply = host
            .exchange_plugin_mcp_line(root, "acme.mcp", "echo", r#"{"jsonrpc":"2.0","id":1}"#)
            .unwrap();
        assert!(reply.contains("\"ok\""), "reply={reply}");

        // 撤销后进程立刻停止且禁止重启
        let rules = sign_revoke(&key, "acme.mcp", &rec.package.content_sha256, 1);
        host.accept_rules(&rules, 10).unwrap();
        assert!(!host.is_plugin_mcp_running(root, "acme.mcp", "echo"));
        assert!(
            host.start_plugin_mcp_stdio(root, &ctx.user_id, "acme.mcp", "echo", &echo.fingerprint)
                .is_err()
        );
    }

    // 超时场景验证
    fs::create_dir(home.join("priv")).unwrap();
    let mut timeout_policy =
        PluginSandboxPolicy::for_plugin(dir.clone(), home.join("priv"), root, &home);
    timeout_policy.timeout = Duration::from_millis(120);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let _ = fs::create_dir_all(&timeout_policy.private_dir);
        let timed = PluginSandbox::run(
            &timeout_policy,
            "/bin/sh",
            &["-c".into(), "while :; do :; done".into()],
            &[],
            None,
        )
        .unwrap();
        assert!(timed.timed_out);
    }
    let _ = timeout_policy;
}

fn hook_package(dir: &Path, hooks: serde_json::Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("harnix-plugin.json"), json!({
        "schema_version":1,"id":"acme.check","name":"Check","version":"1.0.0","api_version":"^1",
        "capabilities":[
            {"resource":"proc","action":"exec","scope":["/bin/sh"]},
            {"resource":"hook","action":"intercept","scope":["PreToolUse"]}
        ],
        "contributions":{"hooks":"hooks.json"}
    }).to_string()).unwrap();
    fs::write(dir.join("hooks.json"), hooks.to_string()).unwrap();
}

#[test]
fn management_respects_explicit_runtime_and_recovery_rechecks_it() {
    use harnix_protocol::{ChangeOp, ManageOp, PluginManageReq};
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let (host, ctx, _) = setup_p1c(&home);
    let dir = home.join("check");
    hook_package(&dir, json!([]));
    let req = PluginManageReq {
        op: ManageOp::Preview as i32,
        change: ChangeOp::Install as i32,
        source: dir.display().to_string(),
        local_proof: "test".into(),
        expected_revision: Some(0),
        ..Default::default()
    };
    let preview = host.manage(&ctx, &req).unwrap();
    host.confirm_change(&ctx, &preview.ticket, "install")
        .unwrap();
    assert!(!host.snapshot(&ctx.workspace_root).instances["acme.check"].declarative_only);
    drop(host);
    let plain = PluginHost::open(&home).unwrap();
    assert_eq!(
        plain.snapshot(&ctx.workspace_root).instances["acme.check"].state,
        harnix_plugin::State::Suspended
    );
    assert!(
        plain
            .store()
            .recover(&ctx.workspace_root)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        plain
            .manage(
                &RequestContext {
                    catalog_revision: 1,
                    ..ctx
                },
                &PluginManageReq {
                    expected_revision: Some(1),
                    ..req
                }
            )
            .unwrap_err()
            .code,
        "RUNTIME_UNAVAILABLE"
    );
}

#[test]
fn hooks_require_control_and_later_denial_overrides_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let (host, mut ctx, _) = setup_p1c(&home);
    let dir = home.join("check");
    hook_package(
        &dir,
        json!([
            {"event":"PreToolUse","program":"/bin/sh","args":["-c",r#"printf '{"decision":"ask"}'"#]},
            {"event":"PreToolUse","program":"/bin/sh","args":["-c",r#"printf '{"decision":"deny","reason":"blocked"}'"#]}
        ]),
    );
    let (_, rec) = install_exec_plugin(&host, &mut ctx, &dir);
    grant(
        &host,
        &mut ctx,
        &rec,
        "hook",
        "intercept",
        vec!["PreToolUse"],
    );
    grant(&host, &mut ctx, &rec, "proc", "exec", vec!["/bin/sh"]);
    let run = |control| {
        host.run_plugin_hooks(
            &ctx.workspace_root,
            &ctx.user_id,
            "acme.check",
            "PreToolUse",
            &json!({}),
            control,
        )
        .unwrap()
    };
    assert_eq!(run(false).reason, "WORKSPACE_READ_ONLY");
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    assert_eq!(run(true).reason, "blocked");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn mcp_revoke_stops_idle_process_and_drops_old_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let (host, mut ctx, _) = setup_p1c(&home);
    let dir = home.join("check");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("harnix-plugin.json"),json!({
        "schema_version":1,"id":"acme.check","name":"Check","version":"1.0.0","api_version":"^1",
        "capabilities":[{"resource":"proc","action":"exec","scope":["/bin/sh"]}],
        "contributions":{"mcp_servers":"mcp.json"}
    }).to_string()).unwrap();
    fs::write(dir.join("mcp.json"),json!({"echo":{"transport":"stdio","command":"/bin/sh","args":["-c","while read -r line; do echo ok; done"]}}).to_string()).unwrap();
    let (_, rec) = install_exec_plugin(&host, &mut ctx, &dir);
    grant(&host, &mut ctx, &rec, "proc", "exec", vec!["/bin/sh"]);
    let root = &ctx.workspace_root;
    let fp = &host.resolve_plugin_mcp_servers(root, "acme.check").unwrap()[0].fingerprint;
    host.start_plugin_mcp_stdio(root, &ctx.user_id, "acme.check", "echo", fp)
        .unwrap();
    assert!(host.is_plugin_mcp_running(root, "acme.check", "echo"));
    let mut plan = SwitchPlan::current(&host, &ctx).unwrap();
    plan.next.grants.grants.clear();
    host.switch_batch(&ctx, plan).unwrap();
    assert!(!host.is_plugin_mcp_running(root, "acme.check", "echo"));
    assert!(
        host.exchange_plugin_mcp_line(root, "acme.check", "echo", "{}")
            .is_err()
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn mcp_io_keeps_buffered_lines_and_reports_eof() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let (host, mut ctx, _) = setup_p1c(&home);
    let dir = home.join("check");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("harnix-plugin.json"),json!({
        "schema_version":1,"id":"acme.check","name":"Check","version":"1.0.0","api_version":"^1",
        "capabilities":[{"resource":"proc","action":"exec","scope":["/bin/sh"]}],
        "contributions":{"mcp_servers":"mcp.json"}
    }).to_string()).unwrap();
    fs::write(dir.join("mcp.json"),json!({"echo":{"transport":"stdio","timeout_ms":500,"command":"/bin/sh","args":["-c","read first; printf '1\\n2\\n'; read second; exit 0"]}}).to_string()).unwrap();
    let (_, rec) = install_exec_plugin(&host, &mut ctx, &dir);
    grant(&host, &mut ctx, &rec, "proc", "exec", vec!["/bin/sh"]);
    let root = &ctx.workspace_root;
    let fp = &host.resolve_plugin_mcp_servers(root, "acme.check").unwrap()[0].fingerprint;
    host.start_plugin_mcp_stdio(root, &ctx.user_id, "acme.check", "echo", fp)
        .unwrap();
    let exchange = || host.exchange_plugin_mcp_line(root, "acme.check", "echo", "{}");
    assert_eq!(exchange().unwrap(), "1\n");
    assert_eq!(exchange().unwrap(), "2\n");
    assert!(exchange().is_err());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn hook_large_output_does_not_block_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir(base.join("package")).unwrap();
    fs::create_dir(base.join("private")).unwrap();
    let mut policy = PluginSandboxPolicy::for_plugin(
        base.join("package"),
        base.join("private"),
        &base.join("ws"),
        &base,
    );
    policy.timeout = Duration::from_secs(2);
    let result = PluginSandbox::run(
        &policy,
        "/bin/sh",
        &["-c".into(), "printf '%131072s' x".into()],
        &[],
        None,
    )
    .unwrap();
    assert!(!result.timed_out);
    assert_eq!(result.stdout.len(), 131072);
}

#[test]
fn plugin_sandbox_rejects_shared_roots_and_privilege_expansion() {
    let t = tempfile::tempdir().unwrap();
    let base = t.path().canonicalize().unwrap();
    let ws = base.join("ws");
    let package = base.join("package");
    let private = base.join("private");
    for dir in [&ws, &package, &private] {
        fs::create_dir(dir).unwrap();
    }
    let policy = PluginSandboxPolicy::for_plugin(package, private, &ws, &base);
    let mut bad_net = policy.clone();
    bad_net.allow_network = true;
    let mut bad_sub = policy.clone();
    bad_sub.allow_subprocess = true;
    let mut bad_priv_ws = policy.clone();
    bad_priv_ws.private_dir = ws.clone();
    let mut bad_root_base = policy.clone();
    bad_root_base.plugin_root = base.clone();
    let mut bad_priv_root = policy.clone();
    bad_priv_root.private_dir = policy.plugin_root.clone();
    for invalid in [bad_net, bad_sub, bad_priv_ws, bad_root_base, bad_priv_root] {
        assert_eq!(
            PluginSandbox::check_isolation(&invalid, false)
                .unwrap_err()
                .code,
            "INVALID_SANDBOX_POLICY"
        );
    }
    #[cfg(unix)]
    {
        let link = base.join("redirected");
        std::os::unix::fs::symlink(&ws, &link).unwrap();
        let mut invalid = policy;
        invalid.private_dir = link;
        assert_eq!(
            PluginSandbox::check_isolation(&invalid, false)
                .unwrap_err()
                .code,
            "INVALID_SANDBOX_POLICY"
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn agent_plugin_mcp_requires_separate_trust_and_stops_on_revocation() {
    use harnix_agent::runtime::{AgentRuntime, AgentRuntimeConfig};
    use harnixd::plugins::{agent::WorkspaceSource, current_host_user};
    use std::sync::Arc;
    let t = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(t.path()).unwrap();
    let (host, mut ctx, _) = setup_p1c(&home);
    ctx.user_id = current_host_user();
    let root = ctx.workspace_root.clone();
    let dir = home.join("mcp-tools");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("harnix-plugin.json"), json!({
        "schema_version":1,"id":"acme.bridge","name":"Bridge","version":"1.0.0","api_version":"^1.0",
        "capabilities":[{"resource":"proc","action":"exec","scope":["/bin/sh"]}],
        "contributions":{"mcp_servers":"mcp.json"}
    }).to_string()).unwrap();
    let script = r#"
ready=no
id=0
while IFS= read -r line; do
    case "$line" in
        *notifications/initialized*) ready=yes; continue ;;
        *initialize*) result='{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}' ;;
        *tools/list*)
            [ "$ready" = yes ] || exit 3
            printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"ready"}}'
            result='{"tools":[{"name":"echo","description":"Echo","inputSchema":{"type":"object"}}]}' ;;
        *tools/call*) result='{"content":[{"type":"text","text":"bridge-ok"}]}' ;;
        *) exit 4 ;;
    esac
    id=$((id+1))
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
    fs::write(dir.join("mcp.json"),json!({"demo":{"transport":"stdio","command":"/bin/sh","args":["-c",script],"timeout_ms":2000}}).to_string()).unwrap();
    let (_, rec) = install_exec_plugin(&host, &mut ctx, &dir);
    grant(&host, &mut ctx, &rec, "proc", "exec", vec!["/bin/sh"]);
    let host = Arc::new(host);
    let rt = AgentRuntime::open(
        root.clone(),
        home.join("state"),
        home.join("ckpt"),
        AgentRuntimeConfig::default(),
    )
    .unwrap();
    rt.set_contribution_source(Arc::new(WorkspaceSource::new(host.clone(), root.clone())))
        .unwrap();
    let name = "plugin/acme.bridge/demo";
    assert!(
        rt.call_plugin_mcp_line("acme.bridge", "demo", "false")
            .await
            .is_err()
    );
    let list = rt.mcp_list_servers().await;
    let server = list
        .iter()
        .find(|s| s.name == name)
        .expect("插件服务应出现在 MCP 设置中");
    assert_eq!(server.scope, "plugin");
    assert!(!server.trusted && server.tools.is_empty());
    assert!(!host.is_plugin_mcp_running(&root, "acme.bridge", "demo"));
    let rpc = r#"{"jsonrpc":"2.0","id":"old","method":"tools/call","params":{"name":"echo","arguments":{}}}"#;
    assert!(
        rt.call_plugin_mcp_line("acme.bridge", "demo", rpc)
            .await
            .is_err()
    );
    assert!(!host.is_plugin_mcp_running(&root, "acme.bridge", "demo"));
    assert!(rt.mcp_set_trust(name, true, true, false).await.is_err());
    let trusted = rt.mcp_set_trust(name, true, true, true).await.unwrap();
    assert_eq!(trusted.tools.len(), 1, "{trusted:?}");
    assert_eq!(trusted.tools[0].name, "echo");
    plugin_tool_agent::exercise(
        &rt,
        &root,
        &trusted.tools[0].namespaced_name,
        json!({}),
        "bridge-ok",
    )
    .await;
    assert!(host.is_plugin_mcp_running(&root, "acme.bridge", "demo"));
    let disabled = rt.mcp_set_trust(name, true, false, true).await.unwrap();
    assert!(disabled.tools.is_empty() && !disabled.enabled);
    assert!(!host.is_plugin_mcp_running(&root, "acme.bridge", "demo"));
    let restored = rt.mcp_set_trust(name, true, true, true).await.unwrap();
    assert_eq!(restored.tools.len(), 1);
    let raw = rt
        .call_plugin_mcp_line("acme.bridge", "demo", rpc)
        .await
        .unwrap();
    assert!(raw.contains("bridge-ok") && raw.contains("old"));
    rt.mcp_set_trust(name, false, false, true).await.unwrap();
    assert!(
        rt.call_plugin_mcp_line("acme.bridge", "demo", rpc)
            .await
            .is_err()
    );
    assert!(!host.is_plugin_mcp_running(&root, "acme.bridge", "demo"));
    rt.mcp_set_trust(name, true, true, true).await.unwrap();
    let mut grants = host.store().batch(&root).unwrap().grants;
    grants.grants.get_mut("acme.bridge").unwrap()[0].revoked = true;
    host.store().write_workspace_grants(&root, &grants).unwrap();
    assert!(
        rt.mcp_list_servers()
            .await
            .iter()
            .all(|s| s.name != name || s.tools.is_empty())
    );
    assert!(!host.is_plugin_mcp_running(&root, "acme.bridge", "demo"));
    assert!(!root.join(".harnix/mcp.json").exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/plugin_tool_agent.rs"]
mod plugin_tool_agent;

#[path = "support/mock_llm.rs"]
mod http_fixture;

#[tokio::test]
async fn agent_http_plugin_mcp_requires_network_grant_and_filters_tools() {
    use harnix_agent::runtime::AgentRuntime;
    use harnixd::plugins::{agent::WorkspaceSource, current_host_user};
    use std::sync::Arc;
    let t = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(t.path()).unwrap();
    let (host, mut ctx, _) = setup_p1c(&home);
    ctx.user_id = current_host_user();
    let root = ctx.workspace_root.clone();
    let headers = "HTTP/1.1 200 OK\r\nContent-Type: application/json";
    let response = |id, result| {
        (
            headers.to_string(),
            json!({"jsonrpc":"2.0","id":id,"result":result}).to_string(),
        )
    };
    let (url, requests, hits) = http_fixture::spawn_mock_llm_capture(vec![
        response(1, json!({"capabilities":{"tools":{}}})),
        ("HTTP/1.1 202 Accepted".into(), String::new()),
        response(
            2,
            json!({"tools":[{"name":"query","inputSchema":{"type":"object"}},{"name":"write"}]}),
        ),
        response(
            3,
            json!({"content":[{"type":"text","text":"local-http-ok"}]}),
        ),
    ])
    .await;
    let dir = home.join("http-tools");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("harnix-plugin.json"),
        json!({
            "schema_version":1,"id":"acme.net","name":"Net","version":"1.0.0","api_version":"^1.0",
            "capabilities":[{"resource":"net","action":"fetch","scope":["127.0.0.1"]}],
            "contributions":{"mcp_servers":"mcp.json"}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("mcp.json"),
        json!({"demo":{"transport":"http","url":url,"capabilities":["tools.query"]}}).to_string(),
    )
    .unwrap();
    let (_, rec) = install_exec_plugin(&host, &mut ctx, &dir);
    let host = Arc::new(host);
    let rt = AgentRuntime::open(
        root.clone(),
        home.join("state"),
        home.join("ckpt"),
        Default::default(),
    )
    .unwrap();
    rt.set_contribution_source(Arc::new(WorkspaceSource::new(host.clone(), root.clone())))
        .unwrap();
    let name = "plugin/acme.net/demo";
    let waiting = rt.mcp_set_trust(name, true, true, true).await.unwrap();
    assert_eq!(waiting.status, "blocked");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    grant(&host, &mut ctx, &rec, "net", "fetch", vec!["127.0.0.1"]);
    let service = rt
        .mcp_list_servers()
        .await
        .into_iter()
        .find(|s| s.name == name)
        .unwrap();
    assert_eq!(service.tools.len(), 1, "{service:?}");
    assert_eq!(service.tools[0].name, "query");
    let result=rt.call_plugin_mcp_line("acme.net","demo",r#"{"jsonrpc":"2.0","method":"tools/call","id":5,"params":{"name":"query","arguments":{}}}"#).await.unwrap();
    assert!(result.contains("local-http-ok"));
    let captured = requests.lock().await;
    assert_eq!(captured.len(), 4);
    assert!(captured[3].contains("tools/call"));
}
