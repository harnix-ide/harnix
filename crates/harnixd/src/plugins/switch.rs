//! 先在快照上构造候选，再核对控制权与版本并发布。
use super::{
    PluginError, PluginHost, RequestContext,
    batch::{WorkspaceBatch, invalid, stale},
};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct SwitchPlan {
    pub remove: Option<String>,
    pub policy_version: u64,
    pub expected_batch: u64,
    pub ledger_revision: u64,
    pub next: WorkspaceBatch,
    pub refresh: BTreeSet<String>,
}
impl SwitchPlan {
    pub fn current(host: &PluginHost, ctx: &RequestContext) -> Result<Self, PluginError> {
        let mut next = host.store.batch(&ctx.workspace_root)?;
        let expected_batch = next.number;
        next.number = next.number.checked_add(1).ok_or_else(invalid)?;
        next.revision = ctx.catalog_revision.checked_add(1).ok_or_else(invalid)?;
        next.previous = next.selected.clone();
        Ok(Self {
            policy_version: host.store.policy.version(),
            remove: None,
            expected_batch,
            ledger_revision: host.store.read_ledger()?.revision,
            next,
            refresh: BTreeSet::new(),
        })
    }
    pub fn select(host: &PluginHost, ctx: &RequestContext, key: &str) -> Result<Self, PluginError> {
        let mut plan = Self::current(host, ctx)?;
        let l = host.store.read_ledger()?;
        let mut pending = vec![key];
        let mut group = std::collections::BTreeMap::new();
        while let Some(k) = pending.pop() {
            let r = l.records.get(k).ok_or_else(invalid)?;
            if let Some(prev) = group.insert(r.package.id.clone(), k.to_owned()) {
                if prev != k {
                    return Err(invalid());
                }
                continue;
            }
            pending.extend(r.dependencies.values().map(String::as_str));
        }
        for (id, k) in group {
            if plan.next.selected.get(&id) != Some(&k) {
                plan.next.grants.grants.remove(&id);
                plan.next.config.remove(&id);
            }
            plan.next.selected.insert(id, k);
        }
        Ok(plan)
    }
    pub fn rollback(host: &PluginHost, ctx: &RequestContext) -> Result<Self, PluginError> {
        let mut plan = Self::current(host, ctx)?;
        let old = host.store.batch(&ctx.workspace_root)?;
        if old.number == 0 || old.previous == old.selected {
            return Err(PluginError::new("NO_ROLLBACK", "没有可回退的版本"));
        }
        plan.next.selected = old.previous;
        plan.next
            .config
            .retain(|id, _| plan.next.selected.get(id) == plan.next.previous.get(id));
        plan.next
            .grants
            .grants
            .retain(|id, _| plan.next.selected.get(id) == plan.next.previous.get(id));
        Ok(plan)
    }
}
impl PluginHost {
    pub fn switch_batch(
        &self,
        ctx: &RequestContext,
        mut plan: SwitchPlan,
    ) -> Result<u64, PluginError> {
        let root = &ctx.workspace_root;
        let old = self.store.batch(root)?;
        if old.number != plan.expected_batch
            || plan.next.previous != old.selected
            || ctx.catalog_revision.checked_add(1) != Some(plan.next.revision)
        {
            return Err(stale());
        }
        let l = self.store.read_ledger()?;
        if l.revision != plan.ledger_revision {
            return Err(stale());
        }
        if self.store.policy.version() != plan.policy_version {
            return Err(stale());
        }
        for (id, key) in &plan.next.selected {
            if old.selected.get(id) != Some(key) || plan.refresh.contains(id) {
                let record = l.records.get(key).ok_or_else(invalid)?;
                self.store.policy.check(record, plan.policy_version)?;
                plan.next.approvals.insert(id.clone(), plan.policy_version);
            }
        }
        plan.next
            .approvals
            .retain(|id, _| plan.next.selected.contains_key(id));
        let (enabled, lock) = plan.next.view(&l)?;
        for (id, grants) in &plan.next.grants.grants {
            let key = plan.next.selected.get(id).ok_or_else(invalid)?;
            let pkg = &l.records[key].package;
            if grants.iter().any(|g| {
                g.user_id != ctx.user_id
                    || g.workspace != plan.next.canonical_root
                    || g.plugin_id != *id
                    || g.content_sha256 != pkg.content_sha256
                    || g.source != pkg.source
            }) {
                return Err(PluginError::new(
                    "GRANT_MISMATCH",
                    "授权与工作区或安装记录不一致",
                ));
            }
        }
        let mut changed = plan.refresh.clone();
        for name in old.selected.keys().chain(plan.next.selected.keys()) {
            if old.selected.get(name) != plan.next.selected.get(name)
                || old.grants.grants.get(name) != plan.next.grants.grants.get(name)
            {
                changed.insert(name.clone());
            }
        }
        let control_generation = self.current_control_gen_fn(ctx.control_generation);
        self.journal.record(
            "plugin_switch_begin",
            &ctx.user_id,
            root,
            "",
            "pending",
            serde_json::json!({"batch":plan.next.number}),
        )?;
        self.scopes
            .replace_batch(ctx, &changed, &enabled, &lock, || {
                if control_generation(root) != ctx.control_generation {
                    return Err(PluginError::new("CONTROL_HANDOVER", "控制权已变化"));
                }
                let _lock = self.store.write_lock.lock().unwrap();
                if self.store.policy.version() != plan.policy_version {
                    return Err(stale());
                }
                self.store.publish_batch(
                    root,
                    plan.expected_batch,
                    &plan.next,
                    Some(plan.ledger_revision),
                )
            })?;
        let revision = plan.next.revision;
        self.journal.record(
            "plugin_switch_commit",
            &ctx.user_id,
            root,
            "",
            "ok",
            serde_json::json!({"batch":plan.next.number,"revision":revision}),
        )?;
        self.broadcast_catalog_changed(root, revision)?;
        Ok(revision)
    }
}
