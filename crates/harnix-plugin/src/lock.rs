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
