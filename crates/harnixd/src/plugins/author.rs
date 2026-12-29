//! 本地作者工具不初始化服务和用户安装目录。
use super::{
    PluginError,
    import::{Importer, StagedPackage},
    scope::validate_declarations,
    source::{SourceSpec, invalid},
    store::records::storage,
    verify::{SIGNATURE_FILE, VerifyPolicy, verify_package},
};
use harnix_plugin::{
    ALT_MANIFEST_FILE, Diagnostic, MANIFEST_FILE, Manifest, manifest::is_valid_plugin_id,
};
use std::{collections::BTreeSet, fs, path::Path};
use tempfile::{NamedTempFile, TempDir};
pub fn create_template(dir: &Path, id: &str) -> Result<(), PluginError> {
    if !is_valid_plugin_id(id) {
        return Err(PluginError::new(
            "INVALID_ID",
            "请使用发布者和插件名组成的 ID",
        ));
    }
    fs::create_dir(dir).map_err(storage)?;
    fs::create_dir(dir.join("commands")).map_err(storage)?;
    let m = serde_json::json!({"schema_version":1,"id":id,"version":"0.1.0","api_version":"^1.0","name":id,"capabilities":[],"contributions":{"commands":["commands/"]}});
    fs::write(
        dir.join(MANIFEST_FILE),
        serde_json::to_vec_pretty(&m).map_err(|_| invalid())?,
    )
    .map_err(storage)?;
    fs::write(
        dir.join("commands/review.md"),
        "请检查以下内容，指出可以改进的地方。\n\n$ARGUMENTS\n",
    )
    .map_err(storage)
}
fn stage(i: &Importer, c: &super::source::Candidate) -> Result<StagedPackage, PluginError> {
    let s = i.stage_candidate(c, &VerifyPolicy::third_party(""))?;
    validate_declarations(&s.verified)?;
    Ok(s)
}
pub fn check_dir(dir: &Path) -> Result<Vec<Diagnostic>, PluginError> {
    let tmp = TempDir::new().map_err(storage)?;
    let i = Importer::new(tmp.path().into());
    let items = i.discover(&SourceSpec::Directory(dir.into()))?;
    if items.is_empty() {
        return Err(invalid());
    }
    let mut diags = Vec::new();
    for c in items {
        if let Err(e) = stage(&i, &c) {
            diags.push(Diagnostic::new(
                c.manifest_path.display().to_string(),
                c.manifest_field,
                e.code,
                e.message,
            ));
        }
    }
    Ok(diags)
}
fn included(m: &Manifest, path: &str) -> bool {
    if matches!(
        path,
        MANIFEST_FILE
            | ALT_MANIFEST_FILE
            | SIGNATURE_FILE
            | "README"
            | "README.md"
            | "LICENSE"
            | "LICENSE.md"
            | "LICENSE.txt"
            | "NOTICE"
    ) {
        return true;
    }
    if path.split('/').any(|s| s.starts_with('.')) {
        return false;
    }
    let c = &m.contributions;
    c.commands
        .iter()
        .chain(&c.skills)
        .chain(&c.agents)
        .any(|p| {
            p == path
                || path
                    .strip_prefix(p.trim_end_matches('/'))
                    .is_some_and(|s| s.starts_with('/') && s.ends_with(".md"))
        })
        || c.highlights
            .values()
            .chain(&c.themes)
            .chain(&c.roles)
            .chain(&c.config_schema)
            .any(|p| p == path)
}
pub fn pack_dir(dir: &Path, output: &Path) -> Result<String, PluginError> {
    let root = dir.canonicalize().map_err(storage)?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(storage)?;
    if output.extension().and_then(|s| s.to_str()) != Some("hpx")
        || parent.starts_with(&root)
        || output.try_exists().map_err(storage)?
    {
        return Err(invalid());
    }
    let tmp = TempDir::new().map_err(storage)?;
    let i = Importer::new(tmp.path().into());
    let mut items = i.discover(&SourceSpec::Directory(dir.into()))?;
    if items.len() != 1 || !items[0].subdir.is_empty() {
        return Err(invalid());
    }
    let s = stage(&i, &items.remove(0))?;
    let selected = TempDir::new_in(tmp.path()).map_err(storage)?;
    let mut names = BTreeSet::new();
    for f in &s.verified.files {
        let name = &f.fact.path;
        if !included(&s.verified.package.manifest, name) {
            continue;
        }
        let file = selected.path().join(name);
        fs::create_dir_all(file.parent().ok_or_else(invalid)?).map_err(storage)?;
        fs::copy(s.staged_dir.join(name), &file).map_err(storage)?;
        names.insert(name.clone());
    }
    if s.staged_dir
        .join(SIGNATURE_FILE)
        .try_exists()
        .map_err(storage)?
    {
        fs::copy(
            s.staged_dir.join(SIGNATURE_FILE),
            selected.path().join(SIGNATURE_FILE),
        )
        .map_err(storage)?;
        names.insert(SIGNATURE_FILE.into());
    }
    let checked = verify_package(selected.path(), &VerifyPolicy::third_party("author"))?;
    validate_declarations(&checked)?;
    let mut output_tmp = NamedTempFile::new_in(parent).map_err(storage)?;
    let gzip = flate2::GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(output_tmp.as_file_mut(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gzip);
    for name in names {
        let file = selected.path().join(&name);
        let bytes = fs::read(file).map_err(storage)?;
        let mut header = tar::Header::new_ustar();
        header.set_path(&name).map_err(storage)?;
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        let exec = checked
            .files
            .iter()
            .any(|f| f.fact.path == name && f.fact.executable);
        header.set_mode(if exec { 0o755 } else { 0o644 });
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, &bytes[..]).map_err(storage)?;
    }
    tar.into_inner()
        .map_err(storage)?
        .finish()
        .map_err(storage)?
        .sync_all()
        .map_err(storage)?;
    output_tmp
        .persist_noclobber(output)
        .map_err(|e| storage(e.error))?;
    Ok(checked.package.package_ref.content_sha256)
}
pub fn run(args: &[String]) -> Result<(), PluginError> {
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or_else(invalid);
    if arg(0)? != env!("CARGO_PKG_VERSION") {
        return Err(PluginError::new(
            "VERSION_MISMATCH",
            "作者工具与桌面版本不同",
        ));
    }
    let dir = Path::new(arg(2)?);
    match arg(1)? {
        "new" if args.len() == 5 && arg(3)? == "--id" => create_template(dir, arg(4)?),
        "check" if args.len() == 3 => {
            let diags = check_dir(dir)?;
            if diags.is_empty() {
                println!("检查通过");
                Ok(())
            } else {
                for d in diags {
                    eprintln!("{d}")
                }
                Err(invalid())
            }
        }
        "pack" if args.len() == 5 && arg(3)? == "--out" => {
            println!("{}", pack_dir(dir, Path::new(arg(4)?))?);
            Ok(())
        }
        _ => Err(invalid()),
    }
}
