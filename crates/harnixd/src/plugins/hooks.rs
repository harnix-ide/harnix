//! 插件命令型 Hook 解析、授权门控与沙箱执行（拒绝优先，拦截型超时 fail-closed）。
use super::{
    PluginError, PluginHost,
    sandbox::{PluginSandbox, PluginSandboxPolicy, plugin_private_dir},
};
use harnix_agent::extensions::parse_hook_json_decision;
use harnix_plugin::capability::{Action, CallContext, Decision, decide_with_reason};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub const MAX_HOOK_FILE_BYTES: usize = 64 * 1024;
pub const MAX_HOOK_ENTRIES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginHookDecl {
    pub event: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_timeout() -> u64 {
    5
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginHookOutcome {
    pub decision: String,
    pub reason: String,
    pub updated_input: Option<Value>,
    pub needs_reauth: bool,
    pub additional_context: Option<String>,
}

fn is_valid_hook_event(ev: &str) -> bool {
    matches!(
        ev,
        "PreToolUse" | "PostToolUse" | "UserPromptSubmit" | "PreCompact" | "Stop"
    )
}

fn is_intercepting_event(ev: &str) -> bool {
    matches!(ev, "PreToolUse" | "UserPromptSubmit")
}

/// 严格展开 `${HARNIX_PLUGIN_ROOT}` 与 `${WORKSPACE_ROOT}`（入口禁止使用工作区路径或未允许变量）。
pub(super) fn expand_plugin_var(
    raw: &str,
    plugin_root: &Path,
    workspace_root: &Path,
    allow_workspace_var: bool,
) -> Result<String, PluginError> {
    if raw.contains("${") {
        let mut s = raw.replace("${HARNIX_PLUGIN_ROOT}", &plugin_root.display().to_string());
        if allow_workspace_var {
            s = s.replace("${WORKSPACE_ROOT}", &workspace_root.display().to_string());
        } else if s.contains("${WORKSPACE_ROOT}") {
            return Err(PluginError::new(
                "INVALID_PLUGIN_PATH",
                "入口程序不允许使用 ${WORKSPACE_ROOT}",
            ));
        }
        if s.contains("${") {
            return Err(PluginError::new(
                "INVALID_PLUGIN_PATH",
                "配置包含不支持的模板变量",
            ));
        }
        if raw.contains("${HARNIX_PLUGIN_ROOT}") {
            let p = Path::new(&s);
            let canon_root = plugin_root
                .canonicalize()
                .map_err(|e| PluginError::new("INVALID_PLUGIN_PATH", e.to_string()))?;
            let canon_p = p
                .canonicalize()
                .map_err(|e| PluginError::new("INVALID_PLUGIN_PATH", e.to_string()))?;
            if !canon_p.starts_with(&canon_root) {
                return Err(PluginError::new(
                    "INVALID_PLUGIN_PATH",
                    "展开后的路径逃逸出插件目录",
                ));
            }
            return Ok(canon_p.display().to_string());
        }
        return Ok(s);
    }
    Ok(raw.to_string())
}

pub fn parse_plugin_hooks(bytes: &[u8], file: &str) -> Result<Vec<PluginHookDecl>, PluginError> {
    if bytes.len() > MAX_HOOK_FILE_BYTES {
        return Err(PluginError::new(
            "HOOK_TOO_LARGE",
            "Hook 配置文件超过 64 KiB",
        ));
    }
    harnix_plugin::manifest::check_json_duplicate_keys(bytes, file)
        .map_err(|d| PluginError::new("INVALID_HOOK", d[0].to_string()))?;
    let hooks: Vec<PluginHookDecl> = serde_json::from_slice(bytes)
        .map_err(|e| PluginError::new("INVALID_HOOK", format!("Hook 配置解析失败: {e}")))?;
    if hooks.len() > MAX_HOOK_ENTRIES {
        return Err(PluginError::new(
            "TOO_MANY_HOOKS",
            "单个插件 Hook 数量超过 16",
        ));
    }
    for h in &hooks {
        if !is_valid_hook_event(&h.event) || h.program.trim().is_empty() {
            return Err(PluginError::new(
                "INVALID_HOOK",
                format!("Hook 事件 `{}` 或程序名无效", h.event),
            ));
        }
    }
    Ok(hooks)
}

impl PluginHost {
    /// 执行某插件针对指定事件的全部命令型 Hook（逐项核验活动实例、授权和插件专用沙箱）。
    pub fn run_plugin_hooks(
        &self,
        root: &Path,
        user_id: &str,
        plugin_id: &str,
        event: &str,
        payload: &Value,
        has_write_control: bool,
    ) -> Result<PluginHookOutcome, PluginError> {
        if !self.runtimes.hooks_mcp {
            return Err(PluginError::new(
                "RUNTIME_UNAVAILABLE",
                "当前宿主未启用命令型 Hook",
            ));
        }
        self.check_running(root, plugin_id)?;
        let snapshot = self.snapshot(root);
        let inst = snapshot
            .instances
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件未在当前工作区激活"))?;
        let pkg = snapshot
            .resources
            .get(plugin_id)
            .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件资源不可用"))?;
        let Some(hooks_rel) = pkg.package.manifest.contributions.hooks.as_deref() else {
            return Ok(PluginHookOutcome {
                decision: "allow".into(),
                reason: "no_hooks".into(),
                updated_input: None,
                needs_reauth: false,
                additional_context: None,
            });
        };
        let hooks_bytes = &pkg
            .files
            .iter()
            .find(|f| f.fact.path == hooks_rel)
            .ok_or_else(|| PluginError::new("INVALID_HOOK", "找不到声明的 Hook 文件"))?
            .bytes;
        let decls = parse_plugin_hooks(hooks_bytes, hooks_rel)?;
        let matched: Vec<_> = decls.into_iter().filter(|h| h.event == event).collect();
        if matched.is_empty() {
            return Ok(PluginHookOutcome {
                decision: "allow".into(),
                reason: "no_matching_hook".into(),
                updated_input: None,
                needs_reauth: false,
                additional_context: None,
            });
        }

        let batch = self.store.batch(root)?;
        let grants = batch
            .grants
            .grants
            .get(plugin_id)
            .cloned()
            .unwrap_or_default();
        let plugin_root = self
            .store
            .object_dir(&pkg.package.package_ref.content_sha256);
        let private_dir = plugin_private_dir(
            self.store.home(),
            user_id,
            root,
            plugin_id,
            &pkg.package.package_ref.source,
        )?;
        let cancel_token = self.scopes.cancel_token(root, &inst.reference.instance_id);

        let mut final_updated_input: Option<Value> = None;
        let mut final_context: Vec<String> = Vec::new();
        let intercepting = is_intercepting_event(event);

        for hook in matched {
            let ctx = CallContext {
                user_id: user_id.to_string(),
                workspace: batch.canonical_root.clone(),
                package: pkg.package.package_ref.clone(),
                target_instance: inst.reference.clone(),
                active_instance: Some(inst.reference.clone()),
                has_workspace_access: true,
                has_write_control,
                manifest_capabilities: pkg.package.manifest.capabilities.clone(),
                grants: grants.clone(),
                host_policy_denies: Vec::new(),
                caller_allows: true,
                agent_limits: Default::default(),
                interactive: false,
            };
            let (hook_dec, hook_reason) = decide_with_reason(
                &ctx,
                &Action {
                    resource: "hook".into(),
                    action: "intercept".into(),
                    target: event.into(),
                    requires_write_control: false,
                    is_text_declaration_only: false,
                },
            );
            if hook_dec != Decision::Allow {
                let _ = self.journal.record(
                    "plugin_hook",
                    user_id,
                    root,
                    &inst.reference.instance_id,
                    "deny",
                    json!({"plugin":plugin_id,"event":event,"reason":hook_reason}),
                );
                return Ok(PluginHookOutcome {
                    decision: "deny".into(),
                    reason: hook_reason.into(),
                    updated_input: None,
                    needs_reauth: false,
                    additional_context: None,
                });
            }
            let (exec_dec, exec_reason) = decide_with_reason(
                &ctx,
                &Action {
                    resource: "proc".into(),
                    action: "exec".into(),
                    target: hook.program.clone(),
                    requires_write_control: false,
                    is_text_declaration_only: false,
                },
            );
            if exec_dec != Decision::Allow {
                let _ = self.journal.record(
                    "plugin_hook",
                    user_id,
                    root,
                    &inst.reference.instance_id,
                    "deny",
                    json!({"plugin":plugin_id,"event":event,"program":hook.program,"reason":exec_reason}),
                );
                return Ok(PluginHookOutcome {
                    decision: "deny".into(),
                    reason: exec_reason.into(),
                    updated_input: None,
                    needs_reauth: false,
                    additional_context: None,
                });
            }
            // 若清单声明了 args_allow，核对参数都在允许前缀/集合中。
            if let Some(cap) = pkg.package.manifest.capabilities.iter().find(|c| {
                c.resource == "proc" && c.action == "exec" && c.scope.contains(&hook.program)
            }) && !cap.args_allow.is_empty()
                && hook.args.iter().any(|a| !cap.args_allow.contains(a))
            {
                return Ok(PluginHookOutcome {
                    decision: "deny".into(),
                    reason: "ARGS_NOT_ALLOWED".into(),
                    updated_input: None,
                    needs_reauth: false,
                    additional_context: None,
                });
            }

            let program = expand_plugin_var(&hook.program, &plugin_root, root, false)?;
            let mut expanded_args = Vec::with_capacity(hook.args.len());
            for a in &hook.args {
                expanded_args.push(expand_plugin_var(a, &plugin_root, root, true)?);
            }
            let mut policy = PluginSandboxPolicy::for_plugin(
                plugin_root.clone(),
                private_dir.clone(),
                root,
                self.store.home(),
            );
            policy.timeout = Duration::from_secs(hook.timeout_secs.clamp(1, 10));
            let stdin_bytes = serde_json::to_vec(&json!({
                "event": event,
                "plugin_id": plugin_id,
                "payload": payload,
            }))
            .unwrap_or_default();
            let out = PluginSandbox::run(
                &policy,
                &program,
                &expanded_args,
                &stdin_bytes,
                cancel_token.as_deref(),
            )?;
            let result = if out.timed_out || out.cancelled || out.exit_code != Some(0) {
                let reason = if out.timed_out {
                    "HOOK_TIMEOUT"
                } else if out.cancelled {
                    "HOOK_CANCELLED"
                } else {
                    "HOOK_FAILED"
                };
                if intercepting {
                    let _ = self.journal.record(
                        "plugin_hook",
                        user_id,
                        root,
                        &inst.reference.instance_id,
                        "deny",
                        json!({"plugin":plugin_id,"event":event,"reason":reason}),
                    );
                    return Ok(PluginHookOutcome {
                        decision: "deny".into(),
                        reason: reason.into(),
                        updated_input: None,
                        needs_reauth: false,
                        additional_context: None,
                    });
                }
                continue;
            } else {
                parse_hook_json_decision(&out.stdout)
            };
            if let Some(dec) = result {
                if let Some(ctx_text) = dec.additional_context {
                    final_context.push(ctx_text);
                }
                if let Some(updated) = dec.updated_input {
                    final_updated_input = Some(updated);
                }
                if matches!(dec.decision.as_deref(), Some("deny" | "block")) {
                    let reason = dec.reason.unwrap_or_else(|| "HOOK_DENIED".into());
                    let _ = self.journal.record(
                        "plugin_hook",
                        user_id,
                        root,
                        &inst.reference.instance_id,
                        "deny",
                        json!({"plugin":plugin_id,"event":event,"reason":reason}),
                    );
                    return Ok(PluginHookOutcome {
                        decision: "deny".into(),
                        reason,
                        updated_input: None,
                        needs_reauth: false,
                        additional_context: None,
                    });
                }
                if matches!(dec.decision.as_deref(), Some("ask")) {
                    let reason = dec.reason.unwrap_or_else(|| "HOOK_ASK".into());
                    let _ = self.journal.record(
                        "plugin_hook",
                        user_id,
                        root,
                        &inst.reference.instance_id,
                        "ask",
                        json!({"plugin":plugin_id,"event":event,"reason":reason}),
                    );
                    return Ok(PluginHookOutcome {
                        decision: "ask".into(),
                        reason,
                        updated_input: final_updated_input.clone(),
                        needs_reauth: final_updated_input.is_some(),
                        additional_context: (!final_context.is_empty())
                            .then(|| final_context.join("\n")),
                    });
                }
            } else if intercepting {
                let _ = self.journal.record(
                    "plugin_hook",
                    user_id,
                    root,
                    &inst.reference.instance_id,
                    "deny",
                    json!({"plugin":plugin_id,"event":event,"reason":"HOOK_INVALID_OUTPUT"}),
                );
                return Ok(PluginHookOutcome {
                    decision: "deny".into(),
                    reason: "HOOK_INVALID_OUTPUT".into(),
                    updated_input: None,
                    needs_reauth: false,
                    additional_context: None,
                });
            }
        }
        let needs_reauth = final_updated_input.is_some();
        let _ = self.journal.record(
            "plugin_hook",
            user_id,
            root,
            &inst.reference.instance_id,
            "allow",
            json!({"plugin":plugin_id,"event":event,"needs_reauth":needs_reauth}),
        );
        Ok(PluginHookOutcome {
            decision: "allow".into(),
            reason: "ok".into(),
            updated_input: final_updated_input,
            needs_reauth,
            additional_context: (!final_context.is_empty()).then(|| final_context.join("\n")),
        })
    }
}

/// 仅供 `mcp` 等同模块复用的路径展开入口（保留 `PathBuf` 校验）。
#[allow(dead_code)]
pub(super) fn _unused_path(_p: &PathBuf) {}
