//! 工作区选择、回退目标与授权只通过 current 一次提交。
use super::{
    PluginError,
    store::{
        EnabledPackageRef, Store, WorkspaceEnabledRecord, WorkspaceGrantsRecord, atomic_write_file,
        records::storage,
    },
};
use harnix_plugin::{InstallLedger, PluginLock};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceBatch {
    #[serde(default)]
    pub config: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub approvals: BTreeMap<String, u64>,
    pub number: u64,
    pub revision: u64,
    pub canonical_root: String,
    pub selected: BTreeMap<String, String>,
    pub previous: BTreeMap<String, String>,
    #[serde(default)]
    pub previous_versions: BTreeMap<String, String>,
    pub grants: WorkspaceGrantsRecord,
    #[serde(default)]
    pub development: bool,
}
pub(crate) fn invalid() -> PluginError {
    PluginError::new("BATCH_INVALID", "工作区批次或安装引用无效")
}
pub(crate) fn stale() -> PluginError {
    PluginError::new("REVISION_CONFLICT", "安装或工作区版本已变化，请重新预览")
}

impl WorkspaceBatch {
    pub(crate) fn view(
        &self,
        l: &InstallLedger,
    ) -> Result<(WorkspaceEnabledRecord, PluginLock), PluginError> {
        let mut enabled = WorkspaceEnabledRecord::empty(Path::new(&self.canonical_root));
        let mut lock = PluginLock::default();
        let mut counts = BTreeMap::<&str, usize>::new();
        for r in l.records.values() {
            *counts.entry(&r.package.id).or_default() += 1;
        }
        for r in l.records.values() {
            if counts[r.package.id.as_str()] == 1 {
                lock.plugins.insert(r.package.id.clone(), r.legacy());
            }
        }
        for (id, key) in &self.selected {
            let r = l.records.get(key).ok_or_else(invalid)?;
            if (r.source.kind == "link" && !self.development)
                || r.package.id != *id
                || r.dependencies
                    .iter()
                    .any(|(name, k)| self.selected.get(name) != Some(k))
            {
                return Err(invalid());
            }
            lock.plugins.insert(id.clone(), r.legacy());
            enabled.enabled.insert(
                id.clone(),
                EnabledPackageRef {
                    record_key: Some(key.clone()),
                    approved: self.approvals.get(id).copied().unwrap_or_default(),
                    plugin_id: id.clone(),
                    version: r.package.version.clone(),
                    content_sha256: r.package.content_sha256.clone(),
                    source_kind: r.source.kind.clone(),
                    source_path: r.source.path.clone(),
                },
            );
        }
        Ok((enabled, lock))
    }
    pub(crate) fn replace_selection(
        &mut self,
        e: &WorkspaceEnabledRecord,
        l: &InstallLedger,
    ) -> Result<(), PluginError> {
        let mut selected = BTreeMap::new();
        for (id, s) in &e.enabled {
            let mut matches = l.records.iter().filter(|(_, r)| {
                r.package.id == *id
                    && s.version == r.package.version
                    && s.content_sha256 == r.package.content_sha256
                    && s.source_kind == r.source.kind
                    && s.source_path == r.source.path
            });
            let (key, _) = matches.next().ok_or_else(invalid)?;
            if matches.next().is_some() {
                return Err(invalid());
            }
            selected.insert(id.clone(), key.clone());
        }
        self.selected = selected;
        Ok(())
    }
}
pub(crate) fn read_current(dir: &Path) -> Result<Option<WorkspaceBatch>, PluginError> {
    let pointer = match fs::read_to_string(dir.join("current")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        r => r.map_err(storage)?,
    };
    if pointer.len() != 64 || !pointer.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let data = fs::read(dir.join(format!("batch-{pointer}.json"))).map_err(storage)?;
    if super::journal::sha256_hex(&data) != pointer {
        return Err(invalid());
    }
    let batch: WorkspaceBatch = serde_json::from_slice(&data).map_err(|_| invalid())?;
    if batch.grants.canonical_root != batch.canonical_root || batch.number == 0 {
        return Err(invalid());
    }
    Ok(Some(batch))
}
impl Store {
    pub(crate) fn current(&self, root: &Path) -> Result<Option<WorkspaceBatch>, PluginError> {
        let b = read_current(&self.workspace_dir(root))?;
        if b.as_ref()
            .is_some_and(|b| Path::new(&b.canonical_root) != root)
        {
            return Err(invalid());
        }
        Ok(b)
    }
    pub fn batch(&self, root: &Path) -> Result<WorkspaceBatch, PluginError> {
        if let Some(b) = self.current(root)? {
            return Ok(b);
        }
        let mut b = WorkspaceBatch {
            approvals: BTreeMap::new(),
            config: BTreeMap::new(),
            number: 0,
            revision: 0,
            canonical_root: root.display().to_string(),
            selected: BTreeMap::new(),
            previous: BTreeMap::new(),
            previous_versions: BTreeMap::new(),
            grants: self.read_workspace_grants(root)?,
            development: false,
        };
        b.replace_selection(&self.read_workspace_enabled(root)?, &self.read_ledger()?)?;
        Ok(b)
    }
    pub fn commit_batch(
        &self,
        root: &Path,
        expected: u64,
        next: &WorkspaceBatch,
    ) -> Result<(), PluginError> {
        let _lock = self.write_lock.lock().unwrap();
        self.publish_batch(root, expected, next, None)
    }
    pub(crate) fn publish_batch(
        &self,
        root: &Path,
        expected: u64,
        next: &WorkspaceBatch,
        revision: Option<u64>,
    ) -> Result<(), PluginError> {
        let l = self.read_ledger()?;
        if revision.is_some_and(|v| v != l.revision)
            || self.current(root)?.map_or(0, |b| b.number) != expected
            || expected.checked_add(1) != Some(next.number)
        {
            return Err(stale());
        }
        if Path::new(&next.canonical_root) != root
            || next.grants.canonical_root != next.canonical_root
        {
            return Err(invalid());
        }
        if next
            .previous
            .iter()
            .any(|(id, k)| l.records.get(k).is_none_or(|r| r.package.id != *id))
        {
            return Err(invalid());
        }
        next.view(&l)?;
        let dir = self.workspace_dir(root);
        let bytes = serde_json::to_vec(next).map_err(|_| invalid())?;
        let digest = super::journal::sha256_hex(&bytes);
        atomic_write_file(&dir.join(format!("batch-{digest}.json")), &bytes)?;
        #[cfg(unix)]
        fs::File::open(&dir)
            .and_then(|f| f.sync_all())
            .map_err(storage)?;
        #[cfg(test)]
        self.check_fault(super::store::FaultPoint::BeforePointer)?;
        atomic_write_file(&dir.join("current"), digest.as_bytes())?;
        #[cfg(unix)]
        fs::File::open(&dir)
            .and_then(|f| f.sync_all())
            .map_err(storage)?;
        #[cfg(test)]
        self.check_fault(super::store::FaultPoint::AfterPointer)?;
        Ok(())
    }
    pub fn uninstall_record(&self, key: &str) -> Result<(), PluginError> {
        self.uninstall_at(key, None)
    }
    pub(crate) fn uninstall_at(&self, key: &str, revision: Option<u64>) -> Result<(), PluginError> {
        let _lock = self.write_lock.lock().unwrap();
        let mut l = self.read_ledger()?;
        if revision.is_some_and(|v| v != l.revision) {
            return Err(stale());
        }
        let target = l.records.get(key).ok_or_else(invalid)?;
        let mut users = Vec::new();
        for r in l.records.values() {
            if r.dependencies.values().any(|v| v == key) {
                users.push(r.package.id.clone())
            }
        }
        for entry in fs::read_dir(self.home().join("plugins/workspaces")).map_err(storage)? {
            let entry = entry.map_err(storage)?;
            if !entry.file_type().map_err(storage)?.is_dir() {
                continue;
            }
            let dir = entry.path();
            if let Some(b) = read_current(&dir)? {
                if b.selected
                    .values()
                    .chain(b.previous.values())
                    .any(|v| v == key)
                {
                    users.push(b.canonical_root)
                }
            } else if dir.join("enabled.json").try_exists().map_err(storage)? {
                let old: WorkspaceEnabledRecord =
                    serde_json::from_slice(&fs::read(dir.join("enabled.json")).map_err(storage)?)
                        .map_err(|_| invalid())?;
                if old
                    .enabled
                    .get(&target.package.id)
                    .is_some_and(|s| s.content_sha256 == target.package.content_sha256)
                {
                    users.push(old.canonical_root)
                }
            }
        }
        if !users.is_empty() {
            return Err(PluginError::new("RECORD_IN_USE", users.join("、")));
        }
        l.records.remove(key);
        l.revision = l.revision.checked_add(1).ok_or_else(invalid)?;
        self.save_ledger(&l)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::store::FaultPoint;
    #[test]
    fn restart_before_broadcast() {
        for (pt, expected) in [
            (FaultPoint::BeforePointer, 0),
            (FaultPoint::AfterPointer, 1),
        ] {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().canonicalize().unwrap();
            let store = Store::open(&root).unwrap();
            let mut batch = store.batch(&root).unwrap();
            batch.number = 1;
            batch.revision = 4;
            store.set_fault(Some(pt));
            assert!(store.commit_batch(&root, 0, &batch).is_err());
            let restored = Store::open(&root).unwrap().batch(&root).unwrap();
            assert_eq!(restored.number, expected);
            if expected == 1 {
                assert_eq!(restored, batch)
            }
        }
    }
}
#[cfg(test)]
mod process_tests {
    use super::super::{PluginHost, RequestContext, import::Importer, store::FaultPoint};
    use std::{fs, path::PathBuf, process::Command};
    const BOUNDARIES: [FaultPoint; 5] = [
        FaultPoint::AfterObjectCopy,
        FaultPoint::AfterLockWrite,
        FaultPoint::BeforePointer,
        FaultPoint::AfterPointer,
        FaultPoint::BeforeBroadcast,
    ];
    #[test]
    fn power_loss_at_each_commit() {
        if let Some(home) = std::env::var_os("HARNIX_TEST_CRASH_ROOT") {
            let home = PathBuf::from(home);
            let point: usize = std::env::var("HARNIX_TEST_CRASH_AT")
                .unwrap()
                .parse()
                .unwrap();
            let host = PluginHost::open(&home).unwrap();
            let root = home.join("project");
            let mut ctx = RequestContext {
                workspace_root: root,
                user_id: "alice".into(),
                client_id: 1,
                catalog_revision: 0,
                control_generation: 0,
            };
            let i = Importer::new(host.store().staging_dir());
            let dir = home.join("src");
            fs::create_dir_all(dir.join("commands")).unwrap();
            for (idx, version) in ["1.0.0", "1.1.0"].iter().enumerate() {
                fs::write(dir.join("harnix-plugin.json"),serde_json::json!({"schema_version":1,"id":"acme.review","version":version,"api_version":"^1.0","name":"Review","capabilities":[],"contributions":{"commands":["commands/"]}}).to_string()).unwrap();
                fs::write(dir.join("commands/check.md"), format!("review {version}")).unwrap();
                let preview = i.preview(&ctx, &dir).unwrap();
                let p = host
                    .prepare_install(&ctx, i.confirm(&ctx, &preview.ticket).unwrap())
                    .unwrap();
                if idx == 1 {
                    host.store().set_fault(Some(BOUNDARIES[point]));
                }
                ctx.catalog_revision = host.confirm_change(&ctx, &p.ticket, version).unwrap();
            }
            panic!("没有命中故障点")
        }
        for (i, point) in BOUNDARIES.iter().enumerate() {
            let t = tempfile::tempdir().unwrap();
            let home = t.path().canonicalize().unwrap();
            let root = home.join("project");
            fs::create_dir(&root).unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "plugins::batch::process_tests::power_loss_at_each_commit",
                    "--exact",
                ])
                .env("HARNIX_TEST_CRASH_ROOT", &home)
                .env("HARNIX_TEST_CRASH_AT", i.to_string())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(73), "{point:?}");
            let host = PluginHost::open(&home).unwrap();
            let batch = host.store().batch(&root).unwrap();
            let expected = if i < 3 { "1.0.0" } else { "1.1.0" };
            let ledger = host.store().read_ledger().unwrap();
            let r = &ledger.records[&batch.selected["acme.review"]];
            assert_eq!(r.package.version, expected);
            assert!(batch.grants.grants.is_empty());
            assert_eq!(batch.number, if i < 3 { 1 } else { 2 });
            assert_eq!(
                host.store()
                    .verify_record(r, 0)
                    .unwrap()
                    .package
                    .package_ref,
                r.package
            );
            assert_eq!(
                host.snapshot(&root).instances["acme.review"]
                    .package
                    .version,
                expected
            );
            assert!(!host.journal().read_decrypted().unwrap().is_empty())
        }
    }
}
