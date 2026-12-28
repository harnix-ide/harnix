//! 用户级 `plugins.lock.json` 编解码与结构校验。

use std::collections::BTreeMap;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::manifest::{Diagnostic, check_json_duplicate_keys, is_valid_plugin_id};

pub const LOCK_FILE: &str = "plugins.lock.json";
pub const LOCK_SCHEMA_VERSION: u32 = 1;

/// 插件安装来源记录（Git / 本地复制 / 离线包 / 静态索引 / 开发链接）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockSource {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// 单个已安装插件包的锁定记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockEntry {
    pub version: String,
    pub source: LockSource,
    pub content_sha256: String,
    pub signature_status: String,
    pub installed_ms: u64,
}

/// 用户级插件锁文件结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginLock {
    pub schema_version: u32,
    pub plugins: BTreeMap<String, LockEntry>,
}

impl Default for PluginLock {
    fn default() -> Self {
        Self {
            schema_version: LOCK_SCHEMA_VERSION,
            plugins: BTreeMap::new(),
        }
    }
}

/// 解码并校验 `plugins.lock.json`，损坏、重复键或未知版本均报错。
pub fn decode_lock(bytes: &[u8]) -> Result<PluginLock, Diagnostic> {
    if let Err(mut diags) = check_json_duplicate_keys(bytes, LOCK_FILE) {
        return Err(diags.remove(0));
    }
    let lock: PluginLock = serde_json::from_slice(bytes).map_err(|err| {
        Diagnostic::new(
            LOCK_FILE,
            "<root>",
            "INVALID_LOCK_JSON",
            format!("锁文件解析失败: {err}"),
        )
    })?;
    validate_lock(&lock)?;
    Ok(lock)
}

/// 将已校验的 `PluginLock` 序列化为稳定缩进 JSON 字节。
pub fn encode_lock(lock: &PluginLock) -> Result<Vec<u8>, Diagnostic> {
    validate_lock(lock)?;
    serde_json::to_vec_pretty(lock).map_err(|err| {
        Diagnostic::new(
            LOCK_FILE,
            "<root>",
            "ENCODE_LOCK_FAILED",
            format!("锁文件编码失败: {err}"),
        )
    })
}

fn validate_lock(lock: &PluginLock) -> Result<(), Diagnostic> {
    if lock.schema_version != LOCK_SCHEMA_VERSION {
        return Err(Diagnostic::new(
            LOCK_FILE,
            "schema_version",
            "UNSUPPORTED_LOCK_VERSION",
            format!(
                "不支持的锁文件版本 {}（仅支持 {LOCK_SCHEMA_VERSION}）",
                lock.schema_version
            ),
        ));
    }
    for (id, entry) in &lock.plugins {
        if !is_valid_plugin_id(id) {
            return Err(Diagnostic::new(
                LOCK_FILE,
                format!("plugins.{id}"),
                "INVALID_PLUGIN_ID",
                format!("锁记录包含非法插件 ID `{id}`"),
            ));
        }
        if Version::parse(entry.version.trim()).is_err() {
            return Err(Diagnostic::new(
                LOCK_FILE,
                format!("plugins.{id}.version"),
                "INVALID_SEMVER",
                format!("锁记录版本 `{}` 非法", entry.version),
            ));
        }
        if entry.source.kind.trim().is_empty() {
            return Err(Diagnostic::new(
                LOCK_FILE,
                format!("plugins.{id}.source.kind"),
                "EMPTY_FIELD",
                "锁记录来源类型不能为空",
            ));
        }
        if !is_hex_sha256(&entry.content_sha256) {
            return Err(Diagnostic::new(
                LOCK_FILE,
                format!("plugins.{id}.content_sha256"),
                "INVALID_DIGEST",
                format!(
                    "锁记录摘要 `{}` 不是合法的 64 位十六进制 SHA-256",
                    entry.content_sha256
                ),
            ));
        }
        if entry.signature_status.trim().is_empty() {
            return Err(Diagnostic::new(
                LOCK_FILE,
                format!("plugins.{id}.signature_status"),
                "EMPTY_FIELD",
                "锁记录签名状态不能为空",
            ));
        }
    }
    Ok(())
}

pub(crate) fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub const LEDGER_SCHEMA_VERSION: u32 = 2;

/// 来源、依赖和签名随安装记录保存，相同的文件可以独立授权。
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InstallRecord {
    pub package: crate::PackageRef,
    pub source: LockSource,
    pub subdir: Option<String>,
    pub owner_id: Option<String>,
    pub repository_id: Option<String>,
    pub signature_status: String,
    pub signature: Option<Vec<u8>>,
    pub dependencies: BTreeMap<String, String>,
    pub installed_ms: u64,
}

impl InstallRecord {
    pub fn key(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut copy = self.clone();
        copy.installed_ms = 0;
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&copy).expect("安装记录只含可序列化字段"))
        )
    }
    pub fn legacy(&self) -> LockEntry {
        LockEntry {
            version: self.package.version.clone(),
            source: self.source.clone(),
            content_sha256: self.package.content_sha256.clone(),
            signature_status: self.signature_status.clone(),
            installed_ms: self.installed_ms,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InstallLedger {
    pub schema_version: u32,
    pub revision: u64,
    pub records: BTreeMap<String, InstallRecord>,
}
impl Default for InstallLedger {
    fn default() -> Self {
        Self {
            schema_version: LEDGER_SCHEMA_VERSION,
            revision: 0,
            records: BTreeMap::new(),
        }
    }
}
fn malformed(field: &str) -> Diagnostic {
    Diagnostic::new(
        LOCK_FILE,
        field,
        "INVALID_LEDGER",
        "安装记录无效，已停止写入",
    )
}
impl InstallLedger {
    fn validate(&self) -> Result<(), Diagnostic> {
        if self.schema_version != LEDGER_SCHEMA_VERSION {
            return Err(malformed("schema_version"));
        }
        for (key, r) in &self.records {
            let p = &r.package;
            if r.key() != *key
                || !is_valid_plugin_id(&p.id)
                || Version::parse(&p.version).is_err()
                || p.source.is_empty()
                || r.source.kind.is_empty()
                || !is_hex_sha256(&p.content_sha256)
                || r.signature_status.is_empty()
                || r.dependencies.iter().any(|(id, target)| {
                    self.records
                        .get(target)
                        .is_none_or(|dep| dep.package.id != *id || id == &p.id)
                })
            {
                return Err(malformed(key));
            }
        }
        Ok(())
    }
}
pub fn decode_ledger(bytes: &[u8]) -> Result<InstallLedger, Diagnostic> {
    if let Err(mut diags) = check_json_duplicate_keys(bytes, LOCK_FILE) {
        return Err(diags.remove(0));
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| malformed("<root>"))?;
    if value["schema_version"] == LOCK_SCHEMA_VERSION {
        let mut ledger = InstallLedger::default();
        for (id, e) in decode_lock(bytes)?.plugins {
            let source = &e.source;
            let canonical = format!(
                "{}:{}",
                source.kind,
                source
                    .url
                    .as_deref()
                    .or(source.path.as_deref())
                    .ok_or_else(|| malformed("source"))?
            );
            let r = InstallRecord {
                package: crate::PackageRef {
                    id,
                    version: e.version,
                    source: canonical,
                    content_sha256: e.content_sha256,
                },
                source: e.source,
                installed_ms: e.installed_ms,
                signature_status: e.signature_status,
                signature: None,
                dependencies: BTreeMap::new(),
                subdir: None,
                owner_id: None,
                repository_id: None,
            };
            ledger.records.insert(r.key(), r);
        }
        return Ok(ledger);
    }
    let l: InstallLedger = serde_json::from_value(value).map_err(|_| malformed("<root>"))?;
    l.validate()?;
    Ok(l)
}
pub fn encode_ledger(ledger: &InstallLedger) -> Result<Vec<u8>, Diagnostic> {
    ledger.validate()?;
    serde_json::to_vec_pretty(ledger).map_err(|_| malformed("<root>"))
}
