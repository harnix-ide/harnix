//! 先枚举来源，只给选中的包生成安装副本。
pub mod archive;
pub mod git;
use super::{
    PluginError,
    import::{ImportLimits, Importer, StagedPackage, copy_dir_safely},
    store::records::storage,
    verify::{VerifyPolicy, verify_package},
};
use harnix_plugin::{
    ALT_MANIFEST_FILE, LockSource, MANIFEST_FILE, normalize_rel_path, parse_manifest,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempDir;
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 8192;
pub const MAX_PACKAGES: usize = 64;
pub(crate) fn invalid() -> PluginError {
    PluginError::new("INVALID_SOURCE", "来源路径、类型或大小不符合要求")
}
#[derive(Clone, Debug)]
pub enum SourceSpec {
    Directory(PathBuf),
    Link(PathBuf),
    Archive(PathBuf),
    Git { url: String, reference: String },
}
#[derive(Clone, Debug)]
pub struct Candidate {
    pub tree: Option<String>,
    pub manifest_object: Option<String>,
    pub subdir: String,
    pub source: LockSource,
    pub(super) manifest_path: PathBuf,
    pub(super) manifest_field: String,
    pub summary: Result<(String, String), PluginError>,
    #[cfg_attr(unix, allow(dead_code))]
    has_executable_files: bool,
    root: PathBuf,
    _snapshot: Option<Arc<TempDir>>,
}
#[derive(Default)]
struct Budget {
    entries: usize,
    bytes: u64,
    names: BTreeMap<String, (String, bool)>,
}
impl Budget {
    fn add(&mut self, path: &str, size: u64) -> Result<(), PluginError> {
        self.entries += 1;
        self.bytes = self.bytes.checked_add(size).ok_or_else(invalid)?;
        if self.entries > MAX_ENTRIES
            || self.bytes > MAX_BYTES
            || path.len() > 4096
            || path.contains(':')
            || normalize_rel_path(path).as_deref() != Some(path)
        {
            return Err(invalid());
        }
        let mut prefix = String::new();
        for (depth, part) in path.split('/').enumerate() {
            if depth > 64 || part.ends_with([' ', '.']) || part.chars().any(char::is_control) {
                return Err(invalid());
            }
            if !prefix.is_empty() {
                prefix.push('/')
            }
            prefix.push_str(part);
            let item = self
                .names
                .entry(prefix.to_lowercase())
                .or_insert_with(|| (prefix.clone(), false));
            if item.0 != prefix || (prefix == path && item.1) {
                return Err(invalid());
            }
            if prefix == path {
                item.1 = true
            }
        }
        Ok(())
    }
}
fn write_blob(
    path: &Path,
    exec: bool,
    size: u64,
    reader: &mut dyn Read,
) -> Result<(), PluginError> {
    fs::create_dir_all(path.parent().ok_or_else(invalid)?).map_err(storage)?;
    let mut file = fs::File::create_new(path).map_err(storage)?;
    if io::copy(&mut reader.take(size + 1), &mut file).map_err(storage)? != size {
        return Err(invalid());
    }
    #[cfg(unix)]
    if exec {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o755))
            .map_err(storage)?;
    }
    #[cfg(not(unix))]
    let _ = exec;
    Ok(())
}
fn scan(root: &Path, dir: &Path, b: &mut Budget) -> Result<(), PluginError> {
    for e in fs::read_dir(dir).map_err(storage)? {
        let e = e.map_err(storage)?;
        let path = e.path();
        let meta = fs::symlink_metadata(&path).map_err(storage)?;
        if !meta.is_file() && !meta.is_dir() {
            return Err(invalid());
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|_| invalid())?
            .to_str()
            .ok_or_else(invalid)?
            .replace(std::path::MAIN_SEPARATOR, "/");
        b.add(&rel, if meta.is_file() { meta.len() } else { 0 })?;
        if meta.is_dir() {
            if !path.canonicalize().map_err(storage)?.starts_with(root) {
                return Err(invalid());
            }
            scan(root, &path, b)?
        }
    }
    Ok(())
}
fn manifest(dir: &Path) -> Option<PathBuf> {
    [MANIFEST_FILE, ALT_MANIFEST_FILE]
        .into_iter()
        .map(|f| dir.join(f))
        .find(|p| p.is_file())
}
fn summary(path: &Path, field: &mut String) -> Result<(String, String), PluginError> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(storage)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(storage)?;
    if bytes.len() > 1024 * 1024 {
        return Err(invalid());
    }
    let m = parse_manifest(&bytes).map_err(|d| {
        field.clone_from(&d[0].field);
        PluginError::new("INVALID_MANIFEST", d[0].to_string())
    })?;
    Ok((m.id, m.version))
}
impl Importer {
    pub fn discover(&self, source: &SourceSpec) -> Result<Vec<Candidate>, PluginError> {
        let mut origin = LockSource {
            kind: String::new(),
            path: None,
            url: None,
            git_ref: None,
            commit: None,
        };
        let mut temp = None;
        let mut objects = BTreeMap::new();
        let mut exec_paths = BTreeSet::new();
        let root = match source {
            SourceSpec::Directory(dir) | SourceSpec::Link(dir) => {
                if fs::symlink_metadata(dir).map_err(storage)?.is_symlink() {
                    return Err(invalid());
                }
                let path = dir.canonicalize().map_err(storage)?;
                origin.kind = if matches!(source, SourceSpec::Link(_)) {
                    "link"
                } else {
                    "local_copy"
                }
                .into();
                origin.path = Some(path.to_str().ok_or_else(invalid)?.into());
                path
            }
            _ => {
                fs::create_dir_all(&self.staging_root).map_err(storage)?;
                let dir = Arc::new(TempDir::new_in(&self.staging_root).map_err(storage)?);
                let dest = dir.path().to_owned();
                temp = Some(dir);
                match source {
                    SourceSpec::Archive(file) => {
                        if !fs::symlink_metadata(file).map_err(storage)?.is_file()
                            || !file.to_string_lossy().ends_with(".hpx")
                                && !file.to_string_lossy().ends_with(".tar.gz")
                        {
                            return Err(invalid());
                        }
                        origin.kind = "archive".into();
                        origin.path = Some(
                            file.canonicalize()
                                .map_err(storage)?
                                .to_str()
                                .ok_or_else(invalid)?
                                .into(),
                        );
                        exec_paths = archive::extract_package_with_exec(
                            &mut fs::File::open(file).map_err(storage)?,
                            &dest,
                            &self.limits,
                        )?;
                    }
                    SourceSpec::Git { url, reference } => {
                        (origin, objects) = git::snapshot(url, reference, &dest, &mut exec_paths)?;
                    }
                    _ => unreachable!(),
                }
                dest.canonicalize().map_err(storage)?
            }
        };
        scan(&root, &root, &mut Budget::default())?;
        let mut dirs = Vec::new();
        if let Some(m) = manifest(&root) {
            dirs.push((String::new(), m))
        } else {
            let plugins = if root.file_name().is_some_and(|n| n == "plugins") {
                root.clone()
            } else {
                root.join("plugins")
            };
            for e in fs::read_dir(plugins).map_err(storage)? {
                let dir = e.map_err(storage)?.path();
                if let Some(m) = manifest(&dir) {
                    let rel = dir
                        .strip_prefix(&root)
                        .map_err(|_| invalid())?
                        .to_str()
                        .ok_or_else(invalid)?
                        .replace(std::path::MAIN_SEPARATOR, "/");
                    dirs.push((rel, m));
                    if dirs.len() > MAX_PACKAGES {
                        return Err(invalid());
                    }
                }
            }
        }
        dirs.sort();
        Ok(dirs
            .into_iter()
            .map(|(subdir, m)| {
                let mut manifest_field = "package".to_owned();
                let has_executable_files = exec_paths.iter().any(|p| {
                    subdir.is_empty() || p == &subdir || p.starts_with(&format!("{subdir}/"))
                });
                Candidate {
                    summary: summary(&m, &mut manifest_field),
                    manifest_field,
                    manifest_path: m.clone(),
                    tree: objects.get(&subdir).cloned(),
                    manifest_object: m.strip_prefix(&root).ok().and_then(|p| {
                        objects
                            .get(&p.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"))
                            .cloned()
                    }),
                    subdir,
                    source: origin.clone(),
                    has_executable_files,
                    root: root.clone(),
                    _snapshot: temp.clone(),
                }
            })
            .collect())
    }
    pub fn stage_candidate(
        &self,
        item: &Candidate,
        policy: &VerifyPolicy,
    ) -> Result<StagedPackage, PluginError> {
        self.stage_candidate_with_runtimes(
            item,
            policy,
            super::RuntimeCapabilities::declarative_only(),
        )
    }
    pub fn stage_candidate_with_runtimes(
        &self,
        item: &Candidate,
        policy: &VerifyPolicy,
        runtimes: super::RuntimeCapabilities,
    ) -> Result<StagedPackage, PluginError> {
        #[cfg(not(unix))]
        if item.has_executable_files {
            return Err(invalid());
        }
        let expected = item.summary.as_ref().map_err(Clone::clone)?;
        let source_dir = item
            .root
            .join(&item.subdir)
            .canonicalize()
            .map_err(storage)?;
        if source_dir != item.root.join(&item.subdir) {
            return Err(invalid());
        }
        if !source_dir.starts_with(&item.root) || self.staging_root.starts_with(&source_dir) {
            return Err(invalid());
        }
        fs::create_dir_all(&self.staging_root).map_err(storage)?;
        scan(&source_dir, &source_dir, &mut Budget::default())?;
        let dir = TempDir::new_in(&self.staging_root).map_err(storage)?;
        copy_dir_safely(&source_dir, dir.path(), &self.limits)?;
        let mut policy = policy.clone();
        policy.canonical_source =
            serde_json::to_string(&(&item.source, &item.subdir)).map_err(|_| invalid())?;
        let verified = verify_package(dir.path(), &policy)?;
        let p = &verified.package.package_ref;
        if p.id != expected.0 || p.version != expected.1 {
            return Err(invalid());
        }
        super::ensure_manifest_runtime_supported(&verified.package.manifest, runtimes)?;
        Ok(StagedPackage {
            staged_dir: dir.keep(),
            source_dir,
            verified,
            policy,
            source: Some(item.source.clone()),
            index: None,
            owner_id: None,
            repository_id: None,
            subdir: (!item.subdir.is_empty()).then(|| item.subdir.clone()),
            cleanup_on_drop: true,
        })
    }
}
impl super::PluginHost {
    /// 桌面提供本机证明。无证明的连接只能选择宿主预先开放的目录。
    pub fn discover_source(
        &self,
        spec: &SourceSpec,
        proof: &str,
    ) -> Result<Vec<Candidate>, PluginError> {
        let path = match spec {
            SourceSpec::Git { .. } => return self.importer.discover(spec),
            SourceSpec::Directory(path) | SourceSpec::Link(path) | SourceSpec::Archive(path) => {
                path
            }
        };
        if !path.is_absolute() {
            return Err(invalid());
        }
        if !proof.is_empty() {
            self.verify_local_proof(proof)?;
            return self.importer.discover(spec);
        }
        let denied = || {
            PluginError::new(
                "IMPORT_FORBIDDEN",
                "请提供本机证明，或从宿主允许的目录中选择",
            )
        };
        let bytes =
            fs::read(self.store.home().join("plugins/import-roots.json")).map_err(|_| denied())?;
        let roots: Vec<PathBuf> = serde_json::from_slice(&bytes).map_err(|_| denied())?;
        let canonical = path.canonicalize().map_err(|_| denied())?;
        if !roots.iter().any(|p| {
            p.is_absolute()
                && p.is_dir()
                && p.canonicalize().is_ok_and(|p| canonical.starts_with(p))
        }) {
            return Err(denied());
        }
        let bound = match spec {
            SourceSpec::Directory(_) => SourceSpec::Directory(canonical),
            SourceSpec::Link(_) => SourceSpec::Link(canonical),
            _ => SourceSpec::Archive(canonical),
        };
        self.importer.discover(&bound)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_limits() {
        let mut b = Budget::default();
        for n in 0..MAX_ENTRIES {
            b.add(&format!("d/f{n}"), MAX_BYTES / MAX_ENTRIES as u64)
                .unwrap()
        }
        assert!(b.add("extra", 0).is_err());
        let mut b = Budget::default();
        b.add("a", MAX_BYTES).unwrap();
        assert!(b.add("b", 1).is_err());
    }
}
