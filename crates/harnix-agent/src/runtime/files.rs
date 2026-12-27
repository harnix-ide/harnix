//! Agent 文件写入和待审队列。区分不存在的文件和空文件。

use super::*;
use crate::crypto::{decrypt_at_rest, encrypt_at_rest};
use std::io::Write;

pub(super) fn read_text(path: &Path) -> Result<Option<String>, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if !m.is_file() => Err(format!("不能改写非常规文件 {}", path.display())),
        Ok(_) => fs::read_to_string(path)
            .map(Some)
            .map_err(|e| format!("读取 {} 失败: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("读取 {} 失败: {e}", path.display())),
    }
}

pub(super) fn check_base(path: &Path, expected: Option<&str>) -> Result<(), String> {
    if read_text(path)?.as_deref() != expected {
        return Err(format!(
            "冲突：{} 已变化，请重新读取后再修改",
            path.display()
        ));
    }
    Ok(())
}

pub(super) fn write_text(
    path: &Path,
    expected: Option<&str>,
    text: Option<&str>,
) -> Result<(), String> {
    let Some(text) = text else {
        check_base(path, expected)?;
        return fs::remove_file(path).map_err(|e| format!("删除 {} 失败: {e}", path.display()));
    };
    let result = (|| -> io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("没有父目录"))?;
        fs::create_dir_all(parent)?;
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !path.exists() {
                builder.permissions(fs::Permissions::from_mode(0o666));
            }
        }
        let mut tmp = builder.prefix(".harnix-").tempfile_in(parent)?;
        tmp.write_all(text.as_bytes())?;
        if let Ok(meta) = fs::symlink_metadata(path) {
            if !meta.is_file() {
                return Err(io::Error::other("拒绝覆盖非常规文件"));
            }
            tmp.as_file().set_permissions(meta.permissions())?;
        }
        check_base(path, expected).map_err(io::Error::other)?;
        if expected.is_some() {
            tmp.persist(path).map_err(|e| e.error)?;
        } else {
            tmp.persist_noclobber(path).map_err(|e| e.error)?;
        }
        Ok(())
    })();
    result.map_err(|e| format!("写入 {} 失败: {e}", path.display()))
}

pub(super) fn preserve_crlf(old: &str, new: &str) -> String {
    if old.contains("\r\n") && !old.replace("\r\n", "").contains('\n') {
        new.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        new.to_owned()
    }
}

pub(super) struct PatchStore {
    path: PathBuf,
    key: [u8; 32],
}

impl PatchStore {
    pub(super) fn open(state: &Path) -> io::Result<Self> {
        Ok(Self {
            path: state.join("pending.enc"),
            key: load_or_create_key(&state.join("keys/pending.key"))?,
        })
    }

    pub(super) fn load(&self, manager: &ApprovalTokenManager) -> io::Result<Vec<PendingPatch>> {
        let data = match fs::read_to_string(&self.path) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut patches: Vec<PendingPatch> =
            serde_json::from_slice(&decrypt_at_rest(&self.key, &data)?)?;
        for p in &mut patches {
            if p.status != "pending"
                || sha256_hex(p.base_content.as_bytes()) != p.base_sha256
                || sha256_hex(p.new_content.as_bytes()) != p.new_sha256
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "待审补丁内容和记录不一致",
                ));
            }
            (p.approval_token, p.expires_at_ms) =
                manager.issue(&p.task_id, &p.patch_id, &p.payload(), 3_600_000);
        }
        Ok(patches)
    }

    pub(super) fn save(&self, patches: &[PendingPatch]) -> Result<(), String> {
        let result = (|| -> io::Result<()> {
            let pending: Vec<_> = patches.iter().filter(|p| p.status == "pending").collect();
            let encrypted = encrypt_at_rest(&self.key, &serde_json::to_vec(&pending)?)?;
            let mut temp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
            temp.write_all(encrypted.as_bytes())?;
            temp.as_file().sync_all()?;
            temp.persist(&self.path).map_err(|e| e.error)?;
            Ok(())
        })();
        result.map_err(|e| format!("保存待审补丁失败: {e}"))
    }
}

impl PendingPatch {
    pub(super) fn payload(&self) -> Vec<u8> {
        serde_json::to_vec(&(
            &self.task_id,
            &self.patch_id,
            &self.rel_path,
            self.base_exists,
            self.delete,
            &self.base_sha256,
            &self.new_sha256,
        ))
        .expect("字符串和布尔值可序列化")
    }
    pub(super) fn original(&self) -> Option<&str> {
        self.base_exists.then_some(self.base_content.as_str())
    }
    pub(super) fn target_content(&self, hunks: &[u32]) -> Result<(Option<String>, bool), String> {
        if hunks.is_empty() {
            return Ok(((!self.delete).then(|| self.new_content.clone()), false));
        }
        let applied = apply_selected_hunks(&self.base_content, &self.unified_diff, hunks)?;
        let total = self
            .unified_diff
            .lines()
            .filter(|l| l.starts_with("@@ "))
            .count();
        let partial = hunks.iter().collect::<HashSet<_>>().len() < total;
        Ok(((!self.delete || partial).then_some(applied), partial))
    }
}

pub(super) struct Change<'a> {
    pub path: &'a Path,
    pub old: Option<&'a str>,
    pub new: Option<&'a str>,
}

// 只撤销本次写入且仍是我们写入版本的文件。不要用全仓快照覆盖用户同时修改的文件。
pub(super) fn commit_changes(
    changes: &[Change<'_>],
    finish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let mut permissions = Vec::new();
    for ch in changes {
        check_base(ch.path, ch.old)?;
        permissions.push(fs::symlink_metadata(ch.path).ok().map(|m| m.permissions()));
    }
    let mut done = 0;
    let result = (|| {
        for ch in changes {
            write_text(ch.path, ch.old, ch.new)?;
            done += 1;
        }
        finish()
    })();
    if let Err(mut err) = result {
        for (ch, mode) in changes[..done].iter().zip(permissions).rev() {
            let restore = write_text(ch.path, ch.new, ch.old).and_then(|()| {
                if let Some(mode) = mode {
                    fs::set_permissions(ch.path, mode).map_err(|e| e.to_string())?;
                }
                Ok(())
            });
            if let Err(reason) = restore {
                err.push_str(&format!("。无法还原 {}，{reason}", ch.path.display()));
            }
        }
        return Err(err);
    }
    Ok(())
}

impl AgentRuntime {
    pub(super) fn write_target(&self, rel: &str) -> Result<PathBuf, String> {
        let mut path = self.workspace_canon.clone();
        if rel.is_empty()
            || rel.split('/').any(|part| {
                part.is_empty() || part == "." || part == ".." || part.eq_ignore_ascii_case(".git")
            })
        {
            return Err(format!("非法相对路径: {rel}"));
        }
        for part in Path::new(rel).components() {
            let std::path::Component::Normal(name) = part else {
                return Err(format!("非法相对路径: {rel}"));
            };
            path.push(name);
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_symlink() => return Err(format!("拒绝通过符号链接写入 {rel}")),
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(format!("检查 {rel} 失败: {e}"));
                }
                _ => {}
            }
        }
        Ok(path)
    }

    pub(super) fn observe(&self, task: &str, path: &Path, bytes: Option<&[u8]>) {
        let version = bytes.map(sha256_hex);
        self.observed_versions
            .lock()
            .unwrap()
            .entry(task.to_owned())
            .or_default()
            .insert(path.to_owned(), version);
    }

    pub(super) fn check_observed(
        &self,
        task: &str,
        path: &Path,
        old: Option<&str>,
    ) -> Result<(), String> {
        let version = self
            .observed_versions
            .lock()
            .unwrap()
            .get(task)
            .and_then(|v| v.get(path))
            .cloned();
        if let Some(expected) = version
            && old.map(|s| sha256_hex(s.as_bytes())) != expected
        {
            return Err(format!(
                "冲突：{} 在读取后已变化。请用 fs_read 重新读取再修改",
                path.display()
            ));
        }
        Ok(())
    }
}

// 记录本次写入的两端。撤销时以写入后的内容为共同基线，保留之后的独立改动。
#[derive(Serialize, Deserialize)]
struct FileEdit {
    path: String,
    before: Option<String>,
    after: Option<String>,
    #[cfg(unix)]
    mode: Option<u32>,
}

struct Restore {
    target: PathBuf,
    current: Option<String>,
    desired: Option<String>,
    #[cfg(unix)]
    mode: Option<u32>,
}

impl AgentRuntime {
    pub(super) fn undo_path(&self, id: &str) -> Result<PathBuf, String> {
        if !id
            .strip_prefix("snap-")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("快照编号无效".into());
        }
        Ok(self.state_dir.join("undo").join(format!("{id}.enc")))
    }

    pub(super) fn commit_recorded(
        &self,
        id: &str,
        changes: &[Change<'_>],
        finish: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut files = Vec::with_capacity(changes.len());
        for ch in changes {
            let rel = ch
                .path
                .strip_prefix(&self.workspace_canon)
                .map_err(|_| "写入路径越界")?
                .to_str()
                .ok_or("路径不是 UTF-8")?
                .replace('\\', "/");
            if self.write_target(&rel)? != ch.path {
                return Err(format!("路径已变化：{rel}"));
            }
            files.push(FileEdit {
                path: rel,
                before: ch.old.map(str::to_owned),
                after: ch.new.map(str::to_owned),
                #[cfg(unix)]
                mode: {
                    use std::os::unix::fs::PermissionsExt;
                    fs::symlink_metadata(ch.path)
                        .ok()
                        .map(|m| m.permissions().mode() & 0o777)
                },
            });
        }
        let path = self.undo_path(id)?;
        let prepare = || -> io::Result<_> {
            let dir = path.parent().unwrap();
            fs::create_dir_all(dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            let encoded = serde_json::to_vec(&(id, &files))?;
            temp.write_all(encrypt_at_rest(&self.patch_store.key, &encoded)?.as_bytes())?;
            temp.as_file().sync_all()?;
            Ok(temp)
        };
        let temp = prepare().map_err(|e| format!("准备撤销记录失败：{e}"))?;
        commit_changes(changes, || {
            temp.persist_noclobber(&path)
                .map_err(|e| format!("保存撤销记录失败：{e}"))?;
            if let Err(e) = finish() {
                let _ = fs::remove_file(&path);
                return Err(e);
            }
            Ok(())
        })?;
        let paths = files.into_iter().map(|f| f.path).collect::<Vec<_>>();
        self.code_index.invalidate_files(Some(&paths));
        Ok(())
    }

    fn read_edits(&self, id: &str) -> Result<Vec<FileEdit>, String> {
        let data = fs::read_to_string(self.undo_path(id)?)
            .map_err(|_| format!("快照 {id} 缺少逐文件记录，无法安全撤销。可以仅回退对话。"))?;
        let bytes = decrypt_at_rest(&self.patch_store.key, &data).map_err(|e| e.to_string())?;
        let (source, files): (String, Vec<FileEdit>) =
            serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if source != id {
            return Err("撤销记录与快照不匹配".into());
        }
        Ok(files)
    }

    // 先在内存中倒着合并各轮写入。所有文件都能恢复后才写盘。
    pub(super) fn restore_edits(
        &self,
        ids: &[String],
        safety_id: &str,
        finish: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut plan = BTreeMap::new();
        for id in ids.iter().rev() {
            for edit in self.read_edits(id)? {
                let rel = &edit.path;
                let target = self.write_target(rel)?;
                let entry = match plan.entry(rel.clone()) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let current = read_text(&target)?;
                        e.insert(Restore {
                            target,
                            desired: current.clone(),
                            current,
                            #[cfg(unix)]
                            mode: None,
                        })
                    }
                };
                if entry.desired == edit.before {
                    continue;
                }
                let conflict =
                    || format!("撤销冲突：{rel} 已有其他修改，未写入任何文件。请先检查差异。");
                if entry.desired == edit.after {
                    #[cfg(unix)]
                    if edit.after.is_none() {
                        entry.mode = edit.mode;
                    }
                    entry.desired = edit.before;
                } else if let (Some(base), Some(current), Some(old)) =
                    (&edit.after, &entry.desired, &edit.before)
                {
                    entry.desired =
                        Some(three_way_merge_text(base, current, old).map_err(|_| conflict())?);
                } else {
                    return Err(conflict());
                }
            }
        }
        let changes: Vec<_> = plan
            .values()
            .filter(|p| p.current != p.desired)
            .map(|p| Change {
                path: &p.target,
                old: p.current.as_deref(),
                new: p.desired.as_deref(),
            })
            .collect();
        self.commit_recorded(safety_id, &changes, || {
            #[cfg(unix)]
            for p in plan.values() {
                use std::os::unix::fs::PermissionsExt;
                if p.current.is_none()
                    && p.desired.is_some()
                    && let Some(mode) = p.mode
                {
                    fs::set_permissions(&p.target, fs::Permissions::from_mode(mode))
                        .map_err(|e| e.to_string())?;
                }
            }
            finish()
        })
    }
}
