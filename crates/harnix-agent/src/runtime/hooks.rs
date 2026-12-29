//! 全生命周期 Hook 沙箱执行器（从 `runtime.rs` 独立拆分）。
//!
//! 支持用户级（`<user_config_dir>/hooks.json`）与项目级（`.harnix/hooks.json`）合并执行：
//! - `session_start` / `user_prompt_submit` / `pre_tool_use` / `post_tool_use` / `pre_compact` / `subagent_stop` / `stop`
//! - `pre_tool_use` 支持解析 stdout 结构化 JSON 决策：`decision`（`allow` / `deny` / `ask`）、`updated_input` 参数改写与 `additional_context` 注入。

use std::io;
use std::time::Duration;

use serde_json::{Value, json};

use super::{
    AgentRuntime, AgentRuntimeConfig, PreparedCommand, ToolExecutionRecord,
    extract_write_tool_paths, now_unix_ms, truncate_command_output,
};
use crate::extensions::{
    hook_matches, load_lifecycle_hooks_merged, load_post_tool_use_hooks_merged,
    load_pre_tool_use_hooks_merged, parse_hook_json_decision, pre_tool_hook_matches,
};
use crate::permissions::{CommandDecision, evaluate_command};
use crate::sandbox::{CommandRunOptions, run_with_degrade_gate_with_options};

/// `PreToolUse` Hook 执行结果：可放行（可选改写参数/附加提醒上下文）或直接拦截。
pub(super) enum PreToolHookOutcome {
    Proceed {
        updated_args: Option<Value>,
        additional_context: Option<String>,
    },
    Blocked(ToolExecutionRecord),
}

impl AgentRuntime {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_pre_tool_use_hooks(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        call_id: &str,
        tool_name: &str,
        args: &Value,
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
    ) -> PreToolHookOutcome {
        if !matches!(
            tool_name,
            "fs_edit"
                | "fs_write"
                | "fs_propose_patch"
                | "fs_multi_edit"
                | "apply_patch"
                | "fs_delete"
                | "lsp_rename"
                | "lsp_code_actions"
                | "proc_exec"
                | "proc_start"
        ) {
            return PreToolHookOutcome::Proceed {
                updated_args: None,
                additional_context: None,
            };
        }
        let payload_json = json!({
            "tool": tool_name,
            "arguments": args,
            "session_id": session_id.unwrap_or(""),
        })
        .to_string();
        let mut current_args = args.clone();
        let mut args_modified = false;
        let mut extra_contexts: Vec<String> = Vec::new();
        match self
            .contribution_source()
            .run_plugin_hooks("PreToolUse", &payload_json)
            .await
        {
            Ok(Some(plugin_hook)) => {
                if matches!(plugin_hook.decision.as_str(), "deny" | "block" | "ask") {
                    let reason = plugin_hook
                        .reason
                        .unwrap_or_else(|| "插件 Hook 拒绝执行".to_string());
                    return PreToolHookOutcome::Blocked(ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: format!(
                            "插件 PreToolUse Hook {}（{}）：{}",
                            if plugin_hook.decision == "ask" {
                                "要求确认"
                            } else {
                                "已拦截"
                            },
                            plugin_hook.decision,
                            reason
                        ),
                        is_error: true,
                        sandbox_backend: Some("plugin-hook".into()),
                        exit_code: None,
                    });
                }
                if let Some(updated) = plugin_hook.updated_input {
                    current_args = updated;
                    args_modified = true;
                }
                if let Some(ctx) = plugin_hook.additional_context {
                    extra_contexts.push(format!("[插件 PreToolUse Hook 提示] {ctx}"));
                }
            }
            Ok(None) => {}
            Err(err) => {
                return PreToolHookOutcome::Blocked(ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: tool_name.to_string(),
                    arguments: args.clone(),
                    output: format!("插件 PreToolUse Hook 执行异常，按安全默认拦截：{err}"),
                    is_error: true,
                    sandbox_backend: Some("plugin-hook".into()),
                    exit_code: None,
                });
            }
        }

        let target_paths = extract_write_tool_paths(tool_name, &current_args);
        let matching: Vec<_> = load_pre_tool_use_hooks_merged(
            &self.workspace_canon,
            cfg.user_config_dir.as_deref(),
            cfg.enable_project_hooks,
        )
        .into_iter()
        .filter(|h| pre_tool_hook_matches(h, tool_name, &target_paths))
        .take(3)
        .collect();
        if matching.is_empty() {
            return PreToolHookOutcome::Proceed {
                updated_args: args_modified.then_some(current_args),
                additional_context: (!extra_contexts.is_empty()).then(|| extra_contexts.join("\n")),
            };
        }
        let first_file = target_paths.first().map(String::as_str).unwrap_or_default();
        let ws_str = self.workspace_canon.display().to_string();

        for (idx, hook) in matching.iter().enumerate() {
            let target_prog = current_args
                .get("program")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let expanded_args: Vec<String> = hook
                .args
                .iter()
                .map(|a| {
                    a.replace("${tool}", tool_name)
                        .replace("${file}", first_file)
                        .replace("${program}", &target_prog)
                })
                .collect();
            let arg_refs: Vec<&str> = expanded_args.iter().map(String::as_str).collect();
            let pre_decision = {
                let grants = self.grants.lock().await;
                evaluate_command(
                    &hook.program,
                    &arg_refs,
                    &ws_str,
                    &cfg.permission_rules,
                    &grants.active,
                    grants.requested_count(task_id),
                    cfg.max_grants_per_task,
                    now_unix_ms(),
                )
            };
            if !matches!(
                pre_decision,
                CommandDecision::AllowDefault { .. } | CommandDecision::AllowByGrant { .. }
            ) {
                let reason = match pre_decision {
                    CommandDecision::HardDenied {
                        matched_layer,
                        reason,
                    } => format!("权限拒绝 [{matched_layer}]: {reason}"),
                    CommandDecision::NeedsGrant { reason, .. } => {
                        format!("需要人工授权，已跳过自动执行: {reason}")
                    }
                    _ => "权限未放行".to_string(),
                };
                let _ = self.audit.lock().await.append(
                    "pre_tool_hook",
                    task_id,
                    json!({
                        "name": hook.name,
                        "tool": tool_name,
                        "program": hook.program,
                        "args": expanded_args,
                        "status": "skipped_policy",
                        "reason": reason,
                    }),
                );
                self.emit_event(
                    task_id,
                    "hook_executed",
                    &format!("工具前检查脚本已跳过：{}（{reason}）", hook.name),
                    &json!({
                        "session_id": session_id.unwrap_or(""),
                        "phase": "pre_tool_use",
                        "name": hook.name,
                        "tool": tool_name,
                        "program": hook.program,
                        "status": "skipped_policy",
                        "summary": reason,
                    }),
                );
                continue;
            }
            let hook_call_id = format!("{call_id}-prehook-{idx}");
            let PreparedCommand::Ready {
                exec_cwd,
                mut policy,
                backend,
                backend_name,
                degrade,
                ..
            } = self
                .prepare_sandbox_command_policy(
                    "pre_tool_hook",
                    task_id,
                    &hook_call_id,
                    &hook.program,
                    &expanded_args,
                    "",
                    cfg,
                    proxy_port,
                    false,
                )
                .await
            else {
                continue;
            };
            policy
                .extra_env
                .push(("HARNIX_HOOK_EVENT".into(), "pre_tool_use".into()));
            policy
                .extra_env
                .push(("HARNIX_HOOK_TOOL".into(), tool_name.to_string()));
            policy
                .extra_env
                .push(("HARNIX_HOOK_FILE".into(), first_file.to_string()));
            policy.extra_env.push((
                "HARNIX_HOOK_INPUT_JSON".into(),
                truncate_command_output(&current_args.to_string(), 4 * 1024, 2 * 1024),
            ));

            let executable = hook.program.clone();
            let args_owned = expanded_args.clone();
            let timeout = Duration::from_secs(hook.timeout_secs.clamp(1, 30));
            let res = tokio::task::spawn_blocking(move || {
                let refs: Vec<&str> = args_owned.iter().map(String::as_str).collect();
                let opts = CommandRunOptions {
                    timeout: Some(timeout),
                    cancel_flag: None,
                    on_output: None,
                };
                run_with_degrade_gate_with_options(
                    backend.as_ref(),
                    degrade,
                    &policy,
                    &exec_cwd,
                    &executable,
                    &refs,
                    &opts,
                )
            })
            .await
            .unwrap_or_else(|e| Err(crate::sandbox::SandboxError::Io(io::Error::other(e))));

            match res {
                Ok(out) => {
                    let combined = if out.stderr.trim().is_empty() {
                        out.stdout.clone()
                    } else if out.stdout.trim().is_empty() {
                        out.stderr.clone()
                    } else {
                        format!("{}\n{}", out.stdout, out.stderr)
                    };
                    let snippet = truncate_command_output(&combined, 4 * 1024, 4 * 1024);
                    let json_decision = if out.exit_code == 0 {
                        parse_hook_json_decision(&out.stdout)
                    } else {
                        None
                    };
                    let decision_str = json_decision
                        .as_ref()
                        .and_then(|d| d.decision.as_deref())
                        .unwrap_or("");
                    let needs_ask = decision_str == "ask";
                    let denied_by_json = matches!(decision_str, "deny" | "block");
                    let is_blocked = out.exit_code != 0 || denied_by_json || needs_ask;
                    let status = if needs_ask {
                        "ask"
                    } else if is_blocked {
                        "blocked"
                    } else {
                        "ok"
                    };

                    let _ = self.audit.lock().await.append(
                        "pre_tool_hook",
                        task_id,
                        json!({
                            "name": hook.name,
                            "tool": tool_name,
                            "program": hook.program,
                            "args": expanded_args,
                            "backend": backend_name,
                            "status": status,
                            "exit_code": out.exit_code,
                            "rewrote_input": json_decision.as_ref().is_some_and(|d| d.updated_input.as_ref().is_some_and(Value::is_object)),
                        }),
                    );
                    self.emit_event(
                        task_id,
                        "hook_executed",
                        &if !is_blocked {
                            format!("工具前检查脚本已通过：{}", hook.name)
                        } else if needs_ask {
                            format!("工具前检查脚本要求人工确认：{}", hook.name)
                        } else {
                            format!(
                                "工具前检查脚本已拦截：{}（退出码 {}）",
                                hook.name, out.exit_code
                            )
                        },
                        &json!({
                            "session_id": session_id.unwrap_or(""),
                            "phase": "pre_tool_use",
                            "name": hook.name,
                            "tool": tool_name,
                            "program": hook.program,
                            "status": status,
                            "exit_code": out.exit_code,
                            "summary": snippet.chars().take(200).collect::<String>(),
                        }),
                    );
                    if is_blocked {
                        let block_reason = json_decision
                            .as_ref()
                            .and_then(|d| d.reason.as_deref())
                            .unwrap_or_else(|| snippet.trim());
                        let output = if needs_ask {
                            format!(
                                "[PreToolUse Hook `{}` 要求人工确认]\n{}\n请先调用 `ask_user` 向用户确认后再继续执行该操作。",
                                hook.name, block_reason
                            )
                        } else {
                            format!(
                                "[PreToolUse Hook `{}` 拦截，exit_code={}]\n{}",
                                hook.name, out.exit_code, block_reason
                            )
                        };
                        return PreToolHookOutcome::Blocked(ToolExecutionRecord {
                            call_id: call_id.to_string(),
                            tool_name: tool_name.to_string(),
                            arguments: current_args,
                            output,
                            is_error: true,
                            sandbox_backend: Some(backend_name),
                            exit_code: Some(out.exit_code),
                        });
                    }
                    if let Some(dec) = json_decision {
                        if let Some(new_input) = dec.updated_input
                            && new_input.is_object()
                        {
                            current_args = new_input;
                            args_modified = true;
                        }
                        if let Some(ctx) = dec.additional_context {
                            extra_contexts
                                .push(format!("[PreToolUse Hook `{}` 提示] {ctx}", hook.name));
                        }
                    }
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    let _ = self.audit.lock().await.append(
                        "pre_tool_hook",
                        task_id,
                        json!({
                            "name": hook.name,
                            "tool": tool_name,
                            "program": hook.program,
                            "status": "error",
                            "error": err_msg,
                        }),
                    );
                    self.emit_event(
                        task_id,
                        "hook_executed",
                        &format!("工具前检查脚本执行失败并拦截：{}", hook.name),
                        &json!({
                            "session_id": session_id.unwrap_or(""),
                            "phase": "pre_tool_use",
                            "name": hook.name,
                            "tool": tool_name,
                            "program": hook.program,
                            "status": "error",
                            "summary": err_msg,
                        }),
                    );
                    return PreToolHookOutcome::Blocked(ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: current_args,
                        output: format!(
                            "[PreToolUse Hook `{}` 执行异常，按安全默认拦截]\n{err_msg}",
                            hook.name
                        ),
                        is_error: true,
                        sandbox_backend: Some(backend_name),
                        exit_code: None,
                    });
                }
            }
        }
        PreToolHookOutcome::Proceed {
            updated_args: args_modified.then_some(current_args),
            additional_context: (!extra_contexts.is_empty()).then(|| extra_contexts.join("\n")),
        }
    }

    /// 通用生命周期钩子运行器（`session_start` / `user_prompt_submit` / `pre_compact` / `subagent_stop` / `stop`）。
    /// 返回 `(blocked_feedback, additional_contexts)`。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_lifecycle_hooks(
        &self,
        event: &str,
        task_id: &str,
        session_id: Option<&str>,
        placeholders: &[(&str, &str)],
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
    ) -> (Option<String>, Vec<String>) {
        let mut failures = Vec::new();
        let mut contexts = Vec::new();
        let plugin_event = match event {
            "user_prompt_submit" => Some("UserPromptSubmit"),
            "pre_compact" => Some("PreCompact"),
            "stop" => Some("Stop"),
            _ => None,
        };
        if let Some(ev) = plugin_event {
            let mut payload = serde_json::Map::new();
            payload.insert("event".into(), json!(ev));
            payload.insert("session_id".into(), json!(session_id.unwrap_or("")));
            for (k, v) in placeholders {
                payload.insert(k.trim_matches(['$', '{', '}']).to_string(), json!(v));
            }
            match self
                .contribution_source()
                .run_plugin_hooks(ev, &Value::Object(payload).to_string())
                .await
            {
                Ok(Some(plugin_hook)) => {
                    if matches!(plugin_hook.decision.as_str(), "deny" | "block" | "ask") {
                        let reason = plugin_hook
                            .reason
                            .unwrap_or_else(|| "插件 Hook 未通过".to_string());
                        failures.push(format!(
                            "[插件 {ev} Hook `{}`]\n{reason}",
                            plugin_hook.decision
                        ));
                    }
                    if let Some(ctx) = plugin_hook.additional_context {
                        contexts.push(format!("[插件 {ev} Hook 补充上下文] {ctx}"));
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    if ev == "UserPromptSubmit" {
                        failures.push(format!("[插件 {ev} Hook 执行异常，按安全默认拦截]\n{err}"));
                    } else {
                        contexts.push(format!("[插件 {ev} Hook 执行异常] {err}"));
                    }
                }
            }
        }
        let hooks: Vec<_> = load_lifecycle_hooks_merged(
            &self.workspace_canon,
            cfg.user_config_dir.as_deref(),
            cfg.enable_project_hooks,
            event,
        )
        .into_iter()
        .take(3)
        .collect();
        if hooks.is_empty() {
            let feedback = if failures.is_empty() {
                None
            } else {
                Some(format!(
                    "[{event} Hook 门禁未通过] 请先处理以下检查问题后再继续：\n{}",
                    failures.join("\n\n")
                ))
            };
            return (feedback, contexts);
        }
        let ws_str = self.workspace_canon.display().to_string();

        for (idx, hook) in hooks.iter().enumerate() {
            let expanded_args: Vec<String> = hook
                .args
                .iter()
                .map(|a| {
                    let mut s = a.clone();
                    for (k, v) in placeholders {
                        s = s.replace(k, v);
                    }
                    s
                })
                .collect();
            let arg_refs: Vec<&str> = expanded_args.iter().map(String::as_str).collect();
            let pre_decision = {
                let grants = self.grants.lock().await;
                evaluate_command(
                    &hook.program,
                    &arg_refs,
                    &ws_str,
                    &cfg.permission_rules,
                    &grants.active,
                    grants.requested_count(task_id),
                    cfg.max_grants_per_task,
                    now_unix_ms(),
                )
            };
            if !matches!(
                pre_decision,
                CommandDecision::AllowDefault { .. } | CommandDecision::AllowByGrant { .. }
            ) {
                let _ = self.audit.lock().await.append(
                    &format!("{event}_hook"),
                    task_id,
                    json!({
                        "name": hook.name,
                        "program": hook.program,
                        "status": "skipped_policy",
                    }),
                );
                continue;
            }
            let hook_call_id = format!("{event}-hook-{idx}");
            let PreparedCommand::Ready {
                exec_cwd,
                mut policy,
                backend,
                backend_name,
                degrade,
                ..
            } = self
                .prepare_sandbox_command_policy(
                    &format!("{event}_hook"),
                    task_id,
                    &hook_call_id,
                    &hook.program,
                    &expanded_args,
                    "",
                    cfg,
                    proxy_port,
                    false,
                )
                .await
            else {
                continue;
            };
            policy
                .extra_env
                .push(("HARNIX_HOOK_EVENT".into(), event.to_string()));
            if let Some(sid) = session_id {
                policy
                    .extra_env
                    .push(("HARNIX_SESSION_ID".into(), sid.to_string()));
            }
            let executable = hook.program.clone();
            let args_owned = expanded_args.clone();
            let timeout = Duration::from_secs(hook.timeout_secs.clamp(1, 60));
            let res = tokio::task::spawn_blocking(move || {
                let refs: Vec<&str> = args_owned.iter().map(String::as_str).collect();
                let opts = CommandRunOptions {
                    timeout: Some(timeout),
                    cancel_flag: None,
                    on_output: None,
                };
                run_with_degrade_gate_with_options(
                    backend.as_ref(),
                    degrade,
                    &policy,
                    &exec_cwd,
                    &executable,
                    &refs,
                    &opts,
                )
            })
            .await
            .unwrap_or_else(|e| Err(crate::sandbox::SandboxError::Io(io::Error::other(e))));

            match res {
                Ok(out) => {
                    let combined = if out.stderr.trim().is_empty() {
                        out.stdout.clone()
                    } else if out.stdout.trim().is_empty() {
                        out.stderr.clone()
                    } else {
                        format!("{}\n{}", out.stdout, out.stderr)
                    };
                    let snippet = truncate_command_output(&combined, 4 * 1024, 4 * 1024);
                    let json_dec = if out.exit_code == 0 {
                        parse_hook_json_decision(&out.stdout)
                    } else {
                        None
                    };
                    let denied_by_json = json_dec
                        .as_ref()
                        .and_then(|d| d.decision.as_deref())
                        .is_some_and(|d| matches!(d, "deny" | "block" | "ask"));
                    let failed = out.exit_code != 0 || denied_by_json;
                    let status = if failed { "failed" } else { "ok" };
                    let _ = self.audit.lock().await.append(
                        &format!("{event}_hook"),
                        task_id,
                        json!({
                            "name": hook.name,
                            "program": hook.program,
                            "args": expanded_args,
                            "backend": backend_name,
                            "status": status,
                            "exit_code": out.exit_code,
                        }),
                    );
                    self.emit_event(
                        task_id,
                        "hook_executed",
                        &format!(
                            "{event} 钩子{}：{}",
                            if failed { "未通过" } else { "已执行" },
                            hook.name
                        ),
                        &json!({
                            "session_id": session_id.unwrap_or(""),
                            "phase": event,
                            "name": hook.name,
                            "program": hook.program,
                            "status": status,
                            "exit_code": out.exit_code,
                            "summary": snippet.chars().take(200).collect::<String>(),
                        }),
                    );
                    if failed {
                        let msg = json_dec
                            .as_ref()
                            .and_then(|d| d.reason.as_deref())
                            .unwrap_or_else(|| snippet.trim());
                        failures.push(format!(
                            "[{event} Hook `{}` exit_code={}]\n{msg}",
                            hook.name, out.exit_code
                        ));
                    } else if let Some(ctx) = json_dec.and_then(|d| d.additional_context) {
                        contexts.push(format!("[{event} Hook `{}` 补充上下文] {ctx}", hook.name));
                    } else if matches!(event, "session_start" | "user_prompt_submit")
                        && !out.stdout.trim().is_empty()
                    {
                        contexts.push(format!(
                            "[{event} Hook `{}` 输出] {}",
                            hook.name,
                            truncate_command_output(out.stdout.trim(), 1024, 512)
                        ));
                    }
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    let _ = self.audit.lock().await.append(
                        &format!("{event}_hook"),
                        task_id,
                        json!({
                            "name": hook.name,
                            "program": hook.program,
                            "status": "error",
                            "error": err_msg,
                        }),
                    );
                    self.emit_event(
                        task_id,
                        "hook_executed",
                        &format!("{event} 钩子执行失败：{}", hook.name),
                        &json!({
                            "session_id": session_id.unwrap_or(""),
                            "phase": event,
                            "name": hook.name,
                            "program": hook.program,
                            "status": "error",
                            "summary": err_msg,
                        }),
                    );
                    failures.push(format!("[{event} Hook `{}` error]\n{err_msg}", hook.name));
                }
            }
        }
        let feedback = if failures.is_empty() {
            None
        } else {
            Some(format!(
                "[{event} Hook 门禁未通过] 请先处理以下检查问题后再继续：\n{}",
                failures.join("\n\n")
            ))
        };
        (feedback, contexts)
    }

    pub(super) async fn run_stop_hooks(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        modified_files: &[String],
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
    ) -> Option<String> {
        let joined = modified_files.join(" ");
        let (feedback, _) = self
            .run_lifecycle_hooks(
                "stop",
                task_id,
                session_id,
                &[("${files}", joined.as_str())],
                cfg,
                proxy_port,
            )
            .await;
        feedback
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_post_tool_use_hooks(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        call_id: &str,
        tool_name: &str,
        changed_paths: &[String],
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
    ) -> String {
        let mut sections = Vec::new();
        let plugin_payload = json!({
            "tool": tool_name,
            "paths": changed_paths,
            "session_id": session_id.unwrap_or(""),
        })
        .to_string();
        match self
            .contribution_source()
            .run_plugin_hooks("PostToolUse", &plugin_payload)
            .await
        {
            Ok(Some(plugin_hook)) => {
                if let Some(ctx) = plugin_hook.additional_context {
                    sections.push(format!("\n[插件 PostToolUse Hook 提示]\n{ctx}"));
                } else if matches!(plugin_hook.decision.as_str(), "deny" | "block" | "ask") {
                    let reason = plugin_hook
                        .reason
                        .unwrap_or_else(|| "插件后置 Hook 提示异常".to_string());
                    sections.push(format!(
                        "\n[插件 PostToolUse Hook `{}`]\n{reason}",
                        plugin_hook.decision
                    ));
                }
            }
            Ok(None) => {}
            Err(err) => {
                sections.push(format!("\n[插件 PostToolUse Hook 执行异常]\n{err}"));
            }
        }
        let hooks = load_post_tool_use_hooks_merged(
            &self.workspace_canon,
            cfg.user_config_dir.as_deref(),
            cfg.enable_project_hooks,
        );
        let matching: Vec<_> = hooks
            .into_iter()
            .filter(|h| hook_matches(h, tool_name, changed_paths))
            .take(3)
            .collect();
        if matching.is_empty() {
            return sections.join("");
        }
        let first_file = changed_paths
            .first()
            .map(String::as_str)
            .unwrap_or_default();
        let joined_files = changed_paths.join(" ");
        let ws_str = self.workspace_canon.display().to_string();

        for (idx, hook) in matching.iter().enumerate() {
            let expanded_args: Vec<String> = hook
                .args
                .iter()
                .map(|a| {
                    a.replace("${file}", first_file)
                        .replace("${files}", &joined_files)
                })
                .collect();
            let arg_refs: Vec<&str> = expanded_args.iter().map(String::as_str).collect();
            let pre_decision = {
                let grants = self.grants.lock().await;
                evaluate_command(
                    &hook.program,
                    &arg_refs,
                    &ws_str,
                    &cfg.permission_rules,
                    &grants.active,
                    grants.requested_count(task_id),
                    cfg.max_grants_per_task,
                    now_unix_ms(),
                )
            };
            if !matches!(
                pre_decision,
                CommandDecision::AllowDefault { .. } | CommandDecision::AllowByGrant { .. }
            ) {
                let reason = match pre_decision {
                    CommandDecision::HardDenied {
                        matched_layer,
                        reason,
                    } => format!("权限拒绝 [{matched_layer}]: {reason}"),
                    CommandDecision::NeedsGrant { reason, .. } => {
                        format!("需要人工授权，已跳过自动执行: {reason}")
                    }
                    _ => "权限未放行".to_string(),
                };
                let _ = self.audit.lock().await.append(
                    "post_tool_hook",
                    task_id,
                    json!({
                        "name": hook.name,
                        "tool": tool_name,
                        "program": hook.program,
                        "args": expanded_args,
                        "status": "skipped_policy",
                        "reason": reason,
                    }),
                );
                sections.push(format!(
                    "\n[PostToolUse Hook `{}`: skipped_policy]\n{reason}",
                    hook.name
                ));
                self.emit_event(
                    task_id,
                    "hook_executed",
                    &format!("代码后置钩子已跳过：{}（{reason}）", hook.name),
                    &json!({
                        "session_id": session_id.unwrap_or(""),
                        "name": hook.name,
                        "tool": tool_name,
                        "program": hook.program,
                        "status": "skipped_policy",
                        "summary": reason,
                    }),
                );
                continue;
            }
            let hook_call_id = format!("{call_id}-hook-{idx}");
            let PreparedCommand::Ready {
                exec_cwd,
                mut policy,
                backend,
                backend_name,
                degrade,
                ..
            } = self
                .prepare_sandbox_command_policy(
                    "post_tool_hook",
                    task_id,
                    &hook_call_id,
                    &hook.program,
                    &expanded_args,
                    "",
                    cfg,
                    proxy_port,
                    false,
                )
                .await
            else {
                continue;
            };
            policy
                .extra_env
                .push(("HARNIX_HOOK_EVENT".into(), "post_tool_use".into()));
            policy
                .extra_env
                .push(("HARNIX_HOOK_TOOL".into(), tool_name.to_string()));
            policy
                .extra_env
                .push(("HARNIX_HOOK_FILE".into(), first_file.to_string()));
            let executable = hook.program.clone();
            let args_owned = expanded_args.clone();
            let timeout = Duration::from_secs(hook.timeout_secs.clamp(1, 60));
            let res = tokio::task::spawn_blocking(move || {
                let refs: Vec<&str> = args_owned.iter().map(String::as_str).collect();
                let opts = CommandRunOptions {
                    timeout: Some(timeout),
                    cancel_flag: None,
                    on_output: None,
                };
                run_with_degrade_gate_with_options(
                    backend.as_ref(),
                    degrade,
                    &policy,
                    &exec_cwd,
                    &executable,
                    &refs,
                    &opts,
                )
            })
            .await
            .unwrap_or_else(|e| Err(crate::sandbox::SandboxError::Io(io::Error::other(e))));

            match res {
                Ok(out) => {
                    let combined = if out.stderr.trim().is_empty() {
                        out.stdout.clone()
                    } else if out.stdout.trim().is_empty() {
                        out.stderr.clone()
                    } else {
                        format!("{}\n{}", out.stdout, out.stderr)
                    };
                    let snippet = truncate_command_output(&combined, 4 * 1024, 4 * 1024);
                    let status = if out.exit_code == 0 { "ok" } else { "failed" };
                    let _ = self.audit.lock().await.append(
                        "post_tool_hook",
                        task_id,
                        json!({
                            "name": hook.name,
                            "tool": tool_name,
                            "program": hook.program,
                            "args": expanded_args,
                            "backend": backend_name,
                            "status": status,
                            "exit_code": out.exit_code,
                        }),
                    );
                    let json_ctx = if out.exit_code == 0 {
                        parse_hook_json_decision(&out.stdout).and_then(|d| d.additional_context)
                    } else {
                        None
                    };
                    if let Some(ctx) = json_ctx {
                        sections.push(format!("\n[PostToolUse Hook `{}` 提示]\n{ctx}", hook.name));
                    } else if !snippet.trim().is_empty() || out.exit_code != 0 {
                        sections.push(format!(
                            "\n[PostToolUse Hook `{}`: exit_code={}]\n{}",
                            hook.name,
                            out.exit_code,
                            snippet.trim()
                        ));
                    }
                    self.emit_event(
                        task_id,
                        "hook_executed",
                        &format!(
                            "代码后置钩子{}：{}（退出码 {}）",
                            if out.exit_code == 0 {
                                "已完成"
                            } else {
                                "执行失败"
                            },
                            hook.name,
                            out.exit_code
                        ),
                        &json!({
                            "session_id": session_id.unwrap_or(""),
                            "name": hook.name,
                            "tool": tool_name,
                            "program": hook.program,
                            "status": status,
                            "exit_code": out.exit_code,
                            "summary": snippet.chars().take(200).collect::<String>(),
                        }),
                    );
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    let _ = self.audit.lock().await.append(
                        "post_tool_hook",
                        task_id,
                        json!({
                            "name": hook.name,
                            "tool": tool_name,
                            "program": hook.program,
                            "status": "error",
                            "error": err_msg,
                        }),
                    );
                    sections.push(format!(
                        "\n[PostToolUse Hook `{}`: error]\n{err_msg}",
                        hook.name
                    ));
                }
            }
        }
        sections.join("")
    }
}
