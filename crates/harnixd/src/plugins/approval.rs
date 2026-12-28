//! 票据仅在当前连接有效。去重结果按用户、工作区和请求号查询。
use super::{
    PluginError, PluginHost, RequestContext,
    batch::{invalid, stale},
    import::{StagedPackage, generate_ticket},
    journal::{Admission, RequestKey, RequestState, sha256_hex},
    store::now_unix_ms,
    switch::SwitchPlan,
};
use harnix_plugin::InstallRecord;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, Serialize)]
pub struct ChangePreview {
    pub ticket: String,
    pub expires_ms: u64,
    pub digest: String,
    pub detail: serde_json::Value,
}
pub(super) struct Pending {
    pub ctx: RequestContext,
    preview: ChangePreview,
    plan: SwitchPlan,
    staged: Option<StagedPackage>,
    policy: u64,
}
impl PluginHost {
    pub fn prepare_install(
        &self,
        ctx: &RequestContext,
        staged: StagedPackage,
    ) -> Result<ChangePreview, PluginError> {
        let plan = SwitchPlan::current(self, ctx)?;
        self.prepare(ctx, plan, Some(staged))
    }
    pub fn prepare_change(
        &self,
        ctx: &RequestContext,
        plan: SwitchPlan,
    ) -> Result<ChangePreview, PluginError> {
        self.prepare(ctx, plan, None)
    }
    pub(super) fn prepare(
        &self,
        ctx: &RequestContext,
        mut plan: SwitchPlan,
        staged: Option<StagedPackage>,
    ) -> Result<ChangePreview, PluginError> {
        let mut ledger = self.store.read_ledger()?;
        let old = self.store.batch(&ctx.workspace_root)?;
        if ledger.revision != plan.ledger_revision
            || old.number != plan.expected_batch
            || self.snapshot(&ctx.workspace_root).revision != ctx.catalog_revision
            || (self.current_control_gen_fn(ctx.control_generation))(&ctx.workspace_root)
                != ctx.control_generation
        {
            return Err(stale());
        }
        let policy = self.store.policy.version();
        if let Some(s) = &staged {
            let r = self.install_candidate(&plan, s)?;
            let key = r.key();
            if plan.next.selected.get(&r.package.id) != Some(&key) {
                plan.next.grants.grants.remove(&r.package.id);
            }
            plan.next.selected.insert(r.package.id.clone(), key.clone());
            ledger.records.insert(key, r);
        }
        plan.next.view(&ledger)?;
        let mut changes = Vec::new();
        let snap = self.snapshot(&ctx.workspace_root);
        for id in old
            .selected
            .keys()
            .chain(plan.next.selected.keys())
            .collect::<BTreeSet<_>>()
        {
            let before = old.selected.get(id);
            let after = plan.next.selected.get(id);
            if before == after
                && !plan.refresh.contains(id)
                && old.grants.grants.get(id) == plan.next.grants.grants.get(id)
            {
                continue;
            }
            let mut files = BTreeMap::new();
            let mut capabilities = Vec::new();
            if let Some(key) = after {
                let r = ledger.records.get(key).ok_or_else(invalid)?;
                self.store.policy.check(r, policy)?;
                let verified;
                let v = if let Some(s) = &staged
                    && s.verified.package.package_ref.id == *id
                {
                    &s.verified
                } else {
                    verified = self.store.verify_record(r, policy)?;
                    &verified
                };
                capabilities.clone_from(&v.package.manifest.capabilities);
                for f in &v.files {
                    files.insert(f.fact.path.clone(), sha256_hex(&f.bytes));
                }
            }
            if let Some(prev) = snap.resources.get(id) {
                for f in &prev.files {
                    if files.get(&f.fact.path) == Some(&sha256_hex(&f.bytes)) {
                        files.remove(&f.fact.path);
                    } else {
                        files.entry(f.fact.path.clone()).or_insert("deleted".into());
                    }
                }
            }
            let describe = |key: &String| {
                let r = &ledger.records[key];
                serde_json::json!({"package":r.package,"record":key,"origin":r.source,"subdir":r.subdir,"signature":r.signature_status,"owner":r.owner_id,"repository":r.repository_id,"dependencies":r.dependencies})
            };
            changes.push(serde_json::json!({"id":id,"before":before.map(describe),"after":after.map(describe),"files":files,"capabilities":capabilities,"grants":plan.next.grants.grants.get(id)}))
        }
        let detail = serde_json::json!({"workspace":old.canonical_root,"batch":old.number,"policy":policy,"changes":changes,"development":plan.next.development,"index":staged.as_ref().and_then(|s|s.index.as_ref())});
        let digest = sha256_hex(&serde_json::to_vec(&detail).map_err(|_| invalid())?);
        let now = now_unix_ms();
        let preview = ChangePreview {
            ticket: generate_ticket()?,
            expires_ms: now.saturating_add(300_000),
            detail,
            digest,
        };
        let mut map = self.approvals.lock().unwrap();
        map.retain(|_, p| p.preview.expires_ms > now);
        if map.len() >= 64 {
            return Err(PluginError::new(
                "TOO_MANY_PREVIEWS",
                "请先取消其他待确认操作",
            ));
        }
        map.insert(
            preview.ticket.clone(),
            Pending {
                ctx: ctx.clone(),
                preview: preview.clone(),
                plan,
                staged,
                policy,
            },
        );
        Ok(preview)
    }
    fn install_candidate(
        &self,
        plan: &SwitchPlan,
        s: &StagedPackage,
    ) -> Result<InstallRecord, PluginError> {
        let mut r = s.install_record()?;
        let l = self.store.read_ledger()?;
        for d in &s.verified.package.manifest.dependencies {
            let key = plan.next.selected.get(&d.id).ok_or_else(|| {
                PluginError::new("DEPENDENCY_MISSING", format!("请先启用依赖 {}", d.id))
            })?;
            let dep = l.records.get(key).ok_or_else(stale)?;
            if !semver::VersionReq::parse(&d.version)
                .map_err(|_| invalid())?
                .matches(&semver::Version::parse(&dep.package.version).map_err(|_| invalid())?)
            {
                return Err(invalid());
            }
            r.dependencies.insert(d.id.clone(), key.clone());
        }
        Ok(r)
    }
    pub fn cancel_change(&self, ctx: &RequestContext, ticket: &str) -> Result<(), PluginError> {
        let mut map = self.approvals.lock().unwrap();
        if !map.get(ticket).is_some_and(|p| {
            p.ctx.client_id == ctx.client_id && p.ctx.workspace_root == ctx.workspace_root
        }) {
            return Err(invalid());
        }
        map.remove(ticket);
        Ok(())
    }
    pub fn confirm_change(
        &self,
        ctx: &RequestContext,
        ticket: &str,
        request_id: &str,
    ) -> Result<u64, PluginError> {
        if request_id.is_empty() || request_id.len() > 128 {
            return Err(invalid());
        }
        let key = RequestKey {
            user_id: ctx.user_id.clone(),
            workspace_root: ctx.workspace_root.clone(),
            request_id: request_id.into(),
        };
        let digest = Sha256::digest(format!("plugin/change/{ticket}")).into();
        if let Admission::Existing(result) = self.requests.begin(key.clone(), digest)? {
            return match result {
                RequestState::CompletedApply(r) => Ok(r.revision),
                RequestState::Failed { code, message } => Err(PluginError::new(code, message)),
                _ => Err(PluginError::new(
                    "REQUEST_PENDING",
                    "操作正在执行，请查询结果",
                )),
            };
        }
        let outcome = self.consume_change(ctx, ticket);
        let result = match &outcome {
            Ok(revision) => RequestState::CompletedApply(harnix_protocol::PluginApplyResp {
                revision: *revision,
                ..Default::default()
            }),
            Err(e) => RequestState::Failed {
                code: e.code.clone(),
                message: e.message.clone(),
            },
        };
        self.requests.finish(&key, result)?;
        outcome
    }
    fn consume_change(&self, ctx: &RequestContext, ticket: &str) -> Result<u64, PluginError> {
        let p = {
            let mut map = self.approvals.lock().unwrap();
            if map
                .get(ticket)
                .is_none_or(|p| p.ctx.client_id != ctx.client_id)
            {
                return Err(PluginError::new("TICKET_INVALID", "确认票据无效"));
            }
            map.remove(ticket).ok_or_else(invalid)?
        };
        if p.ctx != *ctx
            || now_unix_ms() >= p.preview.expires_ms
            || self.store.policy.version() != p.policy
            || (self.current_control_gen_fn(ctx.control_generation))(&ctx.workspace_root)
                != ctx.control_generation
            || self.snapshot(&ctx.workspace_root).revision != ctx.catalog_revision
            || self.store.batch(&ctx.workspace_root)?.number != p.plan.expected_batch
        {
            return Err(stale());
        }
        let mut plan = p.plan;
        self.journal.record(
            "plugin_confirm",
            &ctx.user_id,
            &ctx.workspace_root,
            "",
            "pending",
            serde_json::json!({"digest":p.preview.digest}),
        )?;
        if let Some(s) = p.staged {
            if let Some((hash, _, _)) = &s.index {
                let url = s
                    .source
                    .as_ref()
                    .and_then(|src| src.url.as_deref())
                    .ok_or_else(invalid)?;
                if self.registry_entries(url)?.0 != *hash {
                    return Err(stale());
                }
            }
            let r = self.install_candidate(&plan, &s)?;
            if plan.next.selected.get(&r.package.id) != Some(&r.key()) {
                return Err(stale());
            }
            self.store.policy.check(&r, p.policy)?;
            if (self.current_control_gen_fn(ctx.control_generation))(&ctx.workspace_root)
                != ctx.control_generation
                || self.store.policy.version() != p.policy
            {
                return Err(stale());
            }
            self.store.register(s, r, plan.ledger_revision)?;
            plan.ledger_revision = self.store.read_ledger()?.revision;
        }
        self.switch_batch(ctx, plan)
    }
}
