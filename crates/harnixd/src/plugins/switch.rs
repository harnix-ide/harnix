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
    pub fn rollback_target(
        host: &PluginHost,
        ctx: &RequestContext,
        target: &str,
    ) -> Result<Self, PluginError> {
        if target.is_empty() {
            return Self::rollback(host, ctx);
        }
        let old = host.store.batch(&ctx.workspace_root)?;
        if old.number == 0 {
            return Err(PluginError::new("NO_ROLLBACK", "没有可回退的版本"));
        }
        let ledger = host.store.read_ledger()?;
        let dest = if old.previous.get(target) != old.selected.get(target) {
            old.previous.get(target).cloned()
        } else if let Some(k) = old.previous_versions.get(target)
            && old.selected.get(target) != Some(k)
            && ledger.records.contains_key(k)
        {
            Some(k.clone())
        } else {
            return Err(PluginError::new(
                "NO_ROLLBACK",
                "该插件没有可回退的上一版本",
            ));
        };
        let mut plan = Self::current(host, ctx)?;
        if let Some(prev_key) = dest {
            let rec = ledger.records.get(&prev_key).ok_or_else(invalid)?;
            if rec.source.kind == "link" && !old.development {
                return Err(PluginError::new("DEV_LINK_REQUIRED", "请明确选择开发目录"));
            }
            let mut pending = vec![prev_key.as_str()];
            let mut group = std::collections::BTreeMap::new();
            while let Some(k) = pending.pop() {
                let r = ledger.records.get(k).ok_or_else(|| {
                    PluginError::new("NO_ROLLBACK", "上一版本的依赖已被卸载，无法回退")
                })?;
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
                    plan.refresh.insert(id.clone());
                }
                plan.next.selected.insert(id, k);
            }
        } else {
            plan.next.selected.remove(target);
            plan.next.grants.grants.remove(target);
            plan.next.config.remove(target);
            plan.refresh.insert(target.to_string());
        }
        plan.next.view(&ledger)?;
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
        for (id, old_key) in &old.selected {
            if plan.next.selected.get(id) != Some(old_key) {
                plan.next
                    .previous_versions
                    .insert(id.clone(), old_key.clone());
            }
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
