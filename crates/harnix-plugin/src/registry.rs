//! 只读静态索引，条目不能改变宿主的密钥或撤销策略。
use crate::manifest::{
    Diagnostic, check_json_duplicate_keys, is_valid_plugin_id, normalize_rel_path,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema_version: u32,
    entries: Vec<IndexEntry>,
}
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IndexEntry {
    pub id: String,
    pub version: String,
    pub url: String,
    #[serde(default)]
    pub subdir: String,
    pub content_sha256: String,
    pub status: String,
    pub commit: Option<String>,
    pub signature: Option<String>,
    pub owner_id: Option<String>,
    pub repository_id: Option<String>,
    pub replacement: Option<String>,
    pub reason: Option<String>,
}
fn bad() -> Diagnostic {
    Diagnostic::new(
        "index.json",
        "entries",
        "INVALID_INDEX",
        "索引含无效或重复的条目",
    )
}
pub fn parse_index(bytes: &[u8]) -> Result<Vec<IndexEntry>, Diagnostic> {
    if bytes.len() > 1024 * 1024 {
        return Err(bad());
    }
    check_json_duplicate_keys(bytes, "index.json").map_err(|mut ds| ds.remove(0))?;
    let index: Index = serde_json::from_slice(bytes).map_err(|_| bad())?;
    if index.schema_version != 1 || index.entries.len() > 8192 {
        return Err(bad());
    }
    let mut seen = BTreeSet::new();
    for e in &index.entries {
        let u = url::Url::parse(&e.url).map_err(|_| bad())?;
        let hex = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        if !is_valid_plugin_id(&e.id)
            || semver::Version::parse(&e.version).is_err()
            || !seen.insert((&e.id, &e.version))
            || u.scheme() != "https"
            || !u.username().is_empty()
            || u.password().is_some()
            || u.query().is_some()
            || u.fragment().is_some()
            || u.as_str() != e.url
            || !e.subdir.is_empty()
                && (normalize_rel_path(&e.subdir).as_deref() != Some(&e.subdir)
                    || e.subdir.contains(':'))
            || e.content_sha256.len() != 64
            || !hex(&e.content_sha256)
            || !matches!(
                e.status.as_str(),
                "active" | "deprecated" | "warning" | "removed"
            )
            || e.replacement
                .as_deref()
                .is_some_and(|id| !is_valid_plugin_id(id))
            || match &e.commit {
                Some(c) => !matches!(c.len(), 40 | 64) || !hex(c),
                None => !e.url.ends_with(".hpx") && !e.url.ends_with(".tar.gz"),
            }
        {
            return Err(bad());
        }
    }
    Ok(index.entries)
}
