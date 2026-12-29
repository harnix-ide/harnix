//! 新管理请求复用原连接的订阅、写许可、请求登记和预览票据。
use super::{
    PluginError, PluginHost, RequestContext,
    approval::ChangePreview,
    batch::{invalid, stale},
    config::{load_plugin_config_layers, resolve_plugin_config},
    journal::{RequestKey, RequestState},
    source::SourceSpec,
    switch::SwitchPlan,
};
use harnix_plugin::{CapabilityGrant, GrantEffect, InstallLedger};
use harnix_protocol::{
    ChangeOp as Action, MAX_FRAME_BYTES, ManageOp as Op, PluginManageReq as Req,
    PluginManageResp as Resp,
};
use serde_json::json;
use std::path::Path;

fn bad() -> PluginError {
    PluginError::new("INVALID_REQUEST", "插件管理参数无效")
}
fn source(r: &Req) -> Result<SourceSpec, PluginError> {
    if r.source.starts_with("https://") || r.source.starts_with("github:") {
        return Ok(SourceSpec::Git {
            url: r.source.clone(),
            reference: String::new(),
        });
    }
    let p = Path::new(&r.source);
    if !p.is_absolute() {
        return Err(bad());
    }
    if r.source.ends_with(".hpx") || r.source.ends_with(".tar.gz") {
        return Ok(SourceSpec::Archive(p.into()));
    }
    Ok(SourceSpec::Directory(p.into()))
}
fn resolve_key<'a>(target: &str, l: &'a InstallLedger) -> Result<&'a str, PluginError> {
    if let Some((key, _)) = l.records.get_key_value(target) {
        return Ok(key);
    }
    let mut records = l.records.iter().filter(|(_, r)| r.package.id == target);
    let (key, _) = records.next().ok_or_else(invalid)?;
    if records.next().is_some() {
        return Err(PluginError::new(
            "AMBIGUOUS_RECORD",
            "同名插件有多个版本，请指定记录号",
        ));
    }
    Ok(key)
}
fn page(resp: &mut Resp, items: Vec<String>, cursor: u32) -> Result<(), PluginError> {
    let mut bytes = 1024usize;
    if cursor as usize > items.len() {
        return Err(bad());
    }
    for (i, item) in items.into_iter().enumerate().skip(cursor as usize) {
        if item.len() > MAX_FRAME_BYTES - 2048 {
            return Err(PluginError::new(
                "FRAME_TOO_LARGE",
                "单条记录超过控制帧上限",
            ));
        }
        bytes += item.len() + 8;
        if bytes > MAX_FRAME_BYTES || resp.items.len() >= 64 {
            resp.next_cursor = Some(i as u32);
            break;
        }
        resp.items.push(item);
    }
    Ok(())
}
impl PluginHost {
    pub fn manage(&self, ctx: &RequestContext, req: &Req) -> Result<Resp, PluginError> {
        let op = Op::try_from(req.op).map_err(|_| bad())?;
        let action = Action::try_from(req.change).map_err(|_| bad())?;
        if req.expected_revision.is_some() && op != Op::Preview
            || !matches!(
                action,
                Action::Config | Action::Install | Action::Grant | Action::Revoke
            ) && !req.argument.is_empty()
            || matches!(op, Op::List | Op::Discover) && !req.target.is_empty()
            || matches!(action, Action::DevOn | Action::DevOff | Action::Link)
                && !req.target.is_empty()
            || !req.local_proof.is_empty() && !Path::new(&req.source).is_absolute()
            || (op == Op::Preview) != (action != Action::None)
            || req.request_id.len() > 128
            || matches!(op, Op::Confirm | Op::Cancel) == req.ticket.is_empty()
            || !matches!(
                op,
                Op::List | Op::Discover | Op::CheckUpdates | Op::ListEdits
            ) && req.cursor != 0
            || !matches!(op, Op::Discover)
                && !matches!(action, Action::Install | Action::Link)
                && (!req.source.is_empty() || !req.local_proof.is_empty() || !req.subdir.is_empty())
            || !matches!(op, Op::Confirm | Op::ApproveEdit | Op::RejectEdit)
                && !req.digest.is_empty()
            || matches!(op, Op::Confirm | Op::Cancel | Op::Status)
                && (!req.target.is_empty() || !req.argument.is_empty())
        {
            return Err(bad());
        }
        let root = &ctx.workspace_root;
        let mut resp = Resp {
            request_id: req.request_id.clone(),
            op: req.op,
            revision: ctx.catalog_revision,
            ..Default::default()
        };
        match op {
            Op::Unknown => return Err(bad()),
            Op::ListEdits => {
                let items = self.list_edits(ctx, &req.target);
                if !req.target.is_empty() && items.is_empty() {
                    return Err(PluginError::new("EDIT_STALE", "提议已失效"));
                }
                page(&mut resp, items, req.cursor)?;
            }
            Op::ApproveEdit | Op::RejectEdit => {
                if req.target.is_empty() || req.digest.is_empty() {
                    return Err(bad());
                }
                resp.revision = self.resolve_edit(ctx, req, op == Op::ApproveEdit)?;
                resp.state = "completed".into();
            }
            Op::List | Op::Inspect => {
                let ledger = self.store.read_ledger()?;
                let batch = self.store.batch(root)?;
                let catalog = self.snapshot(root);
                let target = if op == Op::Inspect {
                    Some(resolve_key(&req.target, &ledger)?)
                } else {
                    None
                };
                let mut items = Vec::new();
                for (key, r) in &ledger.records {
                    if target.is_some_and(|t| t != key) {
                        continue;
                    }
                    let id = &r.package.id;
                    let active = batch.selected.get(id) == Some(key);
                    let state = if active {
                        catalog
                            .packages
                            .iter()
                            .find(|p| p.plugin_id == *id)
                            .map_or("Suspended", |p| p.state.as_str())
                    } else {
                        "Installed"
                    };
                    let mut item = json!({"record":key,"id":id,"version":r.package.version,"digest":r.package.content_sha256,"kind":r.source.kind,"state":state,"enabled":active,"signature":r.signature_status,"location":"harnixd","development":batch.development,"risk":if self.store.policy.check(r,self.store.policy.version()).is_err(){"blocked"}else if r.signature_status=="none"{"unsigned"}else{"verified"}});
                    if op == Op::Inspect {
                        item["source"] = json!(r.source);
                        item["subdir"] = json!(r.subdir);
                        item["dependencies"] = json!(r.dependencies);
                        if active {
                            item["grants"] = json!(batch.grants.grants.get(id));
                            item["config"] = json!(batch.config.get(id));
                            if let Some(v) = catalog.resources.get(id) {
                                item["files"] = json!(v.files.len());
                                item["bytes"] =
                                    json!(v.files.iter().map(|f| f.bytes.len()).sum::<usize>());
                                item["capabilities"] = json!(v.package.manifest.capabilities);
                            }
                            item["log"] = json!(
                                catalog
                                    .packages
                                    .iter()
                                    .find(|p| p.plugin_id == *id)
                                    .map(|p| &p.error_message)
                            );
                            #[cfg(feature = "wasm-plugins")]
                            let (wasm_loaded, wasm_faulted) = self.wasm_runtime.status(root, id);
                            #[cfg(not(feature = "wasm-plugins"))]
                            let (wasm_loaded, wasm_faulted) = (false, false);
                            let l3 = self.l3_supervisor.status(root, id);
                            let mcp_running =
                                self.mcp_processes.lock().unwrap().running_count(root, id);
                            item["runtime"] = json!({
                                "wasm_loaded": wasm_loaded,
                                "wasm_faulted": wasm_faulted,
                                "l3_running": l3.running,
                                "l3_faulted": l3.faulted,
                                "l3_restarts": l3.restart_count,
                                "l3_log": l3.redacted_log,
                                "mcp_running": mcp_running,
                            });
                        }
                    }
                    items.push(item.to_string());
                }
                page(&mut resp, items, req.cursor)?;
            }
            Op::Discover => {
                let items = if let Some(url) = req.source.strip_prefix("registry:") {
                    let (hash, entries) = self.registry_entries(url)?;
                    entries
                        .into_iter()
                        .map(|e| json!({"index":hash,"entry":e}).to_string())
                        .collect()
                } else {
                    self.discover_source(&source(req)?,&req.local_proof)?.into_iter().map(|c|json!({"subdir":c.subdir,"commit":c.source.commit,"package":c.summary.map_err(|e|e.message)}).to_string()).collect()
                };
                page(&mut resp, items, req.cursor)?
            }
            Op::CheckUpdates => {
                let ids = if req.target.is_empty() {
                    vec![]
                } else {
                    vec![req.target.clone()]
                };
                let items=self.check_updates(ctx,&ids)?.into_iter().map(|o|json!({"id":o.id,"current":o.current,"status":o.status,"reason":o.reason,"version":o.candidate.as_ref().map(|c|&c.package.version),"dependencies":o.dependencies}).to_string()).collect();
                page(&mut resp, items, req.cursor)?
            }
            Op::Preview => {
                if req.expected_revision != Some(ctx.catalog_revision) {
                    return Err(stale());
                }
                let preview = self.preview_action(ctx, req, action)?;
                resp.ticket = preview.ticket;
                resp.digest = preview.digest;
                resp.state = "preview".into();
                page(&mut resp, vec![preview.detail.to_string()], 0)?
            }
            Op::Cancel => {
                self.cancel_change(ctx, &req.ticket)?;
                resp.state = "cancelled".into()
            }
            Op::Confirm => {
                if req.digest.is_empty()
                    || self
                        .pending_digest(&req.ticket)
                        .is_some_and(|s| s != req.digest)
                {
                    return Err(stale());
                }
                resp.revision =
                    self.confirm_with_digest(ctx, &req.ticket, &req.request_id, &req.digest)?;
                resp.state = "completed".into()
            }
            Op::Status => {
                if req.request_id.is_empty() {
                    return Err(bad());
                }
                resp.state = match self.requests.status(&RequestKey {
                    user_id: ctx.user_id.clone(),
                    workspace_root: root.clone(),
                    request_id: req.request_id.clone(),
                }) {
                    RequestState::CompletedApply(r) => {
                        resp.revision = r.revision;
                        "completed"
                    }
                    RequestState::Failed { code, message } => {
                        resp.items
                            .push(json!({"code":code,"message":message}).to_string());
                        "failed"
                    }
                    RequestState::Pending => "pending",
                    _ => "unknown",
                }
                .into()
            }
        }
        Ok(resp)
    }
    fn preview_action(
        &self,
        ctx: &RequestContext,
        r: &Req,
        action: Action,
    ) -> Result<ChangePreview, PluginError> {
        let id = &r.target;
        match action {
            Action::None => Err(bad()),
            Action::DevOn | Action::DevOff => {
                self.preview_development(ctx, action == Action::DevOn)
            }
            Action::Link => self.preview_link(ctx, Path::new(&r.source), &r.local_proof),
            Action::Reload => self.preview_reload(ctx, id),
            Action::Install => {
                let staged = if let Some(url) = r.source.strip_prefix("registry:") {
                    let (hash, entries) = self.registry_entries(url)?;
                    let entry = entries
                        .iter()
                        .filter(|e| {
                            e.id == *id && (r.argument.is_empty() || e.version == r.argument)
                        })
                        .max_by_key(|e| semver::Version::parse(&e.version).ok())
                        .ok_or_else(invalid)?;
                    self.stage_index(url, id, &entry.version, &hash)?
                } else {
                    let mut selected = self
                        .discover_source(&source(r)?, &r.local_proof)?
                        .into_iter()
                        .filter(|c| c.subdir == r.subdir);
                    let c = selected.next().ok_or_else(|| {
                        PluginError::new("CHOOSE_PACKAGE", "请选择插件所在的相对目录")
                    })?;
                    let (found, _) = c.summary.as_ref().map_err(Clone::clone)?;
                    if !id.is_empty() && found != id {
                        return Err(bad());
                    }
                    self.importer
                        .stage_candidate(&c, &self.store.policy.verification(found, ""))?
                };
                self.prepare_install(ctx, staged)
            }
            Action::Update => {
                let offer = self
                    .check_updates(ctx, std::slice::from_ref(id))?
                    .pop()
                    .ok_or_else(bad)?;
                let staged = self.restage_offer(ctx, &offer)?;
                self.prepare_install(ctx, staged)
            }
            Action::Switch | Action::Enable => {
                let l = self.store.read_ledger()?;
                let key = resolve_key(id, &l)?;
                if l.records[key].source.kind == "link" {
                    return Err(PluginError::new("DEV_LINK_REQUIRED", "请明确选择开发目录"));
                }
                let mut plan = SwitchPlan::select(self, ctx, key)?;
                plan.refresh.insert(l.records[key].package.id.clone());
                self.prepare_change(ctx, plan)
            }
            Action::Rollback => self.prepare_change(
                ctx,
                if id.is_empty() {
                    SwitchPlan::rollback(self, ctx)?
                } else {
                    SwitchPlan::rollback_target(self, ctx, id)?
                },
            ),
            Action::Remove => {
                let l = self.store.read_ledger()?;
                let mut plan = SwitchPlan::current(self, ctx)?;
                plan.remove = Some(resolve_key(id, &l)?.to_string());
                self.prepare_change(ctx, plan)
            }
            Action::Disable => {
                let mut plan = SwitchPlan::current(self, ctx)?;
                plan.next.selected.remove(id).ok_or_else(bad)?;
                plan.next.grants.grants.remove(id);
                plan.next.config.remove(id);
                self.prepare_change(ctx, plan)
            }
            Action::Grant | Action::Revoke | Action::Config => {
                let mut plan = SwitchPlan::current(self, ctx)?;
                let l = self.store.read_ledger()?;
                let record = &l.records[plan.next.selected.get(id).ok_or_else(bad)?];
                let snapshot = self.snapshot(&ctx.workspace_root);
                let pkg = snapshot.resources.get(id).ok_or_else(bad)?;
                if action == Action::Config {
                    let path = pkg
                        .package
                        .manifest
                        .contributions
                        .config_schema
                        .as_deref()
                        .ok_or_else(bad)?;
                    let schema = serde_json::from_slice(
                        &pkg.files
                            .iter()
                            .find(|f| f.fact.path == path)
                            .ok_or_else(bad)?
                            .bytes,
                    )
                    .map_err(|_| bad())?;
                    let ws_cfg = serde_json::from_str(&r.argument).map_err(|_| bad())?;
                    let layers = load_plugin_config_layers(
                        self.store.home(),
                        &ctx.workspace_root,
                        id,
                        Some(ws_cfg),
                    )?;
                    let config = resolve_plugin_config(&schema, &layers)?;
                    plan.next.config.insert(id.clone(), config);
                } else {
                    let (cap_key, scope_arg) = match r.argument.split_once('@') {
                        Some((k, s)) => (k, Some(s)),
                        None => (r.argument.as_str(), None),
                    };
                    let cap = pkg
                        .package
                        .manifest
                        .capabilities
                        .iter()
                        .find(|c| format!("{}.{}", c.resource, c.action) == cap_key)
                        .ok_or_else(bad)?;
                    let requested = if let Some(raw) = scope_arg {
                        let list: Vec<String> = raw
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if !harnix_plugin::capability::scope_within(&cap.scope, &list) {
                            return Err(bad());
                        }
                        list
                    } else {
                        cap.scope.clone()
                    };
                    let grants = plan.next.grants.grants.entry(id.clone()).or_default();
                    let same_cap =
                        |g: &CapabilityGrant| g.resource == cap.resource && g.action == cap.action;
                    let make_grant = |effect| CapabilityGrant {
                        user_id: ctx.user_id.clone(),
                        workspace: plan.next.canonical_root.clone(),
                        source: record.package.source.clone(),
                        plugin_id: id.clone(),
                        content_sha256: record.package.content_sha256.clone(),
                        scope: requested.clone(),
                        action: cap.action.clone(),
                        resource: cap.resource.clone(),
                        effect,
                        revoked: false,
                    };
                    if action == Action::Grant || scope_arg.is_none() {
                        grants.retain(|g| !same_cap(g));
                        if action == Action::Grant {
                            grants.push(make_grant(GrantEffect::Allow));
                        }
                    } else {
                        grants.retain_mut(|g| {
                            if !same_cap(g) {
                                return true;
                            }
                            g.scope.retain(|s| {
                                !requested.iter().any(|rm| {
                                    rm.trim().replace('\\', "/") == s.trim().replace('\\', "/")
                                })
                            });
                            !g.scope.is_empty()
                        });
                        // 其余通配符授权仍可能覆盖被撤销的子目录。
                        if grants
                            .iter()
                            .any(|g| same_cap(g) && g.effect == GrantEffect::Allow)
                        {
                            grants.push(make_grant(GrantEffect::Deny));
                        } else {
                            grants.retain(|g| !same_cap(g));
                        }
                    }
                    if grants.is_empty() {
                        plan.next.grants.grants.remove(id);
                    }
                }
                plan.refresh.insert(id.clone());
                self.prepare_change(ctx, plan)
            }
        }
    }
}
