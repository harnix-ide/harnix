//! WASM 和进程工具共用清单、参数校验和权限判断。
use super::{PluginError, PluginHost, RequestContext};
use harnix_agent::{PluginToolCall, PluginToolResult, provider::ToolSpec};
use harnix_plugin::{Action, AgentLimits, CallContext, Decision, HandlerKind, manifest::ToolDecl};
use serde_json::{Value, json};

/// 工具发现、调用和事件分发都按同一个目录和当前授权判断。查询权限不会启动插件。
pub(super) struct ToolAccess(pub(super) CallContext);

impl ToolAccess {
    pub(super) fn new(
        catalog: &super::scope::WorkspaceCatalog,
        grants: &super::store::WorkspaceGrantsRecord,
        user: &str,
        id: &str,
    ) -> Option<Self> {
        let instance = catalog.instances.get(id)?;
        let pkg = &catalog.resources.get(id)?.package;
        if !matches!(
            instance.state,
            harnix_plugin::State::Loaded | harnix_plugin::State::Active
        ) {
            return None;
        }
        Some(Self(CallContext {
            user_id: user.into(),
            workspace: catalog.workspace_root.to_string_lossy().into_owned(),
            package: pkg.package_ref.clone(),
            target_instance: instance.reference.clone(),
            active_instance: Some(instance.reference.clone()),
            has_workspace_access: true,
            has_write_control: false,
            manifest_capabilities: pkg.manifest.capabilities.clone(),
            grants: grants.grants.get(id).cloned().unwrap_or_default(),
            host_policy_denies: Vec::new(),
            caller_allows: true,
            agent_limits: AgentLimits::default(),
            interactive: false,
        }))
    }

    pub(super) fn allows(&self, resource: &str, action: &str, target: &str) -> bool {
        harnix_plugin::decide(
            &self.0,
            &Action {
                resource: resource.into(),
                action: action.into(),
                target: target.into(),
                requires_write_control: false,
                is_text_declaration_only: false,
            },
        ) == Decision::Allow
    }
}
pub(super) fn tool_spec(
    pkg: &super::verify::VerifiedPackage,
    tool: &harnix_plugin::manifest::ToolDecl,
) -> Option<ToolSpec> {
    let input_schema = match &tool.input_schema {
        Some(path) => super::verify::tool_schema(path, &pkg.files).ok()?,
        None => json!({ "type": "object", "properties": {} }),
    };
    Some(ToolSpec {
        name: format!("{}:{}", pkg.package.manifest.id, tool.name),
        description: tool.summary.clone(),
        input_schema,
    })
}

pub(super) fn validate_args(
    pkg: &super::verify::VerifiedPackage,
    tool_decl: &ToolDecl,
    args_json: &str,
) -> Result<Value, PluginError> {
    if args_json.len() > 256 * 1024 {
        return Err(PluginError::new(
            "INVALID_ARGUMENTS",
            "工具参数超过 256 KiB",
        ));
    }
    let invalid = || PluginError::new("INVALID_ARGUMENTS", "工具参数必须是符合声明的 JSON 对象");
    harnix_plugin::manifest::check_json_duplicate_keys(args_json.as_bytes(), "arguments")
        .map_err(|_| invalid())?;
    let args: serde_json::Value = serde_json::from_str(args_json).map_err(|_| invalid())?;
    if !args.is_object() {
        return Err(invalid());
    }
    if let Some(path) = &tool_decl.input_schema {
        let schema = super::verify::tool_schema(path, &pkg.files)
            .map_err(|e| PluginError::new(e.code, e.message))?;
        if !super::config::validate_schema(&schema)?.is_valid(&args) {
            return Err(invalid());
        }
    }
    Ok(args)
}

// 模型侧只使用 ASCII 名。重载后换名，旧回合不能把同名调用交给新代码。
fn alias(instance: &harnix_plugin::InstanceRef, name: &str) -> String {
    let base = format!("{}__{name}", instance.plugin_id);
    let readable: String = base
        .chars()
        .take(37)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let key = json!([
        instance.workspace,
        instance.plugin_id,
        instance.instance_id,
        instance.generation,
        name
    ]);
    let hash = super::journal::sha256_hex(key.to_string().as_bytes());
    format!("plugin__{readable}__{}", &hash[..16])
}

pub(super) struct Target {
    pub id: String,
    pub local: String,
    pub handler: HandlerKind,
    pub revision: u64,
}

impl PluginHost {
    pub(super) fn list_agent_tools(
        &self,
        root: &std::path::Path,
        for_model: bool,
        allow_write: bool,
    ) -> Vec<ToolSpec> {
        let mut specs = Vec::new();
        self.visit_tools(root, allow_write, |pkg, tool, instance, _| {
            if let Some(mut spec) = tool_spec(pkg, tool) {
                if for_model {
                    spec.description = format!("[{}] {}", spec.name, spec.description);
                    spec.name = alias(instance, &tool.name);
                }
                specs.push(spec);
            }
            None
        });
        specs
    }

    pub(super) fn agent_tool_target(
        &self,
        root: &std::path::Path,
        name: &str,
        allow_write: bool,
    ) -> Option<Target> {
        if !name.contains(':') && !name.starts_with("plugin__") {
            return None;
        }
        self.visit_tools(root, allow_write, |_, tool, instance, revision| {
            let matches = match name.split_once(':') {
                Some((id, local)) => instance.plugin_id == id && tool.name == local,
                None => alias(instance, &tool.name) == name,
            };
            if !matches {
                return None;
            }
            Some(Target {
                id: instance.plugin_id.clone(),
                local: tool.name.clone(),
                handler: tool.handler?,
                revision,
            })
        })
    }

    // 列目录和实际执行使用同一套授权判断。查单个工具时不用编译所有工具的 Schema。
    fn visit_tools(
        &self,
        root: &std::path::Path,
        allow_write: bool,
        mut visit: impl FnMut(
            &super::verify::VerifiedPackage,
            &ToolDecl,
            &harnix_plugin::InstanceRef,
            u64,
        ) -> Option<Target>,
    ) -> Option<Target> {
        if !self.runtimes.process && !self.runtimes.wasm {
            return None;
        }
        let snap = self.snapshot(root);
        if snap.resources.is_empty() {
            return None;
        }
        let Ok(batch) = self.store.batch(root) else {
            return None;
        };
        let user = super::current_host_user();
        for (id, pkg) in &snap.resources {
            let manifest = &pkg.package.manifest;
            if manifest.contributions.tools.is_empty() || self.check_running(root, id).is_err() {
                continue;
            }
            let Some(access) = ToolAccess::new(&snap, &batch.grants, &user, id) else {
                continue;
            };
            let process_allowed = self.runtimes.process
                && manifest
                    .runtime
                    .as_ref()
                    .and_then(|r| r.process.as_ref())
                    .is_some_and(|p| {
                        p.transport == "stdio"
                            && harnix_plugin::normalize_rel_path(&p.entry).is_some_and(|entry| {
                                access.allows("proc", "exec", &entry)
                                    && harnix_plugin::capability::allows_command(
                                        &manifest.capabilities,
                                        &entry,
                                        &p.args,
                                    )
                            })
                    });
            for tool in &manifest.contributions.tools {
                let Some(handler) = tool.handler else {
                    continue;
                };
                let enabled = match handler {
                    HandlerKind::Wasm => cfg!(feature = "wasm-plugins") && self.runtimes.wasm,
                    HandlerKind::Process => process_allowed,
                };
                if !enabled
                    || (!allow_write && !tool.read_only)
                    || !access.allows("agent", "tool.register", &tool.name)
                {
                    continue;
                }
                if let Some(found) = visit(pkg, tool, &access.0.target_instance, snap.revision) {
                    return Some(found);
                }
            }
        }
        None
    }

    pub(super) async fn invoke_process_tool(
        &self,
        ctx: &RequestContext,
        target: &Target,
        call: &PluginToolCall,
    ) -> Result<PluginToolResult, PluginError> {
        let id = &target.id;
        let snap = self.snapshot(&ctx.workspace_root);
        let pkg = snap.resources.get(id).ok_or_else(super::batch::stale)?;
        let tool = pkg
            .package
            .manifest
            .contributions
            .tools
            .iter()
            .find(|t| t.name == target.local && t.handler == Some(HandlerKind::Process))
            .ok_or_else(super::batch::stale)?;
        let check = || {
            self.require_grant(
                ctx,
                id,
                Action {
                    resource: "agent".into(),
                    action: "tool.register".into(),
                    target: tool.name.clone(),
                    requires_write_control: !tool.read_only,
                    is_text_declaration_only: false,
                },
            )?;
            self.require_svn_vcs_grant(ctx, id, &tool.name)
        };
        check()?;
        validate_args(pkg, tool, &call.arguments_json)?;
        let params =
            json!({"name": tool.name,"arguments_json":call.arguments_json,"call_id":call.call_id});
        let audit = |status| {
            self.journal.record(
                "plugin_agent_tool",
                &ctx.user_id,
                &ctx.workspace_root,
                id,
                status,
                json!({"tool":tool.name,"call_id":call.call_id,"backend":"process"}),
            )
        };
        audit("started")?;
        let result = self
            .call_process(ctx, id, "tools.invoke_tool", params.to_string())
            .await
            .and_then(|out| {
                check()?;
                let raw = if out.chunks.is_empty() {
                    out.result_json.as_bytes()
                } else {
                    &out.chunks
                };
                if raw.len() > 1024 * 1024 {
                    return Err(PluginError::new(
                        "FRAME_TOO_LARGE",
                        "进程工具输出超过 1 MiB",
                    ));
                }
                #[derive(serde::Deserialize)]
                struct Output {
                    content: String,
                    #[serde(default)]
                    is_error: bool,
                }
                let output: Output = serde_json::from_slice(raw)
                    .map_err(|_| PluginError::new("L3_INVALID_RESULT", "进程工具返回格式错误"))?;
                Ok(PluginToolResult {
                    output: output.content,
                    is_error: output.is_error,
                    ui_card_json: None,
                })
            });
        let _ = audit(if result.as_ref().is_ok_and(|v| !v.is_error) {
            "completed"
        } else {
            "failed"
        });
        result
    }
}
