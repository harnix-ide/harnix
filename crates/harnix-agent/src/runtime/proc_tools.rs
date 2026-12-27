//! 沙箱命令执行、权限策略装配与持久化后台进程控制工具（从 `runtime.rs` 拆分）。

use super::*;

impl AgentRuntime {
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(super) async fn tool_proc_exec(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        timeout: Option<Duration>,
        cancel_flag: Option<Arc<AtomicBool>>,
    ) -> ToolExecutionRecord {
        self.tool_proc_exec_in(
            task_id,
            session_id,
            call_id,
            program,
            cmd_args,
            "",
            cfg,
            proxy_port,
            timeout,
            cancel_flag,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prepare_sandbox_command_policy(
        &self,
        tool_name: &str,
        task_id: &str,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        rel_cwd: &str,
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        auto_allow_grants: bool,
    ) -> PreparedCommand {
        if program.trim().is_empty() {
            return PreparedCommand::Rejected(ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: tool_name.to_string(),
                arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                output: "可执行程序名 program 不能为空".to_string(),
                is_error: true,
                sandbox_backend: None,
                exit_code: Some(126),
            });
        }
        let cwd_trimmed = rel_cwd.trim().replace('\\', "/");
        let exec_cwd = if cwd_trimmed.is_empty() || cwd_trimmed == "." {
            self.workspace_canon.clone()
        } else if cwd_trimmed.starts_with('/')
            || cwd_trimmed.contains("..")
            || cwd_trimmed == ".git"
            || cwd_trimmed.starts_with(".git/")
        {
            return PreparedCommand::Rejected(ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: tool_name.to_string(),
                arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                output: format!("非法执行目录 cwd: `{cwd_trimmed}`（仅支持工作区内相对子目录）"),
                is_error: true,
                sandbox_backend: None,
                exit_code: Some(126),
            });
        } else {
            match ensure_inside_workspace(&self.workspace_canon, Path::new(&cwd_trimmed)) {
                Some(p) if p.is_dir() => p,
                _ => {
                    return PreparedCommand::Rejected(ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                        output: format!("权限拒绝：执行目录 `{cwd_trimmed}` 越出工作区或不是目录"),
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: Some(126),
                    });
                }
            }
        };
        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let ws_str = self.workspace_canon.display().to_string();
        let decision = {
            let mut grants = self.grants.lock().await;
            let req_count = grants.requested_count(task_id);
            let dec = evaluate_command(
                program,
                &arg_refs,
                &ws_str,
                &cfg.permission_rules,
                &grants.active,
                req_count,
                cfg.max_grants_per_task,
                now_unix_ms(),
            );
            if !auto_allow_grants
                && matches!(
                    dec,
                    CommandDecision::NeedsGrant {
                        budget_exhausted: false,
                        ..
                    }
                )
            {
                grants.record_request(task_id);
            }
            dec
        };

        match decision {
            CommandDecision::HardDenied {
                matched_layer,
                reason,
            } => PreparedCommand::Rejected(ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: tool_name.to_string(),
                arguments: json!({ "program": program, "args": cmd_args }),
                output: format!("命令被拒绝 [{matched_layer}]: {reason}"),
                is_error: true,
                sandbox_backend: None,
                exit_code: Some(126),
            }),
            CommandDecision::NeedsGrant {
                profile,
                reason,
                budget_exhausted,
            } if !auto_allow_grants => {
                if budget_exhausted {
                    return PreparedCommand::Rejected(ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: json!({ "program": program, "args": cmd_args }),
                        output: format!(
                            "已达到单任务授权申请上限（{} 次），无法再申请画像 {}: {reason}",
                            cfg.max_grants_per_task,
                            profile.as_str()
                        ),
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: Some(126),
                    });
                }
                let req_id = format!("grantreq-{}-{}", now_unix_ms(), call_id);
                let cmd_preview = format!("{} {}", program, cmd_args.join(" "));
                let payload = format!("grant|{}|{}|{}", req_id, profile.as_str(), cmd_preview);
                let (token, exp) = self.token_mgr.lock().await.issue(
                    task_id,
                    &req_id,
                    payload.as_bytes(),
                    300_000,
                );
                let pending = PendingGrantRequest {
                    request_id: req_id.clone(),
                    task_id: task_id.to_string(),
                    profile,
                    reason: reason.clone(),
                    command_preview: cmd_preview,
                    approval_token: token,
                    expires_at_ms: exp,
                    status: "pending".to_string(),
                };
                self.pending_grants.lock().await.push(pending.clone());
                self.emit_event(
                    task_id,
                    "grant_requested",
                    &format!("申请授权画像 {}: {reason}", profile.display_title()),
                    &serde_json::to_value(&pending).unwrap_or_default(),
                );
                PreparedCommand::Rejected(ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: tool_name.to_string(),
                    arguments: json!({ "program": program, "args": cmd_args }),
                    output: format!(
                        "命令暂停等待授权 [grant_req_id={req_id}]：{reason}。请在审批面板批准 `{}` 授权画像后重试。",
                        profile.as_str()
                    ),
                    is_error: true,
                    sandbox_backend: None,
                    exit_code: Some(126),
                })
            }
            CommandDecision::NeedsGrant {
                profile, reason, ..
            } => {
                let _ = self.audit.lock().await.append(
                    "command_auto_allowed_full_mode",
                    task_id,
                    json!({
                        "program": program,
                        "args": cmd_args,
                        "profile": profile.as_str(),
                        "reason": reason,
                    }),
                );
                let now_ms = now_unix_ms();
                let (mut has_test_scratch, mut has_build_network) = {
                    let grants = self.grants.lock().await;
                    (
                        grants
                            .active
                            .iter()
                            .any(|g| g.is_valid_at(&ws_str, GrantProfile::TestScratch, now_ms)),
                        grants
                            .active
                            .iter()
                            .any(|g| g.is_valid_at(&ws_str, GrantProfile::BuildNetwork, now_ms)),
                    )
                };
                if profile == GrantProfile::TestScratch {
                    has_test_scratch = true;
                }
                if profile == GrantProfile::BuildNetwork {
                    has_build_network = true;
                }
                self.build_ready_sandbox_command(
                    exec_cwd,
                    ws_str,
                    program,
                    &arg_refs,
                    cfg,
                    proxy_port,
                    has_test_scratch,
                    has_build_network,
                )
                .await
            }
            CommandDecision::AllowDefault { .. } | CommandDecision::AllowByGrant { .. } => {
                let now_ms = now_unix_ms();
                let (has_test_scratch, has_build_network) = {
                    let grants = self.grants.lock().await;
                    (
                        grants
                            .active
                            .iter()
                            .any(|g| g.is_valid_at(&ws_str, GrantProfile::TestScratch, now_ms)),
                        grants
                            .active
                            .iter()
                            .any(|g| g.is_valid_at(&ws_str, GrantProfile::BuildNetwork, now_ms)),
                    )
                };
                self.build_ready_sandbox_command(
                    exec_cwd,
                    ws_str,
                    program,
                    &arg_refs,
                    cfg,
                    proxy_port,
                    has_test_scratch,
                    has_build_network,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn build_ready_sandbox_command(
        &self,
        exec_cwd: PathBuf,
        ws_str: String,
        program: &str,
        arg_refs: &[&str],
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        has_test_scratch: bool,
        has_build_network: bool,
    ) -> PreparedCommand {
        let mut effective_proxy_port = proxy_port;
        if has_build_network && effective_proxy_port.is_none() {
            effective_proxy_port = self.ensure_proxy(true).await.ok().map(|p| p.tcp_port());
        }

        let mut policy = SandboxPolicy::default_for_workspace(
            self.workspace_canon.clone(),
            self.scratch_dir.clone(),
        );
        if has_test_scratch {
            let test_tmp = self.scratch_dir.join("test-tmp");
            let _ = fs::create_dir_all(&test_tmp);
            policy.extra_env.push((
                "HARNIX_TEST_SCRATCH".to_string(),
                test_tmp.to_string_lossy().into_owned(),
            ));
            policy.extra_env.push((
                "HARNIX_GRANT_PROFILE".to_string(),
                GrantProfile::TestScratch.as_str().to_string(),
            ));
        }
        if has_build_network {
            policy.extra_env.push((
                "HARNIX_GRANT_PROFILE".to_string(),
                GrantProfile::BuildNetwork.as_str().to_string(),
            ));
        }
        policy.proxy_port = effective_proxy_port;
        if let Some(p) = effective_proxy_port
            && !crate::sandbox::policy::offline_cargo(program, arg_refs)
        {
            let proxy_url = format!("http://127.0.0.1:{p}");
            policy
                .extra_env
                .push(("HARNIX_PROXY_URL".to_string(), proxy_url.clone()));
            policy.extra_env.push(("HTTP_PROXY".to_string(), proxy_url));
            let cargo_home = self.scratch_dir.join("cargo-home");
            let _ = fs::create_dir_all(&cargo_home);
            let _ = fs::write(
                cargo_home.join("config.toml"),
                format!(
                    "[source.crates-io]\nreplace-with = \"harnix-proxy\"\n\n[source.harnix-proxy]\nregistry = \"sparse+http://127.0.0.1:{p}/index/\"\n"
                ),
            );
            policy.extra_env.push((
                "CARGO_HOME".to_string(),
                cargo_home.to_string_lossy().into_owned(),
            ));
        }

        let backend = self
            .sandbox_override
            .clone()
            .unwrap_or_else(|| Arc::from(default_sandbox_backend()));
        let backend_name = backend.name().to_string();
        let degrade = cfg.degrade_policy;
        PreparedCommand::Ready {
            exec_cwd,
            ws_str,
            policy,
            backend,
            backend_name,
            degrade,
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub(super) async fn tool_proc_exec_in(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        rel_cwd: &str,
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        timeout: Option<Duration>,
        cancel_flag: Option<Arc<AtomicBool>>,
    ) -> ToolExecutionRecord {
        self.tool_proc_exec_in_with_grant(
            task_id,
            session_id,
            call_id,
            program,
            cmd_args,
            rel_cwd,
            cfg,
            proxy_port,
            timeout,
            cancel_flag,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_proc_exec_in_with_grant(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        rel_cwd: &str,
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        timeout: Option<Duration>,
        cancel_flag: Option<Arc<AtomicBool>>,
        auto_allow_grants: bool,
    ) -> ToolExecutionRecord {
        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let (exec_cwd, ws_str, policy, backend, backend_name, degrade) = match self
            .prepare_sandbox_command_policy(
                "proc_exec",
                task_id,
                call_id,
                program,
                cmd_args,
                rel_cwd,
                cfg,
                proxy_port,
                auto_allow_grants,
            )
            .await
        {
            PreparedCommand::Ready {
                exec_cwd,
                ws_str,
                policy,
                backend,
                backend_name,
                degrade,
            } => (exec_cwd, ws_str, policy, backend, backend_name, degrade),
            PreparedCommand::Rejected(rec) => return rec,
        };
        let executable = program.to_owned();
        let args = cmd_args.to_vec();

        let tx_for_cb = self.events_tx.clone();
        let tid_for_cb = task_id.to_string();
        let sid_for_cb = session_id.unwrap_or("").to_string();
        let cid_for_cb = call_id.to_string();
        let last_emit = Arc::new(std::sync::Mutex::new((Instant::now(), String::new())));
        let last_emit_final = Arc::clone(&last_emit);
        let on_output: CommandOutputCallback = Arc::new(move |stream, chunk| {
            if chunk.is_empty() {
                return;
            }
            let flush = {
                let mut guard = last_emit.lock().unwrap_or_else(|e| e.into_inner());
                guard.1.push_str(chunk);
                if guard.1.len() >= 1024 || guard.0.elapsed() >= Duration::from_millis(200) {
                    guard.0 = Instant::now();
                    Some(std::mem::take(&mut guard.1))
                } else {
                    None
                }
            };
            if let Some(delta) = flush {
                let _ = tx_for_cb.send(AgentEvent {
                    task_id: tid_for_cb.clone(),
                    kind: "tool_output_delta".to_string(),
                    delta,
                    detail_json: json!({
                        "session_id": sid_for_cb,
                        "call_id": cid_for_cb,
                        "stream": stream,
                    })
                    .to_string(),
                    timestamp_ms: now_unix_ms(),
                });
            }
        });
        let run_opts = CommandRunOptions {
            timeout,
            cancel_flag,
            on_output: Some(on_output),
        };
        // 运行构建或测试时，控制通道仍要能接收停止请求与实时输出。
        let res = tokio::task::spawn_blocking(move || {
            let refs: Vec<_> = args.iter().map(String::as_str).collect();
            run_with_degrade_gate_with_options(
                backend.as_ref(),
                degrade,
                &policy,
                &exec_cwd,
                &executable,
                &refs,
                &run_opts,
            )
        })
        .await
        .unwrap_or_else(|e| Err(crate::sandbox::SandboxError::Io(io::Error::other(e))));

        let leftover = {
            let mut guard = last_emit_final.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut guard.1)
        };
        if !leftover.is_empty() {
            let _ = self.events_tx.send(AgentEvent {
                task_id: task_id.to_string(),
                kind: "tool_output_delta".to_string(),
                delta: leftover,
                detail_json: json!({
                    "session_id": session_id.unwrap_or(""),
                    "call_id": call_id,
                    "stream": "mixed",
                })
                .to_string(),
                timestamp_ms: now_unix_ms(),
            });
        }

        match res {
            Ok(out) => {
                let status_line = if out.cancelled {
                    "status=cancelled (命令已被用户中断)\n".to_string()
                } else if out.timed_out {
                    format!(
                        "status=timed_out (命令超过 {} 秒已终止)\n",
                        timeout.map_or(0, |d| d.as_secs())
                    )
                } else {
                    String::new()
                };
                let raw_combined = format!(
                    "{status_line}exit_code={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                    out.exit_code, out.stdout, out.stderr
                );
                let mut combined = truncate_command_output(&raw_combined, 8 * 1024, 16 * 1024);
                if !out.cancelled
                    && !out.timed_out
                    && out.exit_code != 0
                    && let Some(guidance) = self
                        .maybe_record_sandbox_denial_upgrade(
                            task_id,
                            &ws_str,
                            program,
                            &arg_refs,
                            out.exit_code,
                            &out.stderr,
                            cfg.max_grants_per_task,
                        )
                        .await
                {
                    combined.push_str(&guidance);
                }
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_exec".to_string(),
                    arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                    output: combined,
                    is_error: out.exit_code != 0 || out.timed_out || out.cancelled,
                    sandbox_backend: Some(backend_name),
                    exit_code: Some(out.exit_code),
                }
            }
            Err(err) => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_exec".to_string(),
                arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                output: format!("沙箱执行失败: {err}"),
                is_error: true,
                sandbox_backend: Some(backend_name),
                exit_code: Some(125),
            },
        }
    }

    pub(super) async fn prune_and_count_active_bg_procs(&self) -> usize {
        let records: Vec<Arc<BgProcRecord>> =
            self.bg_procs.lock().await.values().cloned().collect();
        let active_ids = tokio::task::spawn_blocking(move || {
            let mut active = 0usize;
            let mut exited: Vec<(u64, String)> = Vec::new();
            for rec in records {
                if rec.is_running() {
                    active += 1;
                } else {
                    let ts = *rec.finished_at_ms.lock().unwrap_or_else(|e| e.into_inner());
                    exited.push((ts.unwrap_or(0), rec.bg_id.clone()));
                }
            }
            (active, exited)
        })
        .await
        .unwrap_or((0, Vec::new()));

        let (active_count, mut exited) = active_ids;
        const MAX_EXITED_RETAINED: usize = 16;
        if exited.len() > MAX_EXITED_RETAINED {
            exited.sort_by_key(|(ts, _)| *ts);
            let remove_count = exited.len() - MAX_EXITED_RETAINED;
            let mut map = self.bg_procs.lock().await;
            for (_, id) in exited.into_iter().take(remove_count) {
                map.remove(&id);
            }
        }
        active_count
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub(super) async fn tool_proc_start(
        &self,
        task_id: &str,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        rel_cwd: &str,
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        timeout: Duration,
    ) -> ToolExecutionRecord {
        self.tool_proc_start_with_grant(
            task_id, call_id, program, cmd_args, rel_cwd, cfg, proxy_port, timeout, false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_proc_start_with_options(
        &self,
        task_id: &str,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        rel_cwd: &str,
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        timeout: Duration,
        auto_allow_grants: bool,
        interactive: bool,
        emit_started_event: bool,
    ) -> ToolExecutionRecord {
        const MAX_ACTIVE_BG_PROCS: usize = 4;
        let active_count = self.prune_and_count_active_bg_procs().await;
        if active_count >= MAX_ACTIVE_BG_PROCS {
            return ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_start".to_string(),
                arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                output: format!(
                    "后台运行中的沙箱进程已达上限（{MAX_ACTIVE_BG_PROCS} 个），请先用 proc_stop 停止不需要的进程。"
                ),
                is_error: true,
                sandbox_backend: None,
                exit_code: None,
            };
        }

        let (exec_cwd, _ws_str, mut policy, backend, backend_name, degrade) = match self
            .prepare_sandbox_command_policy(
                "proc_start",
                task_id,
                call_id,
                program,
                cmd_args,
                rel_cwd,
                cfg,
                proxy_port,
                auto_allow_grants,
            )
            .await
        {
            PreparedCommand::Ready {
                exec_cwd,
                ws_str,
                policy,
                backend,
                backend_name,
                degrade,
            } => (exec_cwd, ws_str, policy, backend, backend_name, degrade),
            PreparedCommand::Rejected(rec) => return rec,
        };
        policy.interactive_stdin = interactive;

        let executable = program.to_owned();
        let args = cmd_args.to_vec();
        let spawn_res = tokio::task::spawn_blocking(move || {
            let refs: Vec<_> = args.iter().map(String::as_str).collect();
            spawn_background_with_degrade_gate(
                backend.as_ref(),
                degrade,
                &policy,
                &exec_cwd,
                &executable,
                &refs,
                timeout,
            )
        })
        .await
        .unwrap_or_else(|e| Err(crate::sandbox::SandboxError::Io(io::Error::other(e))));

        match spawn_res {
            Ok(proc) => {
                let seq = self
                    .bg_counter
                    .fetch_add(1, Ordering::SeqCst)
                    .saturating_add(1);
                let bg_id = format!("bg-{seq}");
                let pid = proc.pid();
                let preview = if cmd_args.is_empty() {
                    program.to_string()
                } else {
                    format!("{program} {}", cmd_args.join(" "))
                };
                let rec = Arc::new(BgProcRecord {
                    bg_id: bg_id.clone(),
                    command_preview: preview.clone(),
                    backend_name: backend_name.clone(),
                    proc,
                    finished_at_ms: std::sync::Mutex::new(None),
                });
                self.bg_procs.lock().await.insert(bg_id.clone(), rec);
                if emit_started_event {
                    self.emit_event(
                        task_id,
                        "bg_proc_started",
                        &format!("已启动后台进程 {bg_id}: {preview}"),
                        &json!({ "bg_id": bg_id, "pid": pid, "command": preview, "interactive": interactive }),
                    );
                }
                let stdin_note = if interactive {
                    "已开启交互式 stdin，可用 proc_input 写入输入；"
                } else {
                    ""
                };
                let out = format!(
                    "bg_id={bg_id}\npid={pid}\nstatus=running\nbackend={backend_name}\ntimeout_secs={}\ninteractive={interactive}\ncommand={preview}\n提示：{stdin_note}优先用 proc_wait(bg_id=\"{bg_id}\") 事件驱动等待完成或关键字就绪，结束后用 proc_stop 清理。",
                    timeout.as_secs()
                );
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_start".to_string(),
                    arguments: json!({
                        "program": program,
                        "args": cmd_args,
                        "cwd": rel_cwd,
                        "timeout_secs": timeout.as_secs(),
                        "interactive": interactive,
                        "bg_id": bg_id,
                    }),
                    output: out,
                    is_error: false,
                    sandbox_backend: Some(backend_name),
                    exit_code: None,
                }
            }
            Err(err) => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_start".to_string(),
                arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                output: format!("后台沙箱进程启动失败: {err}"),
                is_error: true,
                sandbox_backend: Some(backend_name),
                exit_code: Some(125),
            },
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_proc_start_with_grant(
        &self,
        task_id: &str,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        rel_cwd: &str,
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        timeout: Duration,
        auto_allow_grants: bool,
    ) -> ToolExecutionRecord {
        self.tool_proc_start_with_options(
            task_id,
            call_id,
            program,
            cmd_args,
            rel_cwd,
            cfg,
            proxy_port,
            timeout,
            auto_allow_grants,
            false,
            true,
        )
        .await
    }

    /// 前台运行命令并在超过 `foreground_wait` 时自动平滑转入后台管理，避免强杀已跑大半的长编译/测试。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_proc_exec_auto_background(
        &self,
        task_id: &str,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        rel_cwd: &str,
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
        foreground_wait: Duration,
        cancel_flag: Option<Arc<AtomicBool>>,
        auto_allow_grants: bool,
    ) -> ToolExecutionRecord {
        let bg_timeout = foreground_wait
            .max(Duration::from_secs(600))
            .min(Duration::from_secs(3600));
        let started = self
            .tool_proc_start_with_options(
                task_id,
                call_id,
                program,
                cmd_args,
                rel_cwd,
                cfg,
                proxy_port,
                bg_timeout,
                auto_allow_grants,
                false,
                false,
            )
            .await;
        if started.is_error {
            return ToolExecutionRecord {
                tool_name: "proc_exec".to_string(),
                ..started
            };
        }
        let bg_id = started
            .arguments
            .get("bg_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let rec = self.bg_procs.lock().await.get(&bg_id).cloned();
        let Some(rec) = rec else {
            return ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_exec".to_string(),
                arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                output: "命令启动后未能获取进程句柄".to_string(),
                is_error: true,
                sandbox_backend: started.sandbox_backend,
                exit_code: Some(125),
            };
        };
        let total_wait_ms = foreground_wait.as_millis() as u64;
        let cancel_clone = cancel_flag.clone();
        let rec_for_wait = Arc::clone(&rec);
        let snap = tokio::task::spawn_blocking(move || {
            let started_wait = Instant::now();
            let mut acc_out = String::new();
            let mut last_snap;
            loop {
                let elapsed_ms = started_wait.elapsed().as_millis() as u64;
                let rem = total_wait_ms.saturating_sub(elapsed_ms);
                let chunk_ms = rem.min(120_000);
                last_snap = rec_for_wait.proc.wait_until(
                    chunk_ms,
                    true,
                    None,
                    24 * 1024,
                    cancel_clone.as_deref(),
                );
                if !last_snap.output_delta.is_empty() {
                    acc_out.push_str(&last_snap.output_delta);
                }
                if !last_snap.running
                    || cancel_clone
                        .as_ref()
                        .is_some_and(|c| c.load(Ordering::SeqCst))
                    || started_wait.elapsed().as_millis() as u64 >= total_wait_ms
                {
                    break;
                }
            }
            if !last_snap.running {
                let (tail_rest, total_b) = rec_for_wait.proc.drain_all_unread();
                if !tail_rest.is_empty() {
                    acc_out.push_str(&tail_rest);
                }
                last_snap.total_bytes = total_b;
                rec_for_wait.mark_finished();
            }
            last_snap.output_delta = acc_out;
            last_snap
        })
        .await;
        match snap {
            Ok(_)
                if cancel_flag
                    .as_ref()
                    .is_some_and(|c| c.load(Ordering::SeqCst)) =>
            {
                let _ = tokio::task::spawn_blocking(move || rec.proc.stop()).await;
                self.bg_procs.lock().await.remove(&bg_id);
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_exec".to_string(),
                    arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                    output: "命令已被用户取消并停止。".to_string(),
                    is_error: true,
                    sandbox_backend: started.sandbox_backend,
                    exit_code: Some(130),
                }
            }
            Ok(s) if !s.running => {
                self.bg_procs.lock().await.remove(&bg_id);
                let code = s.exit_code.unwrap_or(-1);
                let mut out = format!(
                    "exit_code={code}\n--- output ---\n{}",
                    truncate_command_output(&s.output_delta, 8 * 1024, 16 * 1024)
                );
                let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
                let ws_str = self.workspace_root.display().to_string();
                if code != 0
                    && let Some(guidance) = self
                        .maybe_record_sandbox_denial_upgrade(
                            task_id,
                            &ws_str,
                            program,
                            &arg_refs,
                            code,
                            &s.output_delta,
                            cfg.max_grants_per_task,
                        )
                        .await
                {
                    out.push_str(&guidance);
                }
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_exec".to_string(),
                    arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                    output: out,
                    is_error: code != 0 || s.timed_out,
                    sandbox_backend: started.sandbox_backend,
                    exit_code: Some(code),
                }
            }
            Ok(s) => {
                // 真正超前台阈值转后台时才向桌面端广播 bg_proc_started，避免短命前台命令在 UI 闪现后台卡片
                self.emit_event(
                    task_id,
                    "bg_proc_started",
                    &format!("前台命令超时已自动转后台 {bg_id}: {}", rec.command_preview),
                    &json!({
                        "bg_id": bg_id,
                        "pid": rec.proc.pid(),
                        "command": rec.command_preview,
                        "interactive": false,
                        "auto_backgrounded": true,
                    }),
                );
                let out = format!(
                    "命令在前台等待 {} 秒后仍在运行，已自动转入后台（bg_id={bg_id}，未强杀进程）。\n\
                     请调用 proc_wait(bg_id=\"{bg_id}\") 继续事件驱动等待其完成，或 proc_stop 停止。\n\
                     --- 截至目前输出 ---\n{}",
                    foreground_wait.as_secs(),
                    truncate_command_output(&s.output_delta, 4 * 1024, 12 * 1024)
                );
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_exec".to_string(),
                    arguments: json!({
                        "program": program,
                        "args": cmd_args,
                        "cwd": rel_cwd,
                        "bg_id": bg_id,
                        "auto_backgrounded": true,
                    }),
                    output: out,
                    is_error: false,
                    sandbox_backend: started.sandbox_backend,
                    exit_code: None,
                }
            }
            Err(e) => {
                let _ = tokio::task::spawn_blocking(move || rec.proc.stop()).await;
                self.bg_procs.lock().await.remove(&bg_id);
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_exec".to_string(),
                    arguments: json!({ "program": program, "args": cmd_args, "cwd": rel_cwd }),
                    output: format!("等待命令失败: {e}"),
                    is_error: true,
                    sandbox_backend: started.sandbox_backend,
                    exit_code: Some(125),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_proc_wait(
        &self,
        call_id: &str,
        bg_id: &str,
        wait_ms: u64,
        wait_for_exit: bool,
        match_pattern: Option<&str>,
        max_bytes: usize,
        cancel_flag: Option<Arc<AtomicBool>>,
    ) -> ToolExecutionRecord {
        let bg_id = bg_id.trim();
        let rec = self.bg_procs.lock().await.get(bg_id).cloned();
        let Some(rec) = rec else {
            return ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_wait".to_string(),
                arguments: json!({ "bg_id": bg_id, "wait_for_exit": wait_for_exit }),
                output: format!("未找到后台进程 `{bg_id}`（可能已过期被清理或编号有误）"),
                is_error: true,
                sandbox_backend: None,
                exit_code: None,
            };
        };
        let backend_name = rec.backend_name.clone();
        let cmd_preview = rec.command_preview.clone();
        let pat_owned = match_pattern.map(str::to_string);
        let snap = tokio::task::spawn_blocking(move || {
            let s = rec.proc.wait_until(
                wait_ms,
                wait_for_exit,
                pat_owned.as_deref(),
                max_bytes,
                cancel_flag.as_deref(),
            );
            if !s.running {
                rec.mark_finished();
            }
            s
        })
        .await;
        match snap {
            Ok(s) => {
                let exit_desc = s
                    .exit_code
                    .map_or_else(|| "none".to_string(), |c| c.to_string());
                let matched_pat = match_pattern.is_some_and(|p| s.output_delta.contains(p));
                let delta = truncate_command_output(&s.output_delta, 8 * 1024, 16 * 1024);
                let out = format!(
                    "bg_id={bg_id}\ncommand={cmd_preview}\nrunning={}\nexit_code={exit_desc}\ntimed_out={}\nmatched_pattern={matched_pat}\nelapsed_ms={}\ntotal_bytes={}\n--- output_delta ---\n{delta}",
                    s.running, s.timed_out, s.elapsed_ms, s.total_bytes
                );
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_wait".to_string(),
                    arguments: json!({
                        "bg_id": bg_id,
                        "wait_for_exit": wait_for_exit,
                        "timeout_secs": wait_ms / 1000,
                    }),
                    output: out,
                    is_error: false,
                    sandbox_backend: Some(backend_name),
                    exit_code: s.exit_code,
                }
            }
            Err(err) => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_wait".to_string(),
                arguments: json!({ "bg_id": bg_id }),
                output: format!("等待后台进程 `{bg_id}` 失败: {err}"),
                is_error: true,
                sandbox_backend: Some(backend_name),
                exit_code: None,
            },
        }
    }

    pub(super) async fn tool_proc_input(
        &self,
        call_id: &str,
        bg_id: &str,
        input: &str,
        append_newline: bool,
        close_eof: bool,
        wait_ms: u64,
    ) -> ToolExecutionRecord {
        let bg_id = bg_id.trim();
        let rec = self.bg_procs.lock().await.get(bg_id).cloned();
        let Some(rec) = rec else {
            return ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_input".to_string(),
                arguments: json!({ "bg_id": bg_id }),
                output: format!("未找到后台进程 `{bg_id}`"),
                is_error: true,
                sandbox_backend: None,
                exit_code: None,
            };
        };
        let backend_name = rec.backend_name.clone();
        let payload =
            if append_newline && !input.ends_with('\n') && (!input.is_empty() || !close_eof) {
                format!("{input}\n")
            } else {
                input.to_string()
            };
        let res = tokio::task::spawn_blocking(move || {
            let written = rec.proc.write_stdin(payload.as_bytes(), close_eof)?;
            let snap = rec.proc.poll(wait_ms, 12 * 1024);
            if !snap.running {
                rec.mark_finished();
            }
            Ok::<(usize, crate::sandbox::BackgroundPollSnapshot), String>((written, snap))
        })
        .await;
        match res {
            Ok(Ok((written, s))) => {
                let exit_desc = s
                    .exit_code
                    .map_or_else(|| "none".to_string(), |c| c.to_string());
                let delta = truncate_command_output(&s.output_delta, 4 * 1024, 12 * 1024);
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_input".to_string(),
                    arguments: json!({ "bg_id": bg_id, "bytes": written, "eof": close_eof }),
                    output: format!(
                        "已向 `{bg_id}` 写入 {written} 字节（eof={close_eof}）\nrunning={}\nexit_code={exit_desc}\n--- output_delta ---\n{delta}",
                        s.running
                    ),
                    is_error: false,
                    sandbox_backend: Some(backend_name),
                    exit_code: s.exit_code,
                }
            }
            Ok(Err(err)) => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_input".to_string(),
                arguments: json!({ "bg_id": bg_id }),
                output: err,
                is_error: true,
                sandbox_backend: Some(backend_name),
                exit_code: None,
            },
            Err(err) => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_input".to_string(),
                arguments: json!({ "bg_id": bg_id }),
                output: format!("发送输入任务失败: {err}"),
                is_error: true,
                sandbox_backend: Some(backend_name),
                exit_code: None,
            },
        }
    }

    pub(super) async fn tool_proc_poll(
        &self,
        call_id: &str,
        bg_id: &str,
        wait_ms: u64,
        max_bytes: usize,
    ) -> ToolExecutionRecord {
        let bg_id = bg_id.trim();
        let rec = self.bg_procs.lock().await.get(bg_id).cloned();
        let Some(rec) = rec else {
            return ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_poll".to_string(),
                arguments: json!({ "bg_id": bg_id, "wait_ms": wait_ms, "max_bytes": max_bytes }),
                output: format!("未找到后台进程 `{bg_id}`（可能已过期被清理或编号有误）"),
                is_error: true,
                sandbox_backend: None,
                exit_code: None,
            };
        };
        let backend_name = rec.backend_name.clone();
        let cmd_preview = rec.command_preview.clone();
        let snap = tokio::task::spawn_blocking(move || {
            let s = rec.proc.poll(wait_ms, max_bytes);
            if !s.running {
                rec.mark_finished();
            }
            s
        })
        .await;
        match snap {
            Ok(s) => {
                let exit_desc = s
                    .exit_code
                    .map_or_else(|| "none".to_string(), |c| c.to_string());
                let delta = truncate_command_output(&s.output_delta, 8 * 1024, 16 * 1024);
                let out = format!(
                    "bg_id={bg_id}\ncommand={cmd_preview}\nrunning={}\nexit_code={exit_desc}\ntimed_out={}\nelapsed_ms={}\ntotal_bytes={}\n--- output_delta ---\n{delta}",
                    s.running, s.timed_out, s.elapsed_ms, s.total_bytes
                );
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_poll".to_string(),
                    arguments: json!({ "bg_id": bg_id, "wait_ms": wait_ms, "max_bytes": max_bytes }),
                    output: out,
                    is_error: false,
                    sandbox_backend: Some(backend_name),
                    exit_code: s.exit_code,
                }
            }
            Err(err) => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_poll".to_string(),
                arguments: json!({ "bg_id": bg_id }),
                output: format!("轮询后台进程 `{bg_id}` 失败: {err}"),
                is_error: true,
                sandbox_backend: Some(backend_name),
                exit_code: None,
            },
        }
    }

    pub async fn list_background_procs(&self) -> Vec<BackgroundProcessInfo> {
        let records: Vec<Arc<BgProcRecord>> =
            self.bg_procs.lock().await.values().cloned().collect();
        if records.is_empty() {
            return Vec::new();
        }
        let mut out = tokio::task::spawn_blocking(move || {
            let mut list = Vec::with_capacity(records.len());
            for rec in records {
                let (running, exit_code, elapsed_ms, total_bytes) = rec.proc.status_info();
                if !running {
                    rec.mark_finished();
                }
                list.push(BackgroundProcessInfo {
                    bg_id: rec.bg_id.clone(),
                    command_preview: rec.command_preview.clone(),
                    backend_name: rec.backend_name.clone(),
                    pid: rec.proc.pid(),
                    running,
                    exit_code,
                    elapsed_ms,
                    total_bytes: total_bytes as u64,
                });
            }
            list
        })
        .await
        .unwrap_or_default();
        out.sort_by(|a, b| {
            b.running
                .cmp(&a.running)
                .then_with(|| a.elapsed_ms.cmp(&b.elapsed_ms))
        });
        out
    }

    pub async fn stop_background_proc(&self, bg_id: &str) -> Result<String, String> {
        let bg_id = bg_id.trim();
        let rec = self
            .bg_procs
            .lock()
            .await
            .get(bg_id)
            .cloned()
            .ok_or_else(|| format!("未找到后台进程 `{bg_id}`"))?;
        let cmd_preview = rec.command_preview.clone();
        let snap = tokio::task::spawn_blocking(move || {
            let s = rec.proc.stop();
            rec.mark_finished();
            s
        })
        .await
        .map_err(|e| format!("停止后台进程 `{bg_id}` 失败: {e}"))?;
        let msg = format!("已停止后台进程 {bg_id}（{cmd_preview}）");
        let _ = self.audit.lock().await.append(
            "bg_proc_stopped",
            bg_id,
            json!({ "bg_id": bg_id, "exit_code": snap.exit_code, "command": cmd_preview }),
        );
        self.emit_event(
            bg_id,
            "bg_proc_stopped",
            &msg,
            &json!({ "bg_id": bg_id, "exit_code": snap.exit_code, "command": cmd_preview }),
        );
        Ok(msg)
    }

    pub(super) async fn tool_proc_stop(&self, call_id: &str, bg_id: &str) -> ToolExecutionRecord {
        let bg_id = bg_id.trim();
        let rec = self.bg_procs.lock().await.get(bg_id).cloned();
        let Some(rec) = rec else {
            return ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_stop".to_string(),
                arguments: json!({ "bg_id": bg_id }),
                output: format!("未找到后台进程 `{bg_id}`（可能已停止并被清理）"),
                is_error: true,
                sandbox_backend: None,
                exit_code: None,
            };
        };
        let backend_name = rec.backend_name.clone();
        let cmd_preview = rec.command_preview.clone();
        let snap = tokio::task::spawn_blocking(move || {
            let s = rec.proc.stop();
            rec.mark_finished();
            s
        })
        .await;
        match snap {
            Ok(s) => {
                self.emit_event(
                    bg_id,
                    "bg_proc_stopped",
                    &format!("已停止后台进程 {bg_id}"),
                    &json!({ "bg_id": bg_id, "exit_code": s.exit_code, "command": cmd_preview }),
                );
                let exit_desc = s
                    .exit_code
                    .map_or_else(|| "none".to_string(), |c| c.to_string());
                let tail = truncate_command_output(&s.output_delta, 4 * 1024, 8 * 1024);
                let out = format!(
                    "bg_id={bg_id}\ncommand={cmd_preview}\nstatus=stopped\nrunning={}\nexit_code={exit_desc}\nelapsed_ms={}\ntotal_bytes={}\n--- output_tail ---\n{tail}",
                    s.running, s.elapsed_ms, s.total_bytes
                );
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_stop".to_string(),
                    arguments: json!({ "bg_id": bg_id }),
                    output: out,
                    is_error: false,
                    sandbox_backend: Some(backend_name),
                    exit_code: s.exit_code,
                }
            }
            Err(err) => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_stop".to_string(),
                arguments: json!({ "bg_id": bg_id }),
                output: format!("停止后台进程 `{bg_id}` 失败: {err}"),
                is_error: true,
                sandbox_backend: Some(backend_name),
                exit_code: None,
            },
        }
    }
}
