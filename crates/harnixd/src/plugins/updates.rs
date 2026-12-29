//! 更新检查只生成候选。安装前仍要取原来源并检查实际内容。
use super::{
    PluginError, PluginHost, RequestContext,
    source::{MAX_BYTES, SourceSpec, invalid},
    store::records::storage,
};
use harnix_plugin::{
    InstallRecord, LockSource,
    registry::{IndexEntry, parse_index},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Read, time::Duration};
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateOffer {
    pub id: String,
    pub current: String,
    pub candidate: Option<InstallRecord>,
    pub status: String,
    pub index_version: Option<String>,
    pub reason: Option<String>,
    pub dependencies: BTreeMap<String, String>,
}
fn archive_base_dirs(url: &reqwest::Url) -> Vec<&str> {
    let mut dirs: Vec<&str> = url
        .path_segments()
        .map(|it| it.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    if !dirs.is_empty() {
        dirs.pop();
    }
    if let Some(last) = dirs.last() {
        let stripped = last.strip_prefix('v').unwrap_or(last);
        if semver::Version::parse(stripped).is_ok() {
            dirs.pop();
        }
    }
    dirs
}
fn same_registry_download(old_path: Option<&str>, new_path: Option<&str>) -> bool {
    if old_path == new_path {
        return true;
    }
    let (Some(a), Some(b)) = (old_path, new_path) else {
        return false;
    };
    let is_archive = |s: &str| s.ends_with(".hpx") || s.ends_with(".tar.gz");
    if !is_archive(a) || !is_archive(b) {
        return false;
    }
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(ua), Ok(ub)) => {
            ua.scheme() == ub.scheme()
                && ua.host_str() == ub.host_str()
                && ua.port_or_known_default() == ub.port_or_known_default()
                && archive_base_dirs(&ua) == archive_base_dirs(&ub)
        }
        _ => false,
    }
}
pub fn compare_update(old: &InstallRecord, new: &InstallRecord) -> &'static str {
    let path_same = if old.source.kind == "registry" {
        same_registry_download(old.source.path.as_deref(), new.source.path.as_deref())
    } else {
        old.source.path == new.source.path
    };
    if old.source.kind != new.source.kind
        || old.source.url != new.source.url
        || !path_same
        || old.source.git_ref != new.source.git_ref
        || old.owner_id != new.owner_id
        || old.repository_id != new.repository_id
        || old.package.id != new.package.id
        || old.subdir != new.subdir
    {
        return "source_changed";
    }
    if old.package.content_sha256 == new.package.content_sha256
        && (old.signature == new.signature || new.signature_status == "unverified")
    {
        return "unchanged";
    }
    if old.package.version == new.package.version
        || new.signature_status != "unverified" && old.signature_status != new.signature_status
        || old.source.kind == "git"
            && old.source.git_ref.as_deref().is_some_and(|r| {
                r.starts_with("refs/tags/")
                    || r.starts_with('v') && semver::Version::parse(&r[1..]).is_ok()
            })
    {
        return "review";
    }
    if semver::Version::parse(&new.package.version).ok()
        <= semver::Version::parse(&old.package.version).ok()
    {
        return "review";
    }
    "available"
}
#[derive(Debug, Clone)]
pub struct OfferedRecord {
    pub record: InstallRecord,
    pub index_version: Option<String>,
    pub status: String,
    pub reason: Option<String>,
}
pub fn check_grouped(
    installed: &[InstallRecord],
    mut fetch: impl FnMut(&LockSource) -> Result<Vec<OfferedRecord>, PluginError>,
) -> Vec<UpdateOffer> {
    let mut groups = BTreeMap::new();
    installed
        .iter()
        .map(|r| {
            let mut offer = UpdateOffer {
                id: r.package.id.clone(),
                current: r.key(),
                candidate: None,
                status: "manual".into(),
                index_version: None,
                reason: None,
                dependencies: r.dependencies.clone(),
            };
            if !matches!(r.source.kind.as_str(), "git" | "registry") {
                return offer;
            }
            if r.source.kind == "git"
                && r.source.git_ref.as_deref().is_some_and(|r| {
                    matches!(r.len(), 40 | 64) && r.bytes().all(|b| b.is_ascii_hexdigit())
                })
            {
                offer.status = "pinned".into();
                return offer;
            }
            let key = (
                r.source.kind.clone(),
                r.source.url.clone(),
                r.source.git_ref.clone(),
            );
            let result = groups.entry(key).or_insert_with(|| fetch(&r.source));
            match result {
                Err(e) => {
                    offer.status = "failed".into();
                    offer.reason = Some(e.message.clone())
                }
                Ok(list) => {
                    let latest = list
                        .iter()
                        .filter(|v| {
                            v.record.package.id == r.package.id
                                && (r.source.kind == "registry" || v.record.subdir == r.subdir)
                        })
                        .max_by_key(|v| semver::Version::parse(&v.record.package.version).ok());
                    if let Some(item) = latest {
                        let verdict = compare_update(r, &item.record);
                        offer.status = if verdict == "source_changed" || item.status == "active" {
                            verdict.into()
                        } else {
                            item.status.clone()
                        };
                        offer.reason = item.reason.clone();
                        offer.index_version = item.index_version.clone();
                        offer.candidate = Some(item.record.clone())
                    } else {
                        offer.status = "removed".into()
                    }
                }
            }
            offer
        })
        .collect()
}
fn fetch_https(url: &str, max: u64) -> Result<Vec<u8>, PluginError> {
    let u = url::Url::parse(url).map_err(|_| invalid())?;
    if u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || u.query().is_some()
    {
        return Err(invalid());
    }
    let mut data = Vec::new();
    let response = reqwest::blocking::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .and_then(|c| c.get(u).send())
        .map_err(|_| PluginError::new("INDEX_OFFLINE", "无法读取指定的 HTTPS 来源"))?;
    if !response.status().is_success() {
        return Err(PluginError::new("INDEX_OFFLINE", "来源没有返回预期内容"));
    }
    response
        .take(max + 1)
        .read_to_end(&mut data)
        .map_err(storage)?;
    if data.len() as u64 > max {
        return Err(invalid());
    }
    Ok(data)
}
fn registry_source(url: &str, entry: &IndexEntry) -> LockSource {
    LockSource {
        kind: "registry".into(),
        url: Some(url.into()),
        git_ref: None,
        commit: entry.commit.clone(),
        path: Some(entry.url.clone()),
    }
}
fn read_index(url: &str) -> Result<(String, Vec<IndexEntry>), PluginError> {
    let bytes = fetch_https(url, 1024 * 1024)?;
    let version = super::journal::sha256_hex(&bytes);
    let entries =
        parse_index(&bytes).map_err(|e| PluginError::new("INVALID_INDEX", e.to_string()))?;
    Ok((version, entries))
}
impl PluginHost {
    pub fn check_updates(
        &self,
        ctx: &RequestContext,
        ids: &[String],
    ) -> Result<Vec<UpdateOffer>, PluginError> {
        let batch = self.store.batch(&ctx.workspace_root)?;
        let ledger = self.store.read_ledger()?;
        let installed = batch
            .selected
            .iter()
            .filter(|(id, _)| ids.is_empty() || ids.contains(id))
            .map(|(_, key)| ledger.records.get(key).cloned().ok_or_else(invalid))
            .collect::<Result<Vec<_>, _>>()?;
        let offers = check_grouped(&installed, |source| self.fetch_offers(&ctx.user_id, source));
        let current = self.store.batch(&ctx.workspace_root)?;
        Ok(offers
            .into_iter()
            .filter(|o| current.selected.get(&o.id) == Some(&o.current))
            .collect())
    }
    pub fn offer_current(
        &self,
        ctx: &RequestContext,
        offer: &UpdateOffer,
    ) -> Result<bool, PluginError> {
        Ok(self
            .store
            .batch(&ctx.workspace_root)?
            .selected
            .get(&offer.id)
            == Some(&offer.current))
    }
    fn fetch_offers(
        &self,
        user: &str,
        source: &LockSource,
    ) -> Result<Vec<OfferedRecord>, PluginError> {
        let url = source.url.as_deref().ok_or_else(invalid)?;
        if source.kind == "registry" {
            let (version, entries) = read_index(url)?;
            return Ok(entries
                .into_iter()
                .map(|e| {
                    let source = registry_source(url, &e);
                    let package = harnix_plugin::PackageRef {
                        id: e.id,
                        version: e.version,
                        content_sha256: e.content_sha256,
                        source: url.into(),
                    };
                    let record = InstallRecord {
                        package,
                        source,
                        subdir: (!e.subdir.is_empty()).then_some(e.subdir),
                        owner_id: e.owner_id,
                        repository_id: e.repository_id,
                        signature_status: "unverified".into(),
                        signature: None,
                        dependencies: BTreeMap::new(),
                        installed_ms: 0,
                    };
                    OfferedRecord {
                        record,
                        index_version: Some(version.clone()),
                        status: e.status,
                        reason: e.reason,
                    }
                })
                .collect());
        }
        let spec = SourceSpec::Git {
            url: url.into(),
            reference: source.git_ref.clone().ok_or_else(invalid)?,
        };
        let candidates = self.importer.discover(&spec)?;
        let mut offers = Vec::new();
        for c in candidates {
            if c.summary.is_err() {
                continue;
            }
            let identity = serde_json::to_vec(&(user, url, &source.git_ref, &c.subdir))
                .map_err(|_| invalid())?;
            let file = self
                .store
                .home()
                .join("plugins/checks")
                .join(super::journal::sha256_hex(&identity));
            let cache = std::fs::read(&file)
                .ok()
                .and_then(|b| serde_json::from_slice::<TreeCache>(&b).ok());
            let r = if let Some(mut cached) = cache
                && cached.tree == c.tree
                && cached.tree.is_some()
                && cached.manifest == c.manifest_object
            {
                cached.record.source.clone_from(&c.source);
                cached.record.package.source =
                    serde_json::to_string(&(&c.source, &c.subdir)).map_err(|_| invalid())?;
                cached.record
            } else {
                let staged = self.importer.stage_candidate(
                    &c,
                    &self
                        .store
                        .policy
                        .verification(&c.summary.as_ref().map_err(Clone::clone)?.0, ""),
                )?;
                staged.install_record()?
            };
            let entry = TreeCache {
                record: r.clone(),
                tree: c.tree,
                manifest: c.manifest_object,
            };
            if let Ok(bytes) = serde_json::to_vec(&entry) {
                let _ = super::store::atomic_write_file(&file, &bytes);
            }
            offers.push(OfferedRecord {
                record: r,
                index_version: None,
                status: "active".into(),
                reason: None,
            });
        }
        Ok(offers)
    }
}
#[derive(Serialize, Deserialize)]
struct TreeCache {
    record: InstallRecord,
    tree: Option<String>,
    manifest: Option<String>,
}
impl PluginHost {
    pub fn registry_entries(&self, url: &str) -> Result<(String, Vec<IndexEntry>), PluginError> {
        read_index(url)
    }
    pub fn stage_index(
        &self,
        url: &str,
        id: &str,
        version: &str,
        index_version: &str,
    ) -> Result<super::import::StagedPackage, PluginError> {
        let (hash, entries) = read_index(url)?;
        if hash != index_version {
            return Err(super::batch::stale());
        }
        let e = entries
            .into_iter()
            .find(|e| e.id == id && e.version == version && e.status != "removed")
            .ok_or_else(invalid)?;
        let spec = if let Some(commit) = &e.commit {
            SourceSpec::Git {
                url: e.url.clone(),
                reference: commit.clone(),
            }
        } else {
            let data = fetch_https(&e.url, MAX_BYTES)?;
            let file = tempfile::Builder::new()
                .suffix(".hpx")
                .tempfile_in(self.store.staging_dir())
                .map_err(storage)?;
            std::fs::write(file.path(), data).map_err(storage)?;
            return self.stage_index_files(
                url,
                &hash,
                &e,
                &SourceSpec::Archive(file.path().into()),
            );
        };
        self.stage_index_files(url, &hash, &e, &spec)
    }
    fn stage_index_files(
        &self,
        url: &str,
        hash: &str,
        e: &IndexEntry,
        spec: &SourceSpec,
    ) -> Result<super::import::StagedPackage, PluginError> {
        let mut c = self
            .importer
            .discover(spec)?
            .into_iter()
            .find(|c| c.subdir == e.subdir)
            .ok_or_else(invalid)?;
        if c.source.commit != e.commit {
            return Err(invalid());
        }
        c.source = registry_source(url, e);
        let mut policy = self.store.policy.verification(&e.id, "");
        policy.expected_digest = Some(e.content_sha256.clone());
        let mut staged = self.importer.stage_candidate(&c, &policy)?;
        if staged.verified.package.manifest.id != e.id
            || staged.verified.package.manifest.version != e.version
        {
            return Err(invalid());
        }
        staged.index = Some((hash.into(), e.status.clone(), e.reason.clone()));
        staged.owner_id.clone_from(&e.owner_id);
        staged.repository_id.clone_from(&e.repository_id);
        Ok(staged)
    }
}

impl PluginHost {
    /// 确认前重新取包，只接受检查时展示过的记录和来源。
    pub fn restage_offer(
        &self,
        ctx: &RequestContext,
        offer: &UpdateOffer,
    ) -> Result<super::import::StagedPackage, PluginError> {
        if !self.offer_current(ctx, offer)?
            || !matches!(
                offer.status.as_str(),
                "available" | "warning" | "deprecated"
            )
        {
            return Err(super::batch::stale());
        }
        let expected = offer.candidate.as_ref().ok_or_else(invalid)?;
        let url = expected.source.url.as_deref().ok_or_else(invalid)?;
        let staged = match expected.source.kind.as_str() {
            "registry" => self.stage_index(
                url,
                &offer.id,
                &expected.package.version,
                offer.index_version.as_deref().ok_or_else(invalid)?,
            )?,
            "git" => {
                let spec = SourceSpec::Git {
                    url: url.into(),
                    reference: expected.source.git_ref.clone().ok_or_else(invalid)?,
                };
                let c = self
                    .importer
                    .discover(&spec)?
                    .into_iter()
                    .find(|c| {
                        c.source == expected.source
                            && c.subdir == expected.subdir.as_deref().unwrap_or("")
                    })
                    .ok_or_else(super::batch::stale)?;
                self.importer.stage_candidate(
                    &c,
                    &self
                        .store
                        .policy
                        .verification(&c.summary.as_ref().map_err(Clone::clone)?.0, ""),
                )?
            }
            _ => return Err(invalid()),
        };
        let actual = staged.install_record()?;
        if actual.package.id != offer.id
            || actual.package.version != expected.package.version
            || actual.package.content_sha256 != expected.package.content_sha256
            || actual.source != expected.source
            || actual.subdir != expected.subdir
            || actual.owner_id != expected.owner_id
            || actual.repository_id != expected.repository_id
        {
            return Err(super::batch::stale());
        }
        Ok(staged)
    }
}
