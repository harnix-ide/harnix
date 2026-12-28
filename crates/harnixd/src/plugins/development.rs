//! 开发链接只保存重新读取的位置。运行时仍使用核验过的副本。
use super::{
    PluginError, PluginHost, RequestContext, approval::ChangePreview, batch::invalid,
    source::SourceSpec, switch::SwitchPlan,
};
use std::path::Path;
impl PluginHost {
    pub fn preview_development(
        &self,
        ctx: &RequestContext,
        enabled: bool,
    ) -> Result<ChangePreview, PluginError> {
        let mut plan = SwitchPlan::current(self, ctx)?;
        plan.next.development = enabled;
        if !enabled {
            let ledger = self.store.read_ledger()?;
            plan.next.selected.retain(|_, key| {
                ledger
                    .records
                    .get(key)
                    .is_some_and(|r| r.source.kind != "link")
            });
            plan.next
                .grants
                .grants
                .retain(|id, _| plan.next.selected.contains_key(id));
        }
        self.prepare_change(ctx, plan)
    }
    pub fn preview_link(
        &self,
        ctx: &RequestContext,
        dir: &Path,
        proof: &str,
    ) -> Result<ChangePreview, PluginError> {
        if !self.store.batch(&ctx.workspace_root)?.development {
            return Err(PluginError::new(
                "DEV_DISABLED",
                "请先为当前工作区开启开发模式",
            ));
        }
        let mut items = self.discover_source(&SourceSpec::Link(dir.into()), proof)?;
        if items.len() != 1 || !items[0].subdir.is_empty() {
            return Err(invalid());
        }
        self.prepare_link(ctx, items.remove(0), None)
    }
    fn prepare_link(
        &self,
        ctx: &RequestContext,
        item: super::source::Candidate,
        id: Option<&str>,
    ) -> Result<ChangePreview, PluginError> {
        let (found, _) = item.summary.as_ref().map_err(Clone::clone)?;
        if id.is_some_and(|id| id != found) || item.source.kind != "link" {
            return Err(invalid());
        }
        let mut plan = SwitchPlan::current(self, ctx)?;
        if !plan.next.development {
            return Err(invalid());
        }
        let policy = self.store.policy.verification(found, "");
        let staged = self.importer.stage_candidate(&item, &policy)?;
        super::scope::validate_declarations(&staged.verified)?;
        plan.refresh.insert(found.clone());
        self.prepare(ctx, plan, Some(staged))
    }
    pub fn preview_reload(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<ChangePreview, PluginError> {
        let batch = self.store.batch(&ctx.workspace_root)?;
        if !batch.development {
            return Err(invalid());
        }
        let l = self.store.read_ledger()?;
        let key = batch.selected.get(id).ok_or_else(invalid)?;
        let r = l.records.get(key).ok_or_else(invalid)?;
        if r.source.kind != "link" {
            return Err(invalid());
        }
        let path = Path::new(r.source.path.as_deref().ok_or_else(invalid)?);
        if path
            .canonicalize()
            .map_err(super::store::records::storage)?
            != path
        {
            return Err(invalid());
        }
        let mut items = self.importer.discover(&SourceSpec::Link(path.into()))?;
        if items.len() != 1 || items[0].source != r.source || !items[0].subdir.is_empty() {
            return Err(invalid());
        }
        self.prepare_link(ctx, items.remove(0), Some(id))
    }
}
