//! 用户级插件持久化存储：锁文件、不可变只读对象副本、按工作区隔离的启用记录与故障恢复。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use harnix_plugin::{
    CapabilityGrant, LOCK_FILE, LockEntry, LockSource, PackageRef, PluginLock, decode_lock,
    encode_lock,
};
use serde::{Deserialize, Serialize};

use super::PluginError;
use super::import::StagedPackage;
use super::journal::sha256_hex;
use super::verify::{VerifiedPackage, VerifyPolicy, verify_package};

pub const PLUGINS_SUBDIR: &str = "plugins";
pub const OBJECTS_SUBDIR: &str = "objects";
pub const WORKSPACES_SUBDIR: &str = "workspaces";
pub const STAGING_SUBDIR: &str = "staging";
pub const ENABLED_FILENAME: &str = "enabled.json";
pub const GRANTS_FILENAME: &str = "grants.json";
const WORKSPACE_SCHEMA_VERSION: u32 = 1;

/// 单个工作区内被启用的插件包引用（规范根与摘要共同持久化，授权单存）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnabledPackageRef {
    pub plugin_id: String,
    pub version: String,
    pub content_sha256: String,
    pub source_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

/// 单个工作区的持久化启用清单（`<home>/plugins/workspaces/<hash>/enabled.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEnabledRecord {
    pub schema_version: u32,
    pub canonical_root: String,
    pub enabled: BTreeMap<String, EnabledPackageRef>,
}

impl WorkspaceEnabledRecord {
    pub fn empty(canonical_root: &Path) -> Self {
        Self {
            schema_version: WORKSPACE_SCHEMA_VERSION,
            canonical_root: canonical_root.display().to_string(),
            enabled: BTreeMap::new(),
        }
    }
}

/// 单个工作区的持久化能力授权记录（与启用清单分文件存放）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGrantsRecord {
    pub schema_version: u32,
    pub canonical_root: String,
    pub grants: BTreeMap<String, Vec<CapabilityGrant>>,
}

impl WorkspaceGrantsRecord {
    pub fn empty(canonical_root: &Path) -> Self {
        Self {
            schema_version: WORKSPACE_SCHEMA_VERSION,
            canonical_root: canonical_root.display().to_string(),
            grants: BTreeMap::new(),
        }
    }
}

/// 恢复阶段检测到的异常包（副本被篡改或缺失；仅隔离受影响实例，不回退到源目录）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuspendedPackage {
    pub plugin_id: String,
    pub version: String,
    pub content_sha256: String,
    pub source_label: String,
    pub reason: String,
}

/// 恢复结果：健康可加载包 + 被隔离的异常包。
#[derive(Debug, Clone)]
pub struct WorkspaceRecovery {
    pub verified: Vec<VerifiedPackage>,
    pub suspended: Vec<SuspendedPackage>,
}

/// 测试专用持久化边界故障注入点（仅 `#[cfg(test)]` 存在）。
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultPoint {
    BeforeObjectCopy,
    AfterObjectCopy,
    BeforeLockWrite,
    AfterLockWrite,
    BeforeEnabledWrite,
    AfterEnabledWrite,
    BeforeBroadcast,
}

/// 解析默认用户插件根目录（Unix `~/.harnix`，Windows `%USERPROFILE%\.harnix`）。
/// 绝不从可清理的 `XDG_RUNTIME_DIR` 推导。
pub fn default_plugin_home() -> Result<PathBuf, PluginError> {
    #[cfg(windows)]
    let base = std::env::var_os("USERPROFILE").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("HOME").map(PathBuf::from);

    let Some(home) = base else {
        return Err(PluginError::new(
            "NO_USER_HOME",
            "无法确定用户主目录，无法初始化插件持久化目录",
        ));
    };
    Ok(home.join(".harnix"))
}

/// 用户级插件持久化存储。
pub struct Store {
    home: PathBuf,
    write_lock: Mutex<()>,
    lock_corrupt: RwLock<Option<String>>,
    #[cfg(test)]
    fault: Mutex<Option<FaultPoint>>,
}

impl Store {
    /// 打开或初始化显式指定的插件用户目录（测试传入临时目录）。
    pub fn open(home: &Path) -> Result<Self, PluginError> {
        let plugins_dir = home.join(PLUGINS_SUBDIR);
        fs::create_dir_all(plugins_dir.join(OBJECTS_SUBDIR))
            .map_err(|e| PluginError::new("IO_ERROR", format!("创建插件对象目录失败: {e}")))?;
        fs::create_dir_all(plugins_dir.join(WORKSPACES_SUBDIR))
            .map_err(|e| PluginError::new("IO_ERROR", format!("创建工作区状态目录失败: {e}")))?;
        fs::create_dir_all(plugins_dir.join(STAGING_SUBDIR))
            .map_err(|e| PluginError::new("IO_ERROR", format!("创建导入暂存目录失败: {e}")))?;

        let mut corrupt_reason = None;
        let lock_path = home.join(LOCK_FILE);
        if lock_path.exists() {
            match fs::read(&lock_path) {
                Ok(bytes) => {
                    if let Err(diag) = decode_lock(&bytes) {
                        // 锁文件损坏时原样保留字节，进入只读降级，不覆盖不删除
                        corrupt_reason = Some(diag.to_string());
                    }
                }
                Err(e) => {
                    corrupt_reason = Some(format!("读取锁文件失败: {e}"));
                }
            }
        }

        cleanup_leftover_temps(&plugins_dir.join(OBJECTS_SUBDIR));

        Ok(Self {
            home: home.to_path_buf(),
            write_lock: Mutex::new(()),
            lock_corrupt: RwLock::new(corrupt_reason),
            #[cfg(test)]
            fault: Mutex::new(None),
        })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.home.join(PLUGINS_SUBDIR).join(STAGING_SUBDIR)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.home.join(LOCK_FILE)
    }

    pub fn objects_dir(&self) -> PathBuf {
        self.home.join(PLUGINS_SUBDIR).join(OBJECTS_SUBDIR)
    }

    pub fn object_dir(&self, content_sha256: &str) -> PathBuf {
        self.objects_dir().join(content_sha256)
    }

    pub fn workspace_dir(&self, canon_root: &Path) -> PathBuf {
        let hash = sha256_hex(canon_root.to_string_lossy().as_bytes());
        self.home
            .join(PLUGINS_SUBDIR)
            .join(WORKSPACES_SUBDIR)
            .join(hash)
    }

    pub fn workspace_enabled_path(&self, canon_root: &Path) -> PathBuf {
        self.workspace_dir(canon_root).join(ENABLED_FILENAME)
    }

    pub fn workspace_grants_path(&self, canon_root: &Path) -> PathBuf {
        self.workspace_dir(canon_root).join(GRANTS_FILENAME)
    }

    pub fn is_lock_corrupt(&self) -> bool {
        self.lock_corrupt.read().unwrap().is_some()
    }

    pub fn lock_corrupt_reason(&self) -> Option<String> {
        self.lock_corrupt.read().unwrap().clone()
    }

    #[cfg(test)]
    pub fn set_fault(&self, point: Option<FaultPoint>) {
        *self.fault.lock().unwrap() = point;
    }

    #[cfg(test)]
    pub(crate) fn check_fault(&self, expected: FaultPoint) -> Result<(), PluginError> {
        let mut guard = self.fault.lock().unwrap();
        if *guard == Some(expected) {
            *guard = None;
            return Err(PluginError::new(
                "INJECTED_FAULT",
                format!("注入持久化边界故障: {expected:?}"),
            ));
        }
        Ok(())
    }

    /// 读取当前锁文件快照；文件不存在返回空锁，锁损坏返回 `LOCK_CORRUPT`。
    pub fn read_lock(&self) -> Result<PluginLock, PluginError> {
        if let Some(reason) = self.lock_corrupt_reason() {
            return Err(PluginError::new("LOCK_CORRUPT", reason));
        }
        let path = self.lock_path();
        if !path.exists() {
            return Ok(PluginLock::default());
        }
        let bytes = fs::read(&path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("读取锁文件失败: {e}")))?;
        decode_lock(&bytes).map_err(|diag| {
            *self.lock_corrupt.write().unwrap() = Some(diag.to_string());
            PluginError::new("LOCK_CORRUPT", diag.to_string())
        })
    }

    /// 将已确认暂存的插件包安装到不可变对象目录并更新 `plugins.lock.json`。
    /// 同一包的重复安装复用同一 `PackageRef` 和同一份磁盘副本；同 ID 不同版本或来源拒绝替换。
    pub fn install(&self, staged: StagedPackage) -> Result<PackageRef, PluginError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PluginError::new("LOCK_POISONED", "存储写锁异常"))?;

        let mut lock = self.read_lock()?;

        let source_path = staged.source_dir.display().to_string();
        let canonical_source = format!("local_copy:{source_path}");
        let expected_digest = staged.verified.package.package_ref.content_sha256.clone();

        // 写入对象前再次核验暂存包完整性
        let mut policy = VerifyPolicy::third_party(&canonical_source);
        policy.confirmed_source = Some(canonical_source.clone());
        policy.confirmed_digest = Some(expected_digest.clone());
        policy.expected_digest = Some(expected_digest.clone());
        let re_verified = verify_package(&staged.staged_dir, &policy)?;
        let plugin_id = re_verified.package.manifest.id.clone();
        let version = re_verified.package.manifest.version.clone();
        let digest = re_verified.package.package_ref.content_sha256.clone();
        if digest != expected_digest {
            return Err(PluginError::new(
                "DIGEST_MISMATCH",
                "暂存包内容摘要在落盘前发生变化",
            ));
        }

        if let Some(existing) = lock.plugins.get(&plugin_id) {
            let same_source = existing.source.kind == "local_copy"
                && existing.source.path.as_deref() == Some(source_path.as_str());
            if existing.version == version && existing.content_sha256 == digest && same_source {
                // 确认对象副本完好；如缺失则从暂存重新写入一份，否则直接复用
                let obj_dir = self.object_dir(&digest);
                if !obj_dir.is_dir()
                    || verify_installed_object(&obj_dir, &plugin_id, &version, &digest).is_err()
                {
                    self.write_immutable_object(&staged.staged_dir, &digest, &canonical_source)?;
                }
                return Ok(PackageRef {
                    id: plugin_id,
                    version,
                    content_sha256: digest,
                    source: canonical_source,
                });
            }
            return Err(PluginError::new(
                "PACKAGE_CONFLICT",
                format!(
                    "插件 `{plugin_id}` 已安装不同版本或来源（已装 {} / {}，新包 {} / {}），禁止静默替换",
                    existing.version, existing.content_sha256, version, digest
                ),
            ));
        }

        #[cfg(test)]
        self.check_fault(FaultPoint::BeforeObjectCopy)?;

        self.write_immutable_object(&staged.staged_dir, &digest, &canonical_source)?;

        #[cfg(test)]
        self.check_fault(FaultPoint::AfterObjectCopy)?;

        #[cfg(test)]
        self.check_fault(FaultPoint::BeforeLockWrite)?;

        let entry = LockEntry {
            version: version.clone(),
            source: LockSource {
                kind: "local_copy".to_string(),
                url: None,
                git_ref: None,
                commit: None,
                path: Some(source_path.clone()),
            },
            content_sha256: digest.clone(),
            signature_status: re_verified.signature_status.clone(),
            installed_ms: now_unix_ms(),
        };
        lock.plugins.insert(plugin_id.clone(), entry);
        let encoded = encode_lock(&lock)
            .map_err(|d| PluginError::new("LOCK_ENCODE_FAILED", d.to_string()))?;
        atomic_write_file(&self.lock_path(), &encoded)?;

        #[cfg(test)]
        self.check_fault(FaultPoint::AfterLockWrite)?;

        Ok(PackageRef {
            id: plugin_id,
            version,
            content_sha256: digest,
            source: canonical_source,
        })
    }

    fn write_immutable_object(
        &self,
        staged_dir: &Path,
        digest: &str,
        canonical_source: &str,
    ) -> Result<(), PluginError> {
        let final_dir = self.object_dir(digest);
        let verify_existing = || {
            let mut p = VerifyPolicy::third_party(canonical_source);
            p.confirmed_source = Some(canonical_source.to_string());
            p.confirmed_digest = Some(digest.to_string());
            p.expected_digest = Some(digest.to_string());
            verify_package(&final_dir, &p)
        };
        if final_dir.is_dir() {
            // 已有同内容摘要的不可变副本且核验通过时直接复用，不写第二份
            if let Ok(v) = verify_existing()
                && v.package.package_ref.content_sha256 == digest
            {
                return Ok(());
            }
            return Err(PluginError::new(
                "OBJECT_TAMPERED",
                format!("对象目录 `{digest}` 存在但核验失败，拒绝覆盖"),
            ));
        }

        let tmp_dir = self
            .objects_dir()
            .join(format!("{digest}.tmp.{}", random_hex_8()));
        copy_dir_readonly(staged_dir, &tmp_dir)?;
        if let Err(err) = fs::rename(&tmp_dir, &final_dir) {
            let _ = remove_dir_force(&tmp_dir);
            if final_dir.is_dir()
                && let Ok(v) = verify_existing()
                && v.package.package_ref.content_sha256 == digest
            {
                return Ok(());
            }
            return Err(PluginError::new(
                "IO_ERROR",
                format!("提交插件不可变对象目录失败: {err}"),
            ));
        }
        Ok(())
    }

    /// 读取指定规范工作区的启用记录；不存在时返回空记录。
    pub fn read_workspace_enabled(
        &self,
        canon_root: &Path,
    ) -> Result<WorkspaceEnabledRecord, PluginError> {
        let path = self.workspace_enabled_path(canon_root);
        if !path.exists() {
            return Ok(WorkspaceEnabledRecord::empty(canon_root));
        }
        let bytes = fs::read(&path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("读取工作区启用记录失败: {e}")))?;
        let record: WorkspaceEnabledRecord = serde_json::from_slice(&bytes).map_err(|e| {
            PluginError::new(
                "WORKSPACE_STATE_CORRUPT",
                format!("工作区启用记录损坏: {e}"),
            )
        })?;
        if record.schema_version != WORKSPACE_SCHEMA_VERSION {
            return Err(PluginError::new(
                "WORKSPACE_STATE_CORRUPT",
                format!("不支持的工作区启用记录版本 {}", record.schema_version),
            ));
        }
        if record.canonical_root != canon_root.display().to_string() {
            return Err(PluginError::new(
                "WORKSPACE_ROOT_MISMATCH",
                "工作区启用记录与当前规范路径不一致",
            ));
        }
        Ok(record)
    }

    /// 原子写入指定规范工作区的启用记录。
    pub fn write_workspace_enabled(
        &self,
        canon_root: &Path,
        record: &WorkspaceEnabledRecord,
    ) -> Result<(), PluginError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PluginError::new("LOCK_POISONED", "存储写锁异常"))?;

        #[cfg(test)]
        self.check_fault(FaultPoint::BeforeEnabledWrite)?;

        let dir = self.workspace_dir(canon_root);
        fs::create_dir_all(&dir)
            .map_err(|e| PluginError::new("IO_ERROR", format!("创建工作区状态目录失败: {e}")))?;
        let bytes = serde_json::to_vec_pretty(record)
            .map_err(|e| PluginError::new("ENCODE_FAILED", format!("编码启用记录失败: {e}")))?;
        atomic_write_file(&dir.join(ENABLED_FILENAME), &bytes)?;

        #[cfg(test)]
        self.check_fault(FaultPoint::AfterEnabledWrite)?;

        Ok(())
    }

    /// 读取指定工作区独立保存的能力授权记录。
    pub fn read_workspace_grants(
        &self,
        canon_root: &Path,
    ) -> Result<WorkspaceGrantsRecord, PluginError> {
        let path = self.workspace_grants_path(canon_root);
        if !path.exists() {
            return Ok(WorkspaceGrantsRecord::empty(canon_root));
        }
        let bytes = fs::read(&path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("读取工作区授权记录失败: {e}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| PluginError::new("GRANTS_CORRUPT", format!("工作区授权记录损坏: {e}")))
    }

    /// 原子保存工作区能力授权记录。
    pub fn write_workspace_grants(
        &self,
        canon_root: &Path,
        record: &WorkspaceGrantsRecord,
    ) -> Result<(), PluginError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PluginError::new("LOCK_POISONED", "存储写锁异常"))?;
        let dir = self.workspace_dir(canon_root);
        fs::create_dir_all(&dir)
            .map_err(|e| PluginError::new("IO_ERROR", format!("创建工作区授权目录失败: {e}")))?;
        let bytes = serde_json::to_vec_pretty(record)
            .map_err(|e| PluginError::new("ENCODE_FAILED", format!("编码授权记录失败: {e}")))?;
        atomic_write_file(&dir.join(GRANTS_FILENAME), &bytes)
    }

    /// 恢复指定工作区所有已启用的健康插件包（只读安装副本，绝不从源目录恢复）。
    pub fn recover(&self, root: &Path) -> Result<Vec<VerifiedPackage>, PluginError> {
        Ok(self.recover_detailed(root)?.verified)
    }

    /// 恢复指定工作区已启用包，同时返回核验失败被隔离的异常包列表。
    pub fn recover_detailed(&self, root: &Path) -> Result<WorkspaceRecovery, PluginError> {
        let canon = root
            .canonicalize()
            .map_err(|e| PluginError::new("INVALID_WORKSPACE", format!("规范化工作区失败: {e}")))?;
        let lock = self.read_lock()?;
        let enabled = self.read_workspace_enabled(&canon)?;

        let mut verified = Vec::new();
        let mut suspended = Vec::new();

        for (plugin_id, sel) in &enabled.enabled {
            let source_label = format_source_label(&sel.source_kind, sel.source_path.as_deref());
            let Some(lock_entry) = lock.plugins.get(plugin_id) else {
                suspended.push(SuspendedPackage {
                    plugin_id: plugin_id.clone(),
                    version: sel.version.clone(),
                    content_sha256: sel.content_sha256.clone(),
                    source_label,
                    reason: "锁文件中缺少该插件记录，已隔离".to_string(),
                });
                continue;
            };
            if lock_entry.content_sha256 != sel.content_sha256 || lock_entry.version != sel.version
            {
                suspended.push(SuspendedPackage {
                    plugin_id: plugin_id.clone(),
                    version: sel.version.clone(),
                    content_sha256: sel.content_sha256.clone(),
                    source_label,
                    reason: "工作区选中摘要与锁记录不一致，已隔离".to_string(),
                });
                continue;
            }
            let obj_dir = self.object_dir(&sel.content_sha256);
            match verify_installed_object(&obj_dir, plugin_id, &sel.version, &sel.content_sha256) {
                Ok(pkg) => verified.push(pkg),
                Err(err) => suspended.push(SuspendedPackage {
                    plugin_id: plugin_id.clone(),
                    version: sel.version.clone(),
                    content_sha256: sel.content_sha256.clone(),
                    source_label,
                    reason: err.message,
                }),
            }
        }

        Ok(WorkspaceRecovery {
            verified,
            suspended,
        })
    }

    /// 仅在核对 `plugins.lock.json` 与全部工作区 `enabled.json` 后回收未被引用的对象目录。
    pub fn prune_unreferenced_objects(&self) -> Result<usize, PluginError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PluginError::new("LOCK_POISONED", "存储写锁异常"))?;
        let lock = self.read_lock()?;

        let mut referenced = BTreeSet::new();
        for entry in lock.plugins.values() {
            referenced.insert(entry.content_sha256.clone());
        }

        let ws_root = self.home.join(PLUGINS_SUBDIR).join(WORKSPACES_SUBDIR);
        if ws_root.is_dir()
            && let Ok(entries) = fs::read_dir(&ws_root)
        {
            for entry in entries.flatten() {
                let enabled_path = entry.path().join(ENABLED_FILENAME);
                if enabled_path.is_file()
                    && let Ok(bytes) = fs::read(&enabled_path)
                    && let Ok(rec) = serde_json::from_slice::<WorkspaceEnabledRecord>(&bytes)
                {
                    for sel in rec.enabled.values() {
                        referenced.insert(sel.content_sha256.clone());
                    }
                }
            }
        }

        let mut removed = 0usize;
        if let Ok(entries) = fs::read_dir(self.objects_dir()) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !referenced.contains(&name) && remove_dir_force(&entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// 统计 `plugins/objects/` 下完整的不可变对象目录数量（不含 `.tmp.`）。
    pub fn object_copy_count(&self) -> usize {
        let Ok(entries) = fs::read_dir(self.objects_dir()) else {
            return 0;
        };
        entries
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                e.path().is_dir() && !name.contains(".tmp.")
            })
            .count()
    }
}

pub(crate) fn verify_installed_object(
    obj_dir: &Path,
    expected_id: &str,
    expected_version: &str,
    expected_sha256: &str,
) -> Result<VerifiedPackage, PluginError> {
    if !obj_dir.is_dir() {
        return Err(PluginError::new(
            "OBJECT_MISSING",
            format!("安装副本 `{expected_sha256}` 缺失，禁止从源目录自动恢复"),
        ));
    }
    let canonical = format!("installed:{expected_id}:{expected_sha256}");
    let mut policy = VerifyPolicy::third_party(&canonical);
    policy.confirmed_source = Some(canonical);
    policy.confirmed_digest = Some(expected_sha256.to_string());
    policy.expected_digest = Some(expected_sha256.to_string());
    let pkg = verify_package(obj_dir, &policy)?;
    if pkg.package.package_ref.content_sha256 != expected_sha256 {
        return Err(PluginError::new(
            "OBJECT_TAMPERED",
            format!(
                "安装副本摘要被篡改（期望 {expected_sha256}，实际 {}）",
                pkg.package.package_ref.content_sha256
            ),
        ));
    }
    if pkg.package.manifest.id != expected_id || pkg.package.manifest.version != expected_version {
        return Err(PluginError::new(
            "OBJECT_MISMATCH",
            "安装副本清单身份与锁定记录不一致",
        ));
    }
    Ok(pkg)
}

pub(crate) fn format_source_label(kind: &str, path: Option<&str>) -> String {
    match kind {
        "local_copy" => {
            if let Some(p) = path
                && let Some(name) = Path::new(p).file_name().and_then(|s| s.to_str())
            {
                return format!("本地导入 ({name})");
            }
            "本地导入".to_string()
        }
        other => other.to_string(),
    }
}

/// 同目录临时文件 + `sync_all` + 原子替换写入。
pub(crate) fn atomic_write_file(dest: &Path, bytes: &[u8]) -> Result<(), PluginError> {
    let parent = dest
        .parent()
        .ok_or_else(|| PluginError::new("IO_ERROR", "目标文件路径缺少父目录"))?;
    fs::create_dir_all(parent)
        .map_err(|e| PluginError::new("IO_ERROR", format!("创建目录失败: {e}")))?;

    let file_name = dest.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", random_hex_8()));
    let mut f = File::create(&tmp_path)
        .map_err(|e| PluginError::new("IO_ERROR", format!("创建临时文件失败: {e}")))?;
    f.write_all(bytes)
        .map_err(|e| PluginError::new("IO_ERROR", format!("写入临时文件失败: {e}")))?;
    f.sync_all()
        .map_err(|e| PluginError::new("IO_ERROR", format!("同步临时文件失败: {e}")))?;
    drop(f);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    fs::rename(&tmp_path, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        PluginError::new("IO_ERROR", format!("原子替换文件失败: {e}"))
    })?;
    Ok(())
}

fn copy_dir_readonly(src: &Path, dst: &Path) -> Result<(), PluginError> {
    fs::create_dir_all(dst)
        .map_err(|e| PluginError::new("IO_ERROR", format!("创建对象目录失败: {e}")))?;
    let mut entries: Vec<_> = fs::read_dir(src)
        .map_err(|e| PluginError::new("IO_ERROR", format!("读取暂存目录失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| PluginError::new("IO_ERROR", format!("枚举暂存目录失败: {e}")))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("读取暂存元数据失败: {e}")))?;
        if meta.file_type().is_symlink() {
            return Err(PluginError::new(
                "SYMLINK_FORBIDDEN",
                "暂存目录包含符号链接",
            ));
        }
        if meta.is_dir() {
            copy_dir_readonly(&src_path, &dst_path)?;
        } else if meta.is_file() {
            let bytes = fs::read(&src_path)
                .map_err(|e| PluginError::new("IO_ERROR", format!("读取暂存文件失败: {e}")))?;
            let mut f = File::create(&dst_path)
                .map_err(|e| PluginError::new("IO_ERROR", format!("写入对象文件失败: {e}")))?;
            f.write_all(&bytes)
                .map_err(|e| PluginError::new("IO_ERROR", format!("写入对象字节失败: {e}")))?;
            f.sync_all()
                .map_err(|e| PluginError::new("IO_ERROR", format!("同步对象文件失败: {e}")))?;
            drop(f);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode();
                let ro_mode = if (mode & 0o111) != 0 { 0o500 } else { 0o400 };
                let _ = fs::set_permissions(&dst_path, fs::Permissions::from_mode(ro_mode));
            }
            #[cfg(not(unix))]
            {
                if let Ok(mut perms) = fs::metadata(&dst_path).map(|m| m.permissions()) {
                    perms.set_readonly(true);
                    let _ = fs::set_permissions(&dst_path, perms);
                }
            }
        }
    }
    Ok(())
}

fn cleanup_leftover_temps(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".tmp.") {
            let _ = remove_dir_force(&entry.path());
        }
    }
}

pub(crate) fn remove_dir_force(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if path.is_file() {
        make_writable(path);
        return fs::remove_file(path);
    }
    make_writable(path);
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let _ = remove_dir_force(&entry.path());
        }
    }
    fs::remove_dir(path)
}

pub(crate) fn make_writable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mode = meta.permissions().mode();
            let next = if meta.is_dir() {
                mode | 0o700
            } else {
                mode | 0o600
            };
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(next));
        }
    }
    #[cfg(not(unix))]
    {
        if let Ok(mut perms) = fs::metadata(path).map(|m| m.permissions()) {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

pub(crate) fn random_hex_8() -> String {
    let mut raw = [0u8; 8];
    let _ = getrandom::fill(&mut raw);
    let mut out = String::with_capacity(16);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use harnix_protocol::{PluginApplyReq, PluginPackageIdentityProto};

    use super::*;
    use crate::plugins::{PluginHost, RequestContext};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!(
                "harnix-plugin-store-{tag}-{}-{nanos}",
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
            let _ = remove_dir_force(&self.0);
        }
    }

    fn review_fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/acme.review")
    }

    fn copy_tree(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let s = entry.path();
            let d = dst.join(entry.file_name());
            if s.is_dir() {
                copy_tree(&s, &d);
            } else {
                fs::copy(&s, &d).unwrap();
            }
        }
    }

    fn ctx(ws: &Path, client_id: u64, rev: u64, ctrl_gen: u64) -> RequestContext {
        RequestContext {
            user_id: "alice".into(),
            client_id,
            workspace_root: ws.canonicalize().unwrap(),
            catalog_revision: rev,
            control_generation: ctrl_gen,
        }
    }

    fn git_status(ws: &Path) -> String {
        let out = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(ws)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_git_repo(ws: &Path) {
        fs::write(ws.join("README.md"), "hello\n").unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(ws)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["config", "user.email", "test@example.com"])
                .current_dir(ws)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["config", "user.name", "Tester"])
                .current_dir(ws)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["add", "."])
                .current_dir(ws)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-q", "-m", "init"])
                .current_dir(ws)
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn installed_not_enabled() {
        let tmp = TempDir::new("installed-not-enabled");
        let home = tmp.path().join("home");
        let ws_a = tmp.path().join("ws-a");
        let ws_b = tmp.path().join("ws-b");
        let pkg_src = tmp.path().join("pkg-review");
        fs::create_dir_all(&ws_a).unwrap();
        fs::create_dir_all(&ws_b).unwrap();
        init_git_repo(&ws_a);
        copy_tree(&review_fixture_dir(), &pkg_src);
        let git_before = git_status(&ws_a);

        let host = PluginHost::open(&home).unwrap();
        let a = ws_a.canonicalize().unwrap();
        let b = ws_b.canonicalize().unwrap();
        let old_revision = host.snapshot(&a).revision;

        let c_a = ctx(&a, 1, old_revision, 0);
        let preview = host.preview(&c_a, &pkg_src).unwrap();

        // 在写入工作区启用记录前注入故障：安装落盘成功，但工作区启用失败
        host.store().set_fault(Some(FaultPoint::BeforeEnabledWrite));
        let reply = host
            .apply(
                &c_a,
                &PluginApplyReq {
                    workspace_root: a.display().to_string(),
                    action: "install_enable".into(),
                    ticket: preview.ticket.clone(),
                    package: None,
                    expected_revision: Some(old_revision),
                    request_id: "req-1".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap();

        assert!(reply.installed && !reply.enabled);
        assert_eq!(host.snapshot(&a).revision, old_revision);
        assert!(host.snapshot(&a).enabled_ids().is_empty());

        // 重启后无需重新导入，可直接按已安装身份重试启用
        let reopened_mid = PluginHost::open(&home).unwrap();
        assert!(reopened_mid.snapshot(&a).enabled_ids().is_empty());
        let enable_resp = reopened_mid
            .apply(
                &ctx(&a, 2, reopened_mid.snapshot(&a).revision, 0),
                &PluginApplyReq {
                    workspace_root: a.display().to_string(),
                    action: "enable".into(),
                    ticket: String::new(),
                    package: Some(PluginPackageIdentityProto {
                        plugin_id: preview.id.clone(),
                        source: preview.source.clone(),
                        version: preview.version.clone(),
                        content_sha256: preview.digest.clone(),
                    }),
                    expected_revision: Some(0),
                    request_id: "req-2".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap();
        assert!(enable_resp.installed && enable_resp.enabled);

        // 再次重启，确认 A 启用、B 不继承启用、磁盘仅一份副本、工作区 Git 干净
        let reopened = PluginHost::open(&home).unwrap();
        assert_eq!(reopened.snapshot(&a).enabled_ids(), ["acme.review"]);
        assert!(reopened.snapshot(&b).enabled_ids().is_empty());
        let copies_on_disk = reopened.store().object_copy_count();
        assert_eq!(copies_on_disk, 1);
        let git_after = git_status(&ws_a);
        assert_eq!(git_after, git_before);

        // 源目录被修改后，不影响对象副本和工作区恢复
        fs::write(pkg_src.join("commands/check.md"), "MUTATED_SOURCE").unwrap();
        let after_source_edit = PluginHost::open(&home).unwrap();
        assert_eq!(
            after_source_edit.snapshot(&a).enabled_ids(),
            ["acme.review"]
        );
        let snap = after_source_edit.snapshot(&a);
        let pkg = snap.resources.get("acme.review").unwrap();
        assert_eq!(pkg.package.package_ref.content_sha256, preview.digest);
    }

    #[test]
    fn shared_copy() {
        let tmp = TempDir::new("shared-copy");
        let home = tmp.path().join("home");
        let ws_a = tmp.path().join("ws-a");
        let ws_b = tmp.path().join("ws-b");
        let pkg_v1 = tmp.path().join("pkg-v1");
        let pkg_v2 = tmp.path().join("pkg-v2");
        fs::create_dir_all(&ws_a).unwrap();
        fs::create_dir_all(&ws_b).unwrap();
        copy_tree(&review_fixture_dir(), &pkg_v1);
        copy_tree(&review_fixture_dir(), &pkg_v2);
        // 修改 v2 版本号
        let v2_manifest = fs::read_to_string(pkg_v2.join("harnix-plugin.json"))
            .unwrap()
            .replace("1.0.0", "1.1.0");
        fs::write(pkg_v2.join("harnix-plugin.json"), v2_manifest).unwrap();

        let host = PluginHost::open(&home).unwrap();
        let a = ws_a.canonicalize().unwrap();
        let b = ws_b.canonicalize().unwrap();

        // 在 A 安装并启用
        let prev_a = host.preview(&ctx(&a, 1, 0, 0), &pkg_v1).unwrap();
        let resp_a = host
            .apply(
                &ctx(&a, 1, 0, 0),
                &PluginApplyReq {
                    workspace_root: a.display().to_string(),
                    action: "install_enable".into(),
                    ticket: prev_a.ticket,
                    package: None,
                    expected_revision: Some(0),
                    request_id: "r1".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap();
        assert!(resp_a.installed && resp_a.enabled);
        assert!(host.snapshot(&b).enabled_ids().is_empty());

        // 在 B 导入完全相同的包：复用同一份磁盘副本
        let prev_b = host.preview(&ctx(&b, 2, 0, 0), &pkg_v1).unwrap();
        let resp_b = host
            .apply(
                &ctx(&b, 2, 0, 0),
                &PluginApplyReq {
                    workspace_root: b.display().to_string(),
                    action: "install_enable".into(),
                    ticket: prev_b.ticket,
                    package: None,
                    expected_revision: Some(0),
                    request_id: "r2".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap();
        assert!(resp_b.installed && resp_b.enabled);
        assert_eq!(host.store().object_copy_count(), 1);
        assert_eq!(host.snapshot(&a).enabled_ids(), ["acme.review"]);
        assert_eq!(host.snapshot(&b).enabled_ids(), ["acme.review"]);

        // 同 ID 不同版本或不同来源禁止静默替换
        let prev_v2 = host.preview(&ctx(&a, 1, 1, 0), &pkg_v2).unwrap();
        let conflict = host
            .apply(
                &ctx(&a, 1, 1, 0),
                &PluginApplyReq {
                    workspace_root: a.display().to_string(),
                    action: "install".into(),
                    ticket: prev_v2.ticket,
                    package: None,
                    expected_revision: Some(1),
                    request_id: "r3".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap_err();
        assert_eq!(conflict.code, "PACKAGE_CONFLICT");
        assert_eq!(host.store().object_copy_count(), 1);
    }

    #[test]
    fn recover_at_each_boundary() {
        let boundaries = [
            FaultPoint::BeforeObjectCopy,
            FaultPoint::AfterObjectCopy,
            FaultPoint::BeforeLockWrite,
            FaultPoint::AfterLockWrite,
            FaultPoint::BeforeEnabledWrite,
            FaultPoint::AfterEnabledWrite,
            FaultPoint::BeforeBroadcast,
        ];

        for (idx, point) in boundaries.into_iter().enumerate() {
            let tmp = TempDir::new(&format!("boundary-{idx}"));
            let home = tmp.path().join("home");
            let ws = tmp.path().join("ws");
            let pkg = tmp.path().join("pkg");
            fs::create_dir_all(&ws).unwrap();
            copy_tree(&review_fixture_dir(), &pkg);
            let canon = ws.canonicalize().unwrap();

            let host = PluginHost::open(&home).unwrap();
            let preview = host.preview(&ctx(&canon, 1, 0, 0), &pkg).unwrap();
            host.store().set_fault(Some(point));

            let res = host.apply(
                &ctx(&canon, 1, 0, 0),
                &PluginApplyReq {
                    workspace_root: canon.display().to_string(),
                    action: "install_enable".into(),
                    ticket: preview.ticket,
                    package: None,
                    expected_revision: Some(0),
                    request_id: format!("req-{idx}"),
                    local_proof: String::new(),
                },
            );

            let reopened = PluginHost::open(&home).unwrap();
            match point {
                FaultPoint::BeforeObjectCopy
                | FaultPoint::AfterObjectCopy
                | FaultPoint::BeforeLockWrite => {
                    assert!(res.is_err(), "{point:?} should error");
                    // 未写入锁文件前，重启绝不加载无引用副本
                    assert!(reopened.snapshot(&canon).enabled_ids().is_empty());
                    assert!(reopened.store().read_lock().unwrap().plugins.is_empty());
                    // 无引用副本可被安全回收
                    let _ = reopened.store().prune_unreferenced_objects().unwrap();
                    assert_eq!(reopened.store().object_copy_count(), 0);
                }
                FaultPoint::AfterLockWrite => {
                    assert!(res.is_err(), "{point:?} should error");
                    // 锁已写入但尚未启用，重启后处于已安装未启用
                    assert!(
                        reopened
                            .store()
                            .read_lock()
                            .unwrap()
                            .plugins
                            .contains_key("acme.review")
                    );
                    assert!(reopened.snapshot(&canon).enabled_ids().is_empty());
                }
                FaultPoint::BeforeEnabledWrite => {
                    let reply = res.unwrap();
                    assert!(reply.installed && !reply.enabled);
                    assert!(reopened.snapshot(&canon).enabled_ids().is_empty());
                }
                FaultPoint::AfterEnabledWrite | FaultPoint::BeforeBroadcast => {
                    // 启用记录已原子落盘，重启后能完整恢复启用状态
                    assert_eq!(
                        reopened.snapshot(&canon).enabled_ids(),
                        ["acme.review"],
                        "failed at boundary {point:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn suspend_tampered() {
        let tmp = TempDir::new("suspend-tampered");
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        let pkg_review = tmp.path().join("pkg-review");
        let pkg_other = tmp.path().join("pkg-other");
        fs::create_dir_all(&ws).unwrap();
        copy_tree(&review_fixture_dir(), &pkg_review);
        copy_tree(&review_fixture_dir(), &pkg_other);
        // 构造第二个独立插件包验证隔离性
        let other_manifest = fs::read_to_string(pkg_other.join("harnix-plugin.json"))
            .unwrap()
            .replace("acme.review", "acme.helper")
            .replace("代码评审助手", "辅助工具");
        fs::write(pkg_other.join("harnix-plugin.json"), other_manifest).unwrap();

        let canon = ws.canonicalize().unwrap();
        let host = PluginHost::open(&home).unwrap();
        let prev1 = host.preview(&ctx(&canon, 1, 0, 0), &pkg_review).unwrap();
        host.apply(
            &ctx(&canon, 1, 0, 0),
            &PluginApplyReq {
                workspace_root: canon.display().to_string(),
                action: "install_enable".into(),
                ticket: prev1.ticket,
                package: None,
                expected_revision: Some(0),
                request_id: "r1".into(),
                local_proof: String::new(),
            },
        )
        .unwrap();
        let prev2 = host.preview(&ctx(&canon, 1, 1, 0), &pkg_other).unwrap();
        host.apply(
            &ctx(&canon, 1, 1, 0),
            &PluginApplyReq {
                workspace_root: canon.display().to_string(),
                action: "install_enable".into(),
                ticket: prev2.ticket,
                package: None,
                expected_revision: Some(1),
                request_id: "r2".into(),
                local_proof: String::new(),
            },
        )
        .unwrap();
        assert_eq!(
            host.snapshot(&canon).enabled_ids(),
            ["acme.helper", "acme.review"]
        );

        // 篡改 acme.review 的对象副本
        let review_obj = host
            .store()
            .object_dir(&prev1.digest)
            .join("commands/check.md");
        make_writable(&review_obj);
        fs::write(&review_obj, "TAMPERED_COPY").unwrap();

        // 重启后仅 acme.review 进入 Suspended，acme.helper 保持健康，绝不从源目录恢复
        let reopened = PluginHost::open(&home).unwrap();
        let snap = reopened.snapshot(&canon);
        assert_eq!(snap.enabled_ids(), ["acme.helper"]);
        let review_status = snap
            .packages
            .iter()
            .find(|p| p.plugin_id == "acme.review")
            .unwrap();
        assert_eq!(review_status.state, "Suspended");
        assert!(!review_status.enabled);

        // 破坏 plugins.lock.json：重开后必须只读保留原字节，拒绝修改
        let lock_path = home.join(LOCK_FILE);
        let bad_lock_before = b"{not-valid-json".to_vec();
        fs::write(&lock_path, &bad_lock_before).unwrap();

        let degraded = PluginHost::open(&home).unwrap();
        assert!(degraded.store().is_lock_corrupt());
        assert!(degraded.snapshot(&canon).enabled_ids().is_empty());
        let bad_lock_after = fs::read(&lock_path).unwrap();
        assert_eq!(bad_lock_before, bad_lock_after);
    }
}
