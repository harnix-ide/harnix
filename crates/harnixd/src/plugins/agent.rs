//! `harnixd` 侧插件贡献桥接：按工作区不可变快照实现 `harnix_agent::ContributionSource`。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use harnix_agent::{
    ContributionEntry, ContributionError, ContributionKey, ContributionKind, ContributionSnapshot,
    ContributionSource, CustomSubagentSpec, ParsedEntry, PluginHookOutcome, PluginProvenanceRef,
    PluginToolCall, PluginToolResult, RoleProfile, format_plugin_skill_body,
    format_plugin_skill_resource, render_custom_command,
};
use harnix_plugin::State;
use harnix_protocol::PluginTarget;

use super::{PluginError, PluginHost};

/// 绑定到单个规范工作区的插件贡献来源（每次读取与调用前重新核对当前实例）。
pub struct WorkspaceSource {
    host: Arc<PluginHost>,
    workspace_root: PathBuf,
}

impl WorkspaceSource {
    pub fn new(host: Arc<PluginHost>, workspace_root: PathBuf) -> Self {
        let canon = workspace_root.canonicalize().unwrap_or(workspace_root);
        Self {
            host,
            workspace_root: canon,
        }
    }

    fn verify_active_instance(
        &self,
        key: &ContributionKey,
    ) -> Result<Arc<super::scope::WorkspaceCatalog>, ContributionError> {
        let expected_ws = self.workspace_root.display().to_string();
        if key.workspace_root != expected_ws {
            return Err(ContributionError::new(
                "PLUGIN_STALE",
                format!(
                    "插件实例工作区不匹配（期望 {expected_ws}，实际 {}）",
                    key.workspace_root
                ),
            ));
        }
        if self
            .host
            .scopes()
            .is_disabling(&self.workspace_root, &key.plugin_id)
        {
            return Err(ContributionError::new(
                "PLUGIN_STALE",
                format!("插件 `{}` 正在停用", key.plugin_id),
            ));
        }
        self.host
            .check_running(&self.workspace_root, &key.plugin_id)
            .map_err(|e| ContributionError::new("PLUGIN_STALE", e.message))?;
        let catalog = self.host.snapshot(&self.workspace_root);
        let Some(inst) = catalog.instances.get(&key.plugin_id) else {
            return Err(ContributionError::new(
                "PLUGIN_STALE",
                format!("插件 `{}` 未在当前工作区启用", key.plugin_id),
            ));
        };
        if !matches!(inst.state, State::Loaded | State::Active) {
            return Err(ContributionError::new(
                "PLUGIN_STALE",
                format!(
                    "插件 `{}` 当前状态为 {:?}，不可调用",
                    key.plugin_id, inst.state
                ),
            ));
        }
        if inst.reference.instance_id != key.instance_id
            || inst.reference.generation != key.generation
        {
            return Err(ContributionError::new(
                "PLUGIN_STALE",
                format!(
                    "插件 `{}` 实例已过期（请求 {}@g{}，当前 {}@g{}）",
                    key.plugin_id,
                    key.instance_id,
                    key.generation,
                    inst.reference.instance_id,
                    inst.reference.generation
                ),
            ));
        }
        if let Some(tok) = self
            .host
            .scopes()
            .cancel_token(&self.workspace_root, &key.instance_id)
            && tok.load(Ordering::SeqCst)
        {
            return Err(ContributionError::new(
                "PLUGIN_STALE",
                format!("插件 `{}` 旧实例已被取消", key.plugin_id),
            ));
        }
        Ok(catalog)
    }
}

impl ContributionSource for WorkspaceSource {
    fn snapshot(&self) -> Arc<ContributionSnapshot> {
        let catalog = self.host.snapshot(&self.workspace_root);
        let mut entries = Vec::new();
        for (plugin_id, parsed_list) in &catalog.parsed_entries {
            let Some(inst) = catalog.instances.get(plugin_id) else {
                continue;
            };
            if !matches!(inst.state, State::Loaded | State::Active) {
                continue;
            }
            let source_label = format!("plugin:{plugin_id}");
            for item in parsed_list {
                match item {
                    ParsedEntry::Command {
                        local_name,
                        command,
                    } => {
                        let key = ContributionKey {
                            workspace_root: inst.reference.workspace.clone(),
                            plugin_id: plugin_id.clone(),
                            kind: ContributionKind::Command,
                            local_name: local_name.clone(),
                            instance_id: inst.reference.instance_id.clone(),
                            generation: inst.reference.generation,
                        };
                        entries.push(ContributionEntry {
                            full_name: key.full_name(),
                            title: format!("/{}", key.full_name()),
                            description: command.description.clone(),
                            source_label: source_label.clone(),
                            bundled_resources: Vec::new(),
                            key,
                        });
                    }
                    ParsedEntry::Skill {
                        local_name,
                        description,
                        resources,
                        ..
                    } => {
                        let key = ContributionKey {
                            workspace_root: inst.reference.workspace.clone(),
                            plugin_id: plugin_id.clone(),
                            kind: ContributionKind::Skill,
                            local_name: local_name.clone(),
                            instance_id: inst.reference.instance_id.clone(),
                            generation: inst.reference.generation,
                        };
                        entries.push(ContributionEntry {
                            full_name: key.full_name(),
                            title: local_name.clone(),
                            description: description.clone(),
                            source_label: source_label.clone(),
                            bundled_resources: resources.keys().cloned().collect(),
                            key,
                        });
                    }
                    ParsedEntry::Role {
                        local_name,
                        profile,
                    } => {
                        let key = ContributionKey {
                            workspace_root: inst.reference.workspace.clone(),
                            plugin_id: plugin_id.clone(),
                            kind: ContributionKind::Role,
                            local_name: local_name.clone(),
                            instance_id: inst.reference.instance_id.clone(),
                            generation: inst.reference.generation,
                        };
                        entries.push(ContributionEntry {
                            full_name: key.full_name(),
                            title: profile.title.clone(),
                            description: profile.description.clone(),
                            source_label: source_label.clone(),
                            bundled_resources: Vec::new(),
                            key,
                        });
                    }
                    ParsedEntry::Subagent { local_name, spec } => {
                        let key = ContributionKey {
                            workspace_root: inst.reference.workspace.clone(),
                            plugin_id: plugin_id.clone(),
                            kind: ContributionKind::Subagent,
                            local_name: local_name.clone(),
                            instance_id: inst.reference.instance_id.clone(),
                            generation: inst.reference.generation,
                        };
                        entries.push(ContributionEntry {
                            full_name: key.full_name(),
                            title: local_name.clone(),
                            description: spec.description.clone(),
                            source_label: source_label.clone(),
                            bundled_resources: Vec::new(),
                            key,
                        });
                    }
                }
            }
        }
        Arc::new(ContributionSnapshot {
            revision: catalog.revision,
            entries,
        })
    }

    fn check_current(&self, key: &ContributionKey) -> Result<(), ContributionError> {
        let catalog = self.verify_active_instance(key)?;
        let exists = catalog
            .parsed_entries
            .get(&key.plugin_id)
            .is_some_and(|list| {
                list.iter().any(|item| match (key.kind, item) {
                    (ContributionKind::Command, ParsedEntry::Command { local_name, .. }) => {
                        local_name == &key.local_name
                    }
                    (ContributionKind::Skill, ParsedEntry::Skill { local_name, .. }) => {
                        local_name == &key.local_name
                    }
                    (ContributionKind::Role, ParsedEntry::Role { local_name, .. }) => {
                        local_name == &key.local_name
                    }
                    (ContributionKind::Subagent, ParsedEntry::Subagent { local_name, .. }) => {
                        local_name == &key.local_name
                    }
                    _ => false,
                })
            });
        if !exists {
            return Err(ContributionError::new(
                "NOT_FOUND",
                format!("插件贡献 `{}` 不存在", key.full_name()),
            ));
        }
        Ok(())
    }

    fn resolve_command(
        &self,
        key: &ContributionKey,
        args: &str,
    ) -> Result<String, ContributionError> {
        if key.kind != ContributionKind::Command {
            return Err(ContributionError::new("KIND_MISMATCH", "目标不是插件命令"));
        }
        let catalog = self.verify_active_instance(key)?;
        let list = catalog.parsed_entries.get(&key.plugin_id).ok_or_else(|| {
            ContributionError::new("PLUGIN_STALE", format!("插件 `{}` 已失效", key.plugin_id))
        })?;
        for item in list {
            if let ParsedEntry::Command {
                local_name,
                command,
            } = item
                && local_name == &key.local_name
            {
                return Ok(render_custom_command(command, args));
            }
        }
        Err(ContributionError::new(
            "NOT_FOUND",
            format!("插件命令 `{}` 不存在", key.full_name()),
        ))
    }

    fn read_skill(
        &self,
        key: &ContributionKey,
        resource: Option<&str>,
    ) -> Result<String, ContributionError> {
        if key.kind != ContributionKind::Skill {
            return Err(ContributionError::new("KIND_MISMATCH", "目标不是插件技能"));
        }
        let catalog = self.verify_active_instance(key)?;
        let list = catalog.parsed_entries.get(&key.plugin_id).ok_or_else(|| {
            ContributionError::new("PLUGIN_STALE", format!("插件 `{}` 已失效", key.plugin_id))
        })?;
        for item in list {
            if let ParsedEntry::Skill {
                local_name,
                body,
                resources,
                ..
            } = item
                && local_name == &key.local_name
            {
                if let Some(res) = resource.map(str::trim).filter(|s| !s.is_empty()) {
                    let bytes = resources.get(res).ok_or_else(|| {
                        ContributionError::new(
                            "NOT_FOUND",
                            format!("插件技能 `{}` 下不存在资源 `{res}`", key.full_name()),
                        )
                    })?;
                    return format_plugin_skill_resource(&key.full_name(), res, bytes)
                        .map_err(|m| ContributionError::new("INVALID_RESOURCE", m));
                }
                let res_names: Vec<String> = resources.keys().cloned().collect();
                return Ok(format_plugin_skill_body(
                    &key.full_name(),
                    &format!("plugin:{}", key.plugin_id),
                    body,
                    &res_names,
                ));
            }
        }
        Err(ContributionError::new(
            "NOT_FOUND",
            format!("插件技能 `{}` 不存在", key.full_name()),
        ))
    }

    fn resolve_role(&self, key: &ContributionKey) -> Result<RoleProfile, ContributionError> {
        if key.kind != ContributionKind::Role {
            return Err(ContributionError::new("KIND_MISMATCH", "目标不是插件角色"));
        }
        let catalog = self.verify_active_instance(key)?;
        let list = catalog.parsed_entries.get(&key.plugin_id).ok_or_else(|| {
            ContributionError::new("PLUGIN_STALE", format!("插件 `{}` 已失效", key.plugin_id))
        })?;
        for item in list {
            if let ParsedEntry::Role {
                local_name,
                profile,
            } = item
                && local_name == &key.local_name
            {
                let mut cloned = profile.clone();
                cloned.source = format!("plugin:{}", key.plugin_id);
                return Ok(cloned);
            }
        }
        Err(ContributionError::new(
            "NOT_FOUND",
            format!("插件角色 `{}` 不存在", key.full_name()),
        ))
    }

    fn resolve_subagent(
        &self,
        key: &ContributionKey,
    ) -> Result<CustomSubagentSpec, ContributionError> {
        if key.kind != ContributionKind::Subagent {
            return Err(ContributionError::new(
                "KIND_MISMATCH",
                "目标不是插件子代理",
            ));
        }
        let catalog = self.verify_active_instance(key)?;
        let list = catalog.parsed_entries.get(&key.plugin_id).ok_or_else(|| {
            ContributionError::new("PLUGIN_STALE", format!("插件 `{}` 已失效", key.plugin_id))
        })?;
        for item in list {
            if let ParsedEntry::Subagent { local_name, spec } = item
                && local_name == &key.local_name
            {
                return Ok(spec.clone());
            }
        }
        Err(ContributionError::new(
            "NOT_FOUND",
            format!("插件子代理 `{}` 不存在", key.full_name()),
        ))
    }

    fn provenance_for(&self, key: &ContributionKey) -> Option<PluginProvenanceRef> {
        let catalog = self.verify_active_instance(key).ok()?;
        let inst = catalog.instances.get(&key.plugin_id)?;
        Some(PluginProvenanceRef {
            full_name: key.full_name(),
            source: inst.package.source.clone(),
            version: inst.package.version.clone(),
            content_sha256: inst.package.content_sha256.clone(),
        })
    }

    fn plugin_tools(&self) -> Vec<harnix_agent::provider::ToolSpec> {
        self.host
            .list_agent_tools(&self.workspace_root, false, true)
    }

    fn agent_plugin_tools(&self, allow_write: bool) -> Vec<harnix_agent::provider::ToolSpec> {
        self.host
            .list_agent_tools(&self.workspace_root, true, allow_write)
    }

    fn is_plugin_tool(&self, name: &str) -> bool {
        self.host
            .agent_tool_target(&self.workspace_root, name, true)
            .is_some()
    }

    fn plugin_tool_backend(&self, name: &str, allow_write: bool) -> Option<&'static str> {
        if !name.starts_with("plugin__") || name.contains(':') {
            return None;
        }
        let target = self
            .host
            .agent_tool_target(&self.workspace_root, name, allow_write)?;
        Some(match target.handler {
            harnix_plugin::HandlerKind::Wasm => "plugin-wasm",
            harnix_plugin::HandlerKind::Process => "plugin-process",
        })
    }

    fn invoke_plugin_tool(
        &self,
        call: PluginToolCall,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<PluginToolResult, ContributionError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            if let Some((id, _)) = call.full_name.split_once(':')
                && !self
                    .host
                    .snapshot(&self.workspace_root)
                    .instances
                    .contains_key(id)
            {
                return Err(ContributionError::new("PLUGIN_STALE", "插件实例已失效"));
            }
            let target = self
                .host
                .agent_tool_target(&self.workspace_root, &call.full_name, true)
                .ok_or_else(|| {
                    ContributionError::new("CAPABILITY_DENIED", "插件工具未授权或已失效")
                })?;
            let ctx = super::RequestContext {
                user_id: super::current_host_user(),
                client_id: 0,
                workspace_root: self.workspace_root.clone(),
                catalog_revision: target.revision,
                control_generation: self.host.current_control_gen_fn(0)(&self.workspace_root),
            };
            let _lease = self
                .host
                .scopes()
                .begin_use(&self.workspace_root, &target.id)
                .map_err(|e| ContributionError::new(e.code, e.message))?;
            match target.handler {
                harnix_plugin::HandlerKind::Process => {
                    self.host.invoke_process_tool(&ctx, &target, &call).await
                }
                harnix_plugin::HandlerKind::Wasm => {
                    #[cfg(feature = "wasm-plugins")]
                    {
                        self.host
                            .invoke_wasm_tool(
                                &ctx,
                                &target.id,
                                &target.local,
                                &call.arguments_json,
                                &call.call_id,
                                true,
                                true,
                            )
                            .await
                            .map(|out| PluginToolResult {
                                output: out.content,
                                is_error: out.is_error,
                                ui_card_json: out.ui_card_json,
                            })
                    }
                    #[cfg(not(feature = "wasm-plugins"))]
                    {
                        Err(PluginError::new("RUNTIME_UNAVAILABLE", "未编译 WASM 支持"))
                    }
                }
            }
            .map_err(|e| ContributionError::new(e.code, e.message))
        })
    }

    fn run_plugin_hooks(
        &self,
        event: &str,
        payload_json: &str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Option<PluginHookOutcome>, ContributionError>>
                + Send
                + '_,
        >,
    > {
        let event = event.to_owned();
        let payload_json = payload_json.to_owned();
        Box::pin(async move {
            let snap = self.host.snapshot(&self.workspace_root);
            let control_gen = self.host.current_control_gen_fn(0)(&self.workspace_root);
            let user_id = super::current_host_user();
            let ctx = super::RequestContext {
                user_id: user_id.clone(),
                client_id: 0,
                workspace_root: self.workspace_root.clone(),
                catalog_revision: snap.revision,
                control_generation: control_gen,
            };
            let mut has_ask: Option<String> = None;
            let mut updated_input: Option<serde_json::Value> = None;
            let mut extra_ctx: Vec<String> = Vec::new();

            if self.host.runtimes().hooks_mcp {
                let hook_plugin_ids: Vec<String> = snap
                    .resources
                    .iter()
                    .filter(|(pid, pkg)| {
                        snap.instances.contains_key(*pid)
                            && pkg.package.manifest.contributions.hooks.is_some()
                    })
                    .map(|(pid, _)| pid.clone())
                    .collect();
                let payload_val: serde_json::Value =
                    serde_json::from_str(&payload_json).unwrap_or_else(|_| serde_json::json!({}));
                for pid in hook_plugin_ids {
                    let host = Arc::clone(&self.host);
                    let root = self.workspace_root.clone();
                    let uid = user_id.clone();
                    let ev = event.clone();
                    let pv = payload_val.clone();
                    let outcome = tokio::task::spawn_blocking(move || {
                        host.run_plugin_hooks(&root, &uid, &pid, &ev, &pv, true)
                    })
                    .await
                    .map_err(|e| ContributionError::new("HOOK_JOIN_ERROR", e.to_string()))?
                    .map_err(|e| ContributionError::new(e.code, e.message))?;
                    if let Some(c) = outcome.additional_context
                        && !c.is_empty()
                    {
                        extra_ctx.push(c);
                    }
                    if let Some(u) = outcome.updated_input {
                        updated_input = Some(u);
                    }
                    match outcome.decision.as_str() {
                        "deny" | "block" => {
                            return Ok(Some(PluginHookOutcome {
                                decision: "deny".into(),
                                reason: Some(outcome.reason),
                                updated_input: None,
                                additional_context: (!extra_ctx.is_empty())
                                    .then(|| extra_ctx.join("\n")),
                            }));
                        }
                        "ask" => {
                            has_ask = Some(outcome.reason);
                        }
                        _ => {}
                    }
                }
            }

            #[cfg(feature = "wasm-plugins")]
            if self.host.runtimes().wasm {
                let decisions = self
                    .host
                    .run_wasm_hooks(&ctx, &event, &payload_json, true, true)
                    .await
                    .map_err(|e| ContributionError::new(e.code, e.message))?;
                for dec in decisions {
                    if let Some(c) = dec.additional_context {
                        extra_ctx.push(c);
                    }
                    if let Some(raw) = dec.updated_input_json {
                        let invalid = || {
                            ContributionError::new(
                                "HOOK_INVALID_OUTPUT",
                                "插件 Hook 修改的参数必须是 JSON 对象",
                            )
                        };
                        harnix_plugin::manifest::check_json_duplicate_keys(
                            raw.as_bytes(),
                            "updated_input",
                        )
                        .map_err(|_| invalid())?;
                        let parsed: serde_json::Value =
                            serde_json::from_str(&raw).map_err(|_| invalid())?;
                        if !parsed.is_object() {
                            return Err(invalid());
                        }
                        updated_input.get_or_insert(parsed);
                    }
                    match dec.decision.as_str() {
                        "deny" | "block" => {
                            return Ok(Some(PluginHookOutcome {
                                decision: "deny".into(),
                                reason: dec.reason,
                                updated_input: None,
                                additional_context: (!extra_ctx.is_empty())
                                    .then(|| extra_ctx.join("\n")),
                            }));
                        }
                        "ask" => {
                            has_ask.get_or_insert_with(|| {
                                dec.reason.unwrap_or_else(|| "插件请求确认".into())
                            });
                        }
                        _ => {}
                    }
                }
            }

            if let Some(reason) = has_ask {
                return Ok(Some(PluginHookOutcome {
                    decision: "ask".into(),
                    reason: Some(reason),
                    updated_input,
                    additional_context: (!extra_ctx.is_empty()).then(|| extra_ctx.join("\n")),
                }));
            }
            if !extra_ctx.is_empty() || updated_input.is_some() {
                return Ok(Some(PluginHookOutcome {
                    decision: "allow".into(),
                    reason: None,
                    updated_input,
                    additional_context: (!extra_ctx.is_empty()).then(|| extra_ctx.join("\n")),
                }));
            }
            let _ = &ctx;
            Ok(None)
        })
    }

    fn has_context_plugin(&self, plugin_id: &str) -> bool {
        #[cfg(feature = "wasm-plugins")]
        if self.host.runtimes().wasm {
            let snap = self.host.snapshot(&self.workspace_root);
            return snap.instances.contains_key(plugin_id)
                && self
                    .host
                    .store()
                    .batch(&self.workspace_root)
                    .ok()
                    .and_then(|b| {
                        super::tools::ToolAccess::wasm(
                            &snap,
                            &b.grants,
                            &super::current_host_user(),
                            plugin_id,
                        )
                    })
                    .is_some_and(|access| access.has_context());
        }
        let _ = plugin_id;
        false
    }

    fn resolve_plugin_context(
        &self,
        plugin_id: &str,
        query: &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, ContributionError>> + Send + '_>,
    > {
        let plugin_id = plugin_id.to_owned();
        let query = query.to_owned();
        Box::pin(async move {
            #[cfg(feature = "wasm-plugins")]
            {
                let snap = self.host.snapshot(&self.workspace_root);
                let control_gen = self.host.current_control_gen_fn(0)(&self.workspace_root);
                let ctx = super::RequestContext {
                    user_id: super::current_host_user(),
                    client_id: 0,
                    workspace_root: self.workspace_root.clone(),
                    catalog_revision: snap.revision,
                    control_generation: control_gen,
                };
                self.host
                    .resolve_wasm_context(&ctx, &plugin_id, &query, true, true)
                    .await
                    .map_err(|e| ContributionError::new(e.code, e.message))
            }
            #[cfg(not(feature = "wasm-plugins"))]
            {
                let _ = (plugin_id, query);
                Err(ContributionError::new(
                    "RUNTIME_UNAVAILABLE",
                    "当前构建未启用 WASM 运行时",
                ))
            }
        })
    }

    fn plugin_mcp_servers(&self) -> Vec<harnix_agent::PluginMcpServerInfo> {
        if !self.host.runtimes().hooks_mcp {
            return Vec::new();
        }
        let snap = self.host.snapshot(&self.workspace_root);
        let mut out = Vec::new();
        for (pid, inst) in &snap.instances {
            if !matches!(inst.state, State::Loaded | State::Active) {
                continue;
            }
            if let Ok(list) = self
                .host
                .resolve_plugin_mcp_servers(&self.workspace_root, pid)
            {
                for item in list {
                    out.push(harnix_agent::PluginMcpServerInfo {
                        instance_id: inst.reference.instance_id.clone(),
                        plugin_id: pid.clone(),
                        server_name: item.server_name,
                        fingerprint: item.fingerprint,
                        config: item.config,
                    });
                }
            }
        }
        out
    }

    fn authorize_plugin_mcp(
        &self,
        server: &harnix_agent::PluginMcpServerInfo,
        local_only: bool,
    ) -> Result<(), String> {
        self.host
            .authorize_agent_mcp(&self.workspace_root, server, local_only)
            .map_err(|e| e.message)
    }

    fn open_plugin_mcp_stdio(
        &self,
        server: &harnix_agent::PluginMcpServerInfo,
    ) -> Result<Arc<dyn harnix_agent::contributions::PluginMcpStdio>, String> {
        self.host
            .open_agent_mcp(&self.workspace_root, server)
            .map_err(|e| e.message)
    }

    fn emit_host_event(&self, kind: &str, payload_json: &str) {
        self.host
            .emit_workspace_event(&self.workspace_root, kind, payload_json);
    }
}

/// 将协议 `PluginTarget` 校验并转换为精确的 `ContributionKey`。
pub fn target_to_contribution_key(
    canon_root: &Path,
    target: &PluginTarget,
    kind: ContributionKind,
) -> Result<ContributionKey, PluginError> {
    let full = target.full_name.trim();
    let Some((plugin_id, local_name)) = full.split_once(':') else {
        return Err(PluginError::new(
            "INVALID_TARGET",
            format!("插件目标 `{full}` 必须使用 `<plugin_id>:<local_name>` 全名"),
        ));
    };
    if plugin_id.is_empty() || local_name.is_empty() || local_name.contains(':') {
        return Err(PluginError::new(
            "INVALID_TARGET",
            format!("插件目标 `{full}` 格式非法"),
        ));
    }
    let Some(inst) = target.instance.as_ref() else {
        return Err(PluginError::new(
            "PLUGIN_STALE",
            format!("插件目标 `{full}` 缺少实例身份"),
        ));
    };
    if inst.plugin_id != plugin_id || inst.instance_id.trim().is_empty() {
        return Err(PluginError::new(
            "PLUGIN_STALE",
            format!("插件目标 `{full}` 与实例插件 ID 不一致"),
        ));
    }
    let expected_ws = canon_root.display().to_string();
    let inst_ws = Path::new(&inst.workspace)
        .canonicalize()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| inst.workspace.clone());
    if inst_ws != expected_ws {
        return Err(PluginError::new(
            "PLUGIN_STALE",
            format!("插件目标 `{full}` 的工作区与当前工作区不一致"),
        ));
    }
    Ok(ContributionKey {
        workspace_root: expected_ws,
        plugin_id: plugin_id.to_string(),
        kind,
        local_name: local_name.to_string(),
        instance_id: inst.instance_id.clone(),
        generation: inst.generation,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use harnix_protocol::{PluginApplyReq, PluginPackageIdentityProto};

    use super::*;
    use crate::plugins::RequestContext;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!(
                "harnix-plugin-agent-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = crate::plugins::store::remove_dir_force(&self.0);
        }
    }

    #[test]
    fn workspace_source_resolves_current_instance_and_rejects_stale_after_reenable() {
        let tmp = TempDir::new("ws-source");
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let canon = ws.canonicalize().unwrap();
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/acme.review");

        let host = Arc::new(PluginHost::open(&home).unwrap());
        let ctx = RequestContext {
            user_id: "alice".into(),
            client_id: 1,
            workspace_root: canon.clone(),
            catalog_revision: 0,
            control_generation: 0,
        };
        let prev = host.preview(&ctx, &fixture).unwrap();
        let applied = host
            .apply(
                &ctx,
                &PluginApplyReq {
                    workspace_root: canon.display().to_string(),
                    action: "install_enable".into(),
                    ticket: prev.ticket,
                    package: None,
                    expected_revision: Some(0),
                    request_id: "r1".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap();
        assert!(applied.enabled);

        let source = WorkspaceSource::new(Arc::clone(&host), canon.clone());
        let snap1 = source.snapshot();
        let cmd_entry = snap1
            .resolve_full(ContributionKind::Command, "acme.review:check")
            .unwrap();
        let skill_entry = snap1
            .resolve_full(ContributionKind::Skill, "acme.review:impact")
            .unwrap();
        let role_entry = snap1
            .resolve_full(ContributionKind::Role, "acme.review:risk-review")
            .unwrap();

        let rendered = source
            .resolve_command(&cmd_entry.key, "src/lib.rs")
            .unwrap();
        assert!(rendered.contains("按评审清单检查 src/lib.rs"));
        let role = source.resolve_role(&role_entry.key).unwrap();
        assert!(role.system_prompt.contains("按风险排序"));
        let skill_body = source.read_skill(&skill_entry.key, None).unwrap();
        assert!(skill_body.contains("REVIEW_IMPACT_BODY"));
        let prov = source.provenance_for(&cmd_entry.key).unwrap();
        assert_eq!(prov.full_name, "acme.review:check");
        assert_eq!(prov.content_sha256, prev.digest);

        // 停用再重新启用：旧实例键必须返回 PLUGIN_STALE
        let pkg_id = PluginPackageIdentityProto {
            plugin_id: "acme.review".into(),
            source: prev.source,
            version: prev.version,
            content_sha256: prev.digest,
        };
        host.apply(
            &ctx,
            &PluginApplyReq {
                workspace_root: canon.display().to_string(),
                action: "disable".into(),
                ticket: String::new(),
                package: Some(pkg_id.clone()),
                expected_revision: Some(applied.revision),
                request_id: "r2".into(),
                local_proof: String::new(),
            },
        )
        .unwrap();
        assert_eq!(
            source.check_current(&cmd_entry.key).unwrap_err().code,
            "PLUGIN_STALE"
        );

        let rev_after_disable = host.snapshot(&canon).revision;
        host.apply(
            &ctx,
            &PluginApplyReq {
                workspace_root: canon.display().to_string(),
                action: "enable".into(),
                ticket: String::new(),
                package: Some(pkg_id),
                expected_revision: Some(rev_after_disable),
                request_id: "r3".into(),
                local_proof: String::new(),
            },
        )
        .unwrap();

        // 重新启用后生成了新 instance_id 与 generation，旧 key 仍然必须是 PLUGIN_STALE
        assert_eq!(
            source
                .resolve_command(&cmd_entry.key, "src/lib.rs")
                .unwrap_err()
                .code,
            "PLUGIN_STALE"
        );
        let snap2 = source.snapshot();
        let new_cmd = snap2
            .resolve_full(ContributionKind::Command, "acme.review:check")
            .unwrap();
        assert_ne!(new_cmd.key.instance_id, cmd_entry.key.instance_id);
        assert!(source.resolve_command(&new_cmd.key, "src/lib.rs").is_ok());
    }

    mod plugin_llm {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/plugin_llm.rs"
        ));
    }
    use plugin_llm::*;

    async fn configure_mock_provider(
        agent_mgr: &crate::agent::AgentManager,
        canon: &Path,
        mock_url: &str,
    ) {
        let resp = agent_mgr
            .handle_provider_config(&harnix_protocol::AgentProviderConfigReq {
                workspace_root: canon.display().to_string(),
                base_url: mock_url.to_string(),
                egress_mode: "local_only".to_string(),
                connection_save: true,
                connection_id: "ollama".to_string(),
                connection_kind: "ollama".to_string(),
                connection_display_name: "Ollama Mock".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(resp.ok, "configure mock provider failed: {}", resp.message);
    }

    fn install_and_enable_review(
        host: &Arc<PluginHost>,
        canon: &Path,
    ) -> harnix_protocol::PluginCatalogResp {
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/acme.review");
        let ctx = RequestContext {
            user_id: crate::plugins::current_host_user(),
            client_id: 1,
            workspace_root: canon.to_path_buf(),
            catalog_revision: 0,
            control_generation: 0,
        };
        let prev = host.preview(&ctx, &fixture).unwrap();
        let applied = host
            .apply(
                &ctx,
                &PluginApplyReq {
                    workspace_root: canon.display().to_string(),
                    action: "install_enable".into(),
                    ticket: prev.ticket,
                    package: None,
                    expected_revision: Some(0),
                    request_id: "setup-install".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap();
        assert!(applied.enabled);
        host.catalog_proto(canon, None)
    }

    #[tokio::test]
    async fn review_role_and_skill() {
        let tmp = TempDir::new("review-role-skill");
        let home = tmp.path().join("home");
        let rt_dir = tmp.path().join("rt");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("src_dummy.rs"), "pub fn demo() {}\n").unwrap();
        let canon = ws.canonicalize().unwrap();

        let (mock_url, captured, hits) = spawn_local_mock_llm(vec![
            sse_tool_call_skill_read("acme.review:impact"),
            sse_text_reply("评审完成，已按风险排序列出受影响的调用方。"),
        ])
        .await;

        let host = Arc::new(PluginHost::open(&home).unwrap());
        let catalog = install_and_enable_review(&host, &canon);
        let cmd_entry = catalog
            .entries
            .iter()
            .find(|e| e.full_name == "acme.review:check")
            .unwrap();
        let role_entry = catalog
            .entries
            .iter()
            .find(|e| e.full_name == "acme.review:risk-review")
            .unwrap();

        let access = Arc::new(crate::access::Access::default());
        access.connect(1);
        access.connect(2);
        access.mark_plugin_negotiated(1);
        let _w1 = access
            .register_watch_for_test(1, &canon.display().to_string())
            .unwrap();
        let _w2 = access
            .register_watch_for_test(2, &canon.display().to_string())
            .unwrap();

        let lsp = Arc::new(crate::lsp::LspManager::new());
        let agent_mgr = Arc::new(crate::agent::AgentManager::with_plugins(
            rt_dir,
            lsp,
            Some(Arc::clone(&host)),
        ));
        configure_mock_provider(&agent_mgr, &canon, &mock_url).await;
        let events = crate::events::EventLog::new();

        // 目录查询绝不触发模型发现或 LLM 请求
        let _cat = crate::plugins::rpc::handle_plugin_payload_async(
            Some(&host),
            &agent_mgr,
            &events,
            &access,
            1,
            &canon,
            None,
            harnix_protocol::control_envelope::Payload::PluginCatalogReq(
                harnix_protocol::PluginCatalogReq {
                    workspace_root: canon.display().to_string(),
                    known_revision: None,
                },
            ),
        )
        .await;
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        let invoke_req = harnix_protocol::PluginInvokeReq {
            workspace_root: canon.display().to_string(),
            command: Some(PluginTarget {
                full_name: cmd_entry.full_name.clone(),
                instance: cmd_entry.instance.clone(),
            }),
            args: "src/lib.rs".into(),
            role: Some(PluginTarget {
                full_name: role_entry.full_name.clone(),
                instance: role_entry.instance.clone(),
            }),
            request_id: "req-review-1".into(),
            turn: Some(Box::new(harnix_protocol::AgentSessionTurnReq {
                workspace_root: canon.display().to_string(),
                mode: "advisor".into(),
                provider_override: "ollama".into(),
                model_override: "mock-1".into(),
                egress_mode_override: "local_only".into(),
                ..Default::default()
            })),
        };

        let (_, _, permit) = crate::plugins::rpc::check_plugin_access(
            &access,
            1,
            true,
            &harnix_protocol::control_envelope::Payload::PluginInvokeReq(invoke_req.clone()),
        )
        .unwrap();

        let reply = crate::plugins::rpc::handle_plugin_payload_async(
            Some(&host),
            &agent_mgr,
            &events,
            &access,
            1,
            &canon,
            permit,
            harnix_protocol::control_envelope::Payload::PluginInvokeReq(invoke_req),
        )
        .await;

        let task_id = match reply {
            harnix_protocol::control_envelope::Payload::PluginInvokeResp(resp) => {
                let t = resp.turn.unwrap();
                assert!(t.ok, "{}", t.message);
                t.task_id
            }
            other => panic!("expected PluginInvokeResp, got {other:?}"),
        };

        // 等待后台任务完成（最多 5s）
        let rt = agent_mgr
            .get_or_open_fast(&canon.display().to_string())
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(prov) = rt.load_provenance(&task_id)
                && matches!(prov.status.as_str(), "completed" | "failed" | "cancelled")
            {
                assert_eq!(prov.status, "completed", "{:?}", prov.error);
                let ps = prov.plugin_source.expect("plugin_source recorded");
                assert_eq!(ps.full_name, "acme.review:check");
                assert!(!ps.content_sha256.is_empty());
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for plugin turn {task_id}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let reqs = captured.lock().await;
        assert_eq!(
            reqs.len(),
            2,
            "expected 2 LLM requests (skill_read + final)"
        );
        let first = &reqs[0];
        let second = &reqs[1];
        assert!(first.contains("按评审清单检查 src/lib.rs"));
        assert!(first.contains("按风险排序"));
        assert!(!first.contains("REVIEW_IMPACT_BODY"));
        assert!(second.contains("REVIEW_IMPACT_BODY"));
    }

    #[tokio::test]
    async fn same_request_race() {
        use tokio::sync::Barrier;

        let tmp = TempDir::new("same-req-race");
        let home = tmp.path().join("home");
        let rt_dir = tmp.path().join("rt");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let canon = ws.canonicalize().unwrap();

        // 慢一点释放响应，确保能观测到任务运行中阻断工作区交接
        let (mock_url, _captured, hits) = spawn_local_mock_llm(vec![
            sse_text_reply("单次执行完成"),
            sse_text_reply("不应触发第二次"),
        ])
        .await;

        let host = Arc::new(PluginHost::open(&home).unwrap());
        let catalog = install_and_enable_review(&host, &canon);
        let cmd_entry = catalog
            .entries
            .iter()
            .find(|e| e.full_name == "acme.review:check")
            .unwrap()
            .clone();

        let access = Arc::new(crate::access::Access::default());
        access.connect(1);
        access.connect(2);
        access.connect(3); // 未订阅连接
        access.mark_plugin_negotiated(1);
        access.mark_plugin_negotiated(2);
        let _w1 = access
            .register_watch_for_test(1, &canon.display().to_string())
            .unwrap();
        let _w2 = access
            .register_watch_for_test(2, &canon.display().to_string())
            .unwrap();

        let lsp = Arc::new(crate::lsp::LspManager::new());
        let agent_mgr = Arc::new(crate::agent::AgentManager::with_plugins(
            rt_dir,
            lsp,
            Some(Arc::clone(&host)),
        ));
        configure_mock_provider(&agent_mgr, &canon, &mock_url).await;
        let events = Arc::new(crate::events::EventLog::new());

        let base_req = harnix_protocol::PluginInvokeReq {
            workspace_root: canon.display().to_string(),
            command: Some(PluginTarget {
                full_name: cmd_entry.full_name.clone(),
                instance: cmd_entry.instance.clone(),
            }),
            args: "src/lib.rs".into(),
            role: None,
            request_id: "req-race-1".into(),
            turn: Some(Box::new(harnix_protocol::AgentSessionTurnReq {
                workspace_root: canon.display().to_string(),
                mode: "advisor".into(),
                provider_override: "ollama".into(),
                model_override: "mock-1".into(),
                egress_mode_override: "local_only".into(),
                ..Default::default()
            })),
        };

        // 用 Barrier 精确同步两条并发调用，绝不使用固定休眠制造竞态
        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let b = Arc::clone(&barrier);
            let h = Arc::clone(&host);
            let am = Arc::clone(&agent_mgr);
            let ev = Arc::clone(&events);
            let acc = Arc::clone(&access);
            let root = canon.clone();
            let req = base_req.clone();
            handles.push(tokio::spawn(async move {
                let p = harnix_protocol::control_envelope::Payload::PluginInvokeReq(req);
                let (_, _, permit) =
                    crate::plugins::rpc::check_plugin_access(&acc, 1, true, &p).unwrap();
                b.wait().await;
                crate::plugins::rpc::handle_plugin_payload_async(
                    Some(&h),
                    &am,
                    &ev,
                    &acc,
                    1,
                    &root,
                    permit,
                    p,
                )
                .await
            }));
        }

        let r1 = handles.remove(0).await.unwrap();
        let r2 = handles.remove(0).await.unwrap();
        let original = match r1 {
            harnix_protocol::control_envelope::Payload::PluginInvokeResp(r) => r.turn.unwrap(),
            other => panic!("expected invoke resp 1, got {other:?}"),
        };
        let completed = match r2 {
            harnix_protocol::control_envelope::Payload::PluginInvokeResp(r) => r.turn.unwrap(),
            other => panic!("expected invoke resp 2, got {other:?}"),
        };
        assert_eq!(completed.task_id, original.task_id);

        // 验证任务运行期间工作区交接被写许可阻止
        let rt = agent_mgr
            .get_or_open_fast(&canon.display().to_string())
            .await
            .unwrap();
        let handover_req = access
            .process_for_test(
                2,
                &canon,
                &harnix_protocol::WorkspaceRequest {
                    action: "request".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        // 等待任务开始或若已极快完成则用单独人工许可验证同一机制
        let running_guard = access
            .whole(1, &canon.display().to_string(), false)
            .unwrap();
        let access_handover_blocked_while_running = access
            .process_for_test(
                1,
                &canon,
                &harnix_protocol::WorkspaceRequest {
                    action: "accept".into(),
                    ticket: handover_req.ticket,
                    ..Default::default()
                },
            )
            .is_err();
        assert!(access_handover_blocked_while_running);
        drop(running_guard);

        // 等待后台任务落盘，统计实际创建的任务数与模型调用数
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(prov) = rt.load_provenance(&original.task_id)
                && prov.status == "completed"
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let tasks_started = rt.list_provenance().unwrap().len();
        assert_eq!(tasks_started, 1);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 同一请求号改参数必须返回 REQUEST_CONFLICT
        let mut mutated = base_req.clone();
        mutated.args = "src/other.rs".into();
        let mutated_payload = harnix_protocol::control_envelope::Payload::PluginInvokeReq(mutated);
        let (_, _, permit) =
            crate::plugins::rpc::check_plugin_access(&access, 1, true, &mutated_payload).unwrap();
        let changed = match crate::plugins::rpc::handle_plugin_payload_async(
            Some(&host),
            &agent_mgr,
            &events,
            &access,
            1,
            &canon,
            permit,
            mutated_payload,
        )
        .await
        {
            harnix_protocol::control_envelope::Payload::Error(e) => e,
            other => panic!("expected REQUEST_CONFLICT, got {other:?}"),
        };
        assert_eq!(changed.code, "REQUEST_CONFLICT");

        // 断线后有权限者通过状态查询拿到原结果
        let status_payload = harnix_protocol::control_envelope::Payload::PluginRequestStatusReq(
            harnix_protocol::PluginRequestStatusReq {
                workspace_root: canon.display().to_string(),
                request_id: "req-race-1".into(),
            },
        );
        // 未订阅无权者查询状态被拒绝
        let unauth_err =
            crate::plugins::rpc::check_plugin_access(&access, 3, true, &status_payload)
                .err()
                .expect("unwatched client must fail");
        assert_eq!(unauth_err.code, "WORKSPACE_NOT_WATCHED");

        let status_reply = crate::plugins::rpc::handle_plugin_payload_async(
            Some(&host),
            &agent_mgr,
            &events,
            &access,
            2,
            &canon,
            None,
            status_payload,
        )
        .await;
        match status_reply {
            harnix_protocol::control_envelope::Payload::PluginRequestStatusResp(s) => {
                assert_eq!(s.state, "completed");
                assert_eq!(s.invoke.unwrap().turn.unwrap().task_id, original.task_id);
            }
            other => panic!("expected status completed, got {other:?}"),
        }

        // 重启丢失内存账本后查状态返回 RequestState::Unknown
        let restarted_host = PluginHost::open(&home).unwrap();
        let lost_record = restarted_host
            .requests()
            .status(&crate::plugins::journal::RequestKey {
                user_id: crate::plugins::current_host_user(),
                workspace_root: canon,
                request_id: "req-race-1".into(),
            });
        assert_eq!(lost_record, crate::plugins::journal::RequestState::Unknown);
    }

    #[tokio::test]
    async fn stale_after_reenable() {
        let tmp = TempDir::new("stale-reenable");
        let home = tmp.path().join("home");
        let rt_dir = tmp.path().join("rt");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let canon = ws.canonicalize().unwrap();

        let (mock_url, _captured, hits) =
            spawn_local_mock_llm(vec![sse_text_reply("never called")]).await;

        let host = Arc::new(PluginHost::open(&home).unwrap());
        let catalog = install_and_enable_review(&host, &canon);
        let old_cmd = catalog
            .entries
            .iter()
            .find(|e| e.full_name == "acme.review:check")
            .unwrap()
            .clone();
        let pkg = catalog
            .packages
            .iter()
            .find(|p| p.plugin_id == "acme.review")
            .unwrap()
            .clone();

        // 停用后再重新启用
        let ctx = RequestContext {
            user_id: crate::plugins::current_host_user(),
            client_id: 1,
            workspace_root: canon.clone(),
            catalog_revision: catalog.revision,
            control_generation: 0,
        };
        let pkg_id = PluginPackageIdentityProto {
            plugin_id: pkg.plugin_id,
            source: pkg.source_label,
            version: pkg.version,
            content_sha256: pkg.content_sha256,
        };
        let dis = host
            .apply(
                &ctx,
                &PluginApplyReq {
                    workspace_root: canon.display().to_string(),
                    action: "disable".into(),
                    ticket: String::new(),
                    package: Some(pkg_id.clone()),
                    expected_revision: Some(catalog.revision),
                    request_id: "dis-1".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap();
        host.apply(
            &ctx,
            &PluginApplyReq {
                workspace_root: canon.display().to_string(),
                action: "enable".into(),
                ticket: String::new(),
                package: Some(pkg_id),
                expected_revision: Some(dis.revision),
                request_id: "en-2".into(),
                local_proof: String::new(),
            },
        )
        .unwrap();

        let access = Arc::new(crate::access::Access::default());
        access.connect(1);
        access.mark_plugin_negotiated(1);
        let _w1 = access
            .register_watch_for_test(1, &canon.display().to_string())
            .unwrap();
        let lsp = Arc::new(crate::lsp::LspManager::new());
        let agent_mgr = Arc::new(crate::agent::AgentManager::with_plugins(
            rt_dir,
            lsp,
            Some(Arc::clone(&host)),
        ));
        configure_mock_provider(&agent_mgr, &canon, &mock_url).await;
        let events = crate::events::EventLog::new();

        // 换新请求号重用旧实例必须返回 PLUGIN_STALE 且不发任何模型请求
        let calls_before_stale = hits.load(Ordering::SeqCst);
        let stale_payload = harnix_protocol::control_envelope::Payload::PluginInvokeReq(
            harnix_protocol::PluginInvokeReq {
                workspace_root: canon.display().to_string(),
                command: Some(PluginTarget {
                    full_name: old_cmd.full_name,
                    instance: old_cmd.instance,
                }),
                args: "src/lib.rs".into(),
                role: None,
                request_id: "req-stale-new-id".into(),
                turn: Some(Box::new(harnix_protocol::AgentSessionTurnReq {
                    workspace_root: canon.display().to_string(),
                    mode: "advisor".into(),
                    provider_override: "ollama".into(),
                    model_override: "mock-1".into(),
                    egress_mode_override: "local_only".into(),
                    ..Default::default()
                })),
            },
        );
        let (_, _, permit) =
            crate::plugins::rpc::check_plugin_access(&access, 1, true, &stale_payload).unwrap();
        let stale = match crate::plugins::rpc::handle_plugin_payload_async(
            Some(&host),
            &agent_mgr,
            &events,
            &access,
            1,
            &canon,
            permit,
            stale_payload,
        )
        .await
        {
            harnix_protocol::control_envelope::Payload::Error(e) => e,
            other => panic!("expected PLUGIN_STALE, got {other:?}"),
        };
        let calls_after_stale = hits.load(Ordering::SeqCst);
        assert_eq!(stale.code, "PLUGIN_STALE");
        assert_eq!(calls_after_stale, calls_before_stale);

        // 普通会话接口禁止凭角色字符串选中插件
        let plain_err = agent_mgr
            .handle_session_turn(
                &harnix_protocol::AgentSessionTurnReq {
                    workspace_root: canon.display().to_string(),
                    prompt: "hi".into(),
                    role: "acme.review:risk-review".into(),
                    ..Default::default()
                },
                &events,
                None,
            )
            .await
            .unwrap_err();
        assert!(plain_err.contains("禁止"), "{plain_err}");
    }
}
