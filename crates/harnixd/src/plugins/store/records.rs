use super::*;
use crate::plugins::verify::SIGNATURE_FILE;
use harnix_plugin::{InstallLedger, InstallRecord, decode_lock, encode_ledger};

pub(crate) fn storage(e: std::io::Error) -> PluginError {
    PluginError::new("IO_ERROR", e.to_string())
}

impl StagedPackage {
    pub fn install_record(&self) -> Result<InstallRecord, PluginError> {
        let path = self.source_dir.display().to_string();
        let mut package = self.verified.package.package_ref.clone();
        let source = self.source.clone().unwrap_or_else(|| LockSource {
            kind: "local_copy".into(),
            path: Some(path.clone()),
            url: None,
            git_ref: None,
            commit: None,
        });
        if self.source.is_none() {
            package.source = format!("local_copy:{path}")
        }
        let signature = match fs::read(self.staged_dir.join(SIGNATURE_FILE)) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(storage(e)),
        };
        Ok(InstallRecord {
            package,
            source,
            subdir: self.subdir.clone(),
            owner_id: self.owner_id.clone(),
            repository_id: self.repository_id.clone(),
            signature,
            signature_status: self.verified.signature_status.clone(),
            installed_ms: now_unix_ms(),
            dependencies: BTreeMap::new(),
        })
    }
}
impl Store {
    pub fn read_ledger(&self) -> Result<InstallLedger, PluginError> {
        if let Some(reason) = self.lock_corrupt_reason() {
            return Err(PluginError::new("LOCK_CORRUPT", reason));
        }
        let bytes = match fs::read(self.lock_path()) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(InstallLedger::default());
            }
            Err(e) => return Err(storage(e)),
        };
        decode_ledger(&bytes).map_err(|diag| {
            *self.lock_corrupt.write().unwrap() = Some(diag.to_string());
            PluginError::new("LOCK_CORRUPT", diag.to_string())
        })
    }
    pub(crate) fn save_ledger(&self, l: &InstallLedger) -> Result<(), PluginError> {
        let data =
            encode_ledger(l).map_err(|d| PluginError::new("LOCK_ENCODE_FAILED", d.to_string()))?;
        let path = self.lock_path();
        if path.try_exists().map_err(storage)? {
            let original = fs::read(&path).map_err(storage)?;
            if decode_lock(&original).is_ok() {
                let backup = self.home.join("plugins.lock.json.v1");
                if !backup.try_exists().map_err(storage)? {
                    atomic_write_file(&backup, &original)?
                } else if fs::read(&backup).map_err(storage)? != original {
                    return Err(PluginError::new("BACKUP_CONFLICT", "旧锁备份不一致"));
                }
            }
        }
        atomic_write_file(&path, &data)
    }
    /// 旧客户端只能使用工作区已选中的记录，未选时必须唯一。
    pub(crate) fn projected_lock(
        &self,
        enabled: Option<&WorkspaceEnabledRecord>,
    ) -> Result<PluginLock, PluginError> {
        let mut result = PluginLock::default();
        let mut ambiguous = BTreeSet::new();
        for r in self.read_ledger()?.records.values() {
            let id = &r.package.id;
            if let Some(s) = enabled.and_then(|ws| ws.enabled.get(id))
                && (s.version != r.package.version
                    || s.content_sha256 != r.package.content_sha256
                    || s.source_kind != r.source.kind
                    || s.source_path != r.source.path)
            {
                continue;
            }
            if result.plugins.insert(id.clone(), r.legacy()).is_some() {
                ambiguous.insert(id.clone());
            }
        }
        for id in ambiguous {
            result.plugins.remove(&id);
        }
        Ok(result)
    }
    pub fn read_lock(&self) -> Result<PluginLock, PluginError> {
        self.projected_lock(None)
    }
    pub(crate) fn workspace_lock(&self, root: &Path) -> Result<PluginLock, PluginError> {
        if let Some(b) = self.current(root)? {
            return Ok(b.view(&self.read_ledger()?)?.1);
        }
        self.projected_lock(Some(&self.read_workspace_enabled(root)?))
    }
    pub fn register(
        &self,
        staged: StagedPackage,
        record: InstallRecord,
        expected_revision: u64,
    ) -> Result<String, PluginError> {
        self.add_record(staged, record, Some(expected_revision))
    }
    pub fn install(&self, staged: StagedPackage) -> Result<PackageRef, PluginError> {
        let r = staged.install_record()?;
        let p = r.package.clone();
        self.add_record(staged, r, None)?;
        Ok(p)
    }
    fn add_record(
        &self,
        staged: StagedPackage,
        record: InstallRecord,
        expected: Option<u64>,
    ) -> Result<String, PluginError> {
        let mut actual = staged.install_record()?;
        actual.dependencies.clone_from(&record.dependencies);
        actual.installed_ms = record.installed_ms;
        if actual != record {
            return Err(PluginError::new(
                "PACKAGE_MISMATCH",
                "安装记录与暂存包不一致",
            ));
        }
        let p = &record.package;
        self.policy.check(&record, self.policy.version())?;
        let mut policy = self.policy.verification(&p.id, &p.source);
        if staged.policy.require_signature {
            policy.require_signature = true;
        }
        policy.canonical_source = p.source.clone();
        policy.confirmed_source = Some(p.source.clone());
        policy.expected_digest = Some(p.content_sha256.clone());
        policy.confirmed_digest = policy.expected_digest.clone();
        let verified = verify_package(&staged.staged_dir, &policy)?;
        super::super::ensure_manifest_runtime_supported(&verified.package.manifest, self.runtimes)?;
        if verified.package.package_ref != *p
            || verified.signature_status != record.signature_status
        {
            return Err(PluginError::new(
                "PACKAGE_MISMATCH",
                "安装包已变化或要求执行程序",
            ));
        }
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PluginError::new("LOCK_POISONED", "存储写锁异常"))?;
        self.policy.check(&record, self.policy.version())?;
        let mut l = self.read_ledger()?;
        let key = record.key();
        if expected.is_none()
            && l.records
                .iter()
                .any(|(k, v)| v.package.id == p.id && k != &key)
        {
            return Err(PluginError::new(
                "PACKAGE_CONFLICT",
                "插件已安装不同版本或来源，禁止静默替换",
            ));
        }
        if expected.is_some_and(|n| n != l.revision) {
            return Err(PluginError::new("REVISION_CONFLICT", "安装记录已变化"));
        }
        #[cfg(test)]
        self.check_fault(FaultPoint::BeforeObjectCopy)?;
        self.write_immutable_object(&staged.staged_dir, &p.content_sha256, &p.source)?;
        #[cfg(test)]
        self.check_fault(FaultPoint::AfterObjectCopy)?;
        if l.records.contains_key(&key) {
            return Ok(key);
        }
        l.records.insert(key.clone(), record);
        l.revision = l
            .revision
            .checked_add(1)
            .ok_or_else(|| PluginError::new("LOCK_CORRUPT", "版本号已超限"))?;
        #[cfg(test)]
        self.check_fault(FaultPoint::BeforeLockWrite)?;
        self.save_ledger(&l)?;
        #[cfg(test)]
        self.check_fault(FaultPoint::AfterLockWrite)?;
        Ok(key)
    }
}
