//! 只读普通文件和目录，归档里的路径与权限都不能直接交给系统解包。
use super::{Budget, ImportLimits, MAX_BYTES, PluginError, invalid, storage};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::Path,
};
pub fn extract_package(
    input: &mut dyn Read,
    dest: &Path,
    limits: &ImportLimits,
) -> Result<(), PluginError> {
    extract_package_with_exec(input, dest, limits).map(|_| ())
}
pub(super) fn extract_package_with_exec(
    input: &mut dyn Read,
    dest: &Path,
    limits: &ImportLimits,
) -> Result<BTreeSet<String>, PluginError> {
    let mut wire = Read::take(input, MAX_BYTES + 1);
    let mut data = flate2::read::MultiGzDecoder::new(&mut wire).take(MAX_BYTES + 1);
    let mut tar = tar::Archive::new(&mut data);
    let mut budget = Budget::default();
    let mut exec_paths = BTreeSet::new();
    for entry in tar.entries().map_err(storage)? {
        let mut entry = entry.map_err(storage)?;
        let kind = entry.header().entry_type();
        if !(kind.is_dir() || kind.is_file()) {
            return Err(invalid());
        }
        let raw = entry.path_bytes();
        let p = std::str::from_utf8(&raw).map_err(|_| invalid())?;
        let p = if kind.is_dir() {
            p.strip_suffix('/').unwrap_or(p)
        } else {
            p
        };
        budget.add(p, entry.size())?;
        let path = dest.join(p);
        if kind.is_dir() {
            if entry.size() != 0 {
                return Err(invalid());
            }
            fs::create_dir_all(path).map_err(storage)?;
            continue;
        }
        if entry.size() > limits.max_file_bytes {
            return Err(invalid());
        }
        let mode = entry.header().mode().map_err(storage)?;
        let exec = mode & 0o111 != 0;
        if exec {
            exec_paths.insert(p.to_string());
        }
        super::write_blob(&path, exec, entry.size(), &mut entry)?;
    }
    io::copy(&mut data, &mut io::sink()).map_err(storage)?;
    if data.limit() == 0 || wire.limit() == 0 {
        return Err(invalid());
    }
    Ok(exec_paths)
}
