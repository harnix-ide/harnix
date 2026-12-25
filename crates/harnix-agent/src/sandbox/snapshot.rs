//! 外部 `GIT_DIR` 影子树快照管理器（ADR 0002 转正：绝不改写工作区 `.git`）。

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// 单条外部快照记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowSnapshot {
    pub id: String,
    pub label: String,
    pub created_ms: u64,
    pub git_commit: String,
}

/// 外部 `GIT_DIR` 快照仓库管理器，保存在工作区与沙箱可写根外部。
#[derive(Debug, Clone)]
pub struct ShadowSnapshotManager {
    workspace_root: PathBuf,
    git_dir: PathBuf,
    manifest_path: PathBuf,
    io_lock: Arc<Mutex<()>>,
}

impl ShadowSnapshotManager {
    pub fn new(workspace_root: PathBuf, shadow_root: PathBuf) -> io::Result<Self> {
        let git_dir = shadow_root.join("git-shadow");
        let manifest_path = shadow_root.join("snapshots.json");
        init_external_git_dir(&git_dir)?;
        ensure_shadow_excluded(&workspace_root, &git_dir)?;
        Ok(Self {
            workspace_root,
            git_dir,
            manifest_path,
            io_lock: Arc::new(Mutex::new(())),
        })
    }

    pub fn list(&self) -> io::Result<Vec<ShadowSnapshot>> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.list_unlocked()
    }

    fn list_unlocked(&self) -> io::Result<Vec<ShadowSnapshot>> {
        if !self.manifest_path.is_file() {
            return Ok(Vec::new());
        }
        let raw = fs::read(&self.manifest_path)?;
        serde_json::from_slice(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// 写入操作前对当前工作区拍一份外部 `GIT_DIR` 快照。
    pub fn capture(&self, label: &str) -> io::Result<ShadowSnapshot> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let commit = capture_git_shadow(&self.workspace_root, &self.git_dir)?;
        let created_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut items = self.list_unlocked()?;
        let id = format!("snap-{:04}", items.len() + 1);
        let snap = ShadowSnapshot {
            id,
            label: label.to_string(),
            created_ms,
            git_commit: commit,
        };
        items.push(snap.clone());
        let encoded = serde_json::to_vec_pretty(&items)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = self.manifest_path.with_extension("json.tmp");
        fs::write(&tmp, encoded)?;
        fs::rename(&tmp, &self.manifest_path)?;
        Ok(snap)
    }

    /// 按快照编号从外部 `GIT_DIR` 精确回滚工作区文件。
    pub fn restore(&self, snapshot_id: &str) -> io::Result<ShadowSnapshot> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let items = self.list_unlocked()?;
        let snap = items
            .into_iter()
            .find(|s| s.id == snapshot_id)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("未找到影子快照 {snapshot_id}"),
                )
            })?;
        restore_git_shadow(&self.workspace_root, &self.git_dir, &snap.git_commit)?;
        Ok(snap)
    }
}

/// 影子快照的 git 命令统一关闭自动换行转换，保证恢复时逐字节还原原文件。
fn shadow_git_command() -> Command {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"]);
    cmd
}

fn init_external_git_dir(git_dir: &Path) -> io::Result<()> {
    if git_dir.join("HEAD").is_file() {
        return Ok(());
    }
    fs::create_dir_all(git_dir)?;
    let out = shadow_git_command()
        .args(["init", "--bare"])
        .arg(git_dir)
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    fs::create_dir_all(git_dir.join("info"))?;
    fs::write(
        git_dir.join("info").join("exclude"),
        "target/\n.harnix/\nnode_modules/\n",
    )?;
    Ok(())
}

/// 如果影子 git 目录落在工作区内，把它自己加入排除列表，避免快照把 index/lock 也收进仓库。
fn ensure_shadow_excluded(repo: &Path, git_dir: &Path) -> io::Result<()> {
    let Some(pattern) = shadow_exclude_pattern(repo, git_dir) else {
        return Ok(());
    };
    fs::create_dir_all(git_dir.join("info"))?;
    let exclude_path = git_dir.join("info").join("exclude");
    let mut text = fs::read_to_string(&exclude_path).unwrap_or_default();
    if !text.lines().any(|line| line.trim() == pattern) {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&pattern);
        text.push('\n');
        fs::write(&exclude_path, text)?;
    }
    Ok(())
}

fn shadow_exclude_pattern(repo: &Path, git_dir: &Path) -> Option<String> {
    let repo_canon = fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let shadow_root = git_dir.parent()?;
    let shadow_canon = fs::canonicalize(shadow_root).unwrap_or_else(|_| shadow_root.to_path_buf());
    let rel = shadow_canon.strip_prefix(&repo_canon).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    Some(format!("/{}/", rel.to_string_lossy().replace('\\', "/")))
}

fn capture_git_shadow(repo: &Path, git_dir: &Path) -> io::Result<String> {
    let tree = write_git_shadow_tree(repo, git_dir)?;
    let commit_out = shadow_git_command()
        .current_dir(repo)
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", repo)
        .env("GIT_AUTHOR_NAME", "Harnix Snapshot")
        .env("GIT_AUTHOR_EMAIL", "snapshot@harnix.local")
        .env("GIT_COMMITTER_NAME", "Harnix Snapshot")
        .env("GIT_COMMITTER_EMAIL", "snapshot@harnix.local")
        .args(["commit-tree", &tree, "-m", "harnix shadow snapshot"])
        .output()?;
    if !commit_out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&commit_out.stderr).into_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&commit_out.stdout)
        .trim()
        .to_string())
}

fn write_git_shadow_tree(repo: &Path, git_dir: &Path) -> io::Result<String> {
    let add = shadow_git_command()
        .current_dir(repo)
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", repo)
        .args(["add", "-A"])
        .output()?;
    if !add.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&add.stderr).into_owned(),
        ));
    }
    let tree_out = shadow_git_command()
        .current_dir(repo)
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", repo)
        .args(["write-tree"])
        .output()?;
    if !tree_out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&tree_out.stderr).into_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&tree_out.stdout).trim().to_string())
}

fn list_tree_paths(git_dir: &Path, tree_or_commit: &str) -> io::Result<Vec<String>> {
    let out = shadow_git_command()
        .env("GIT_DIR", git_dir)
        .args(["ls-tree", "-r", "-z", "--name-only", tree_or_commit])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect())
}

fn restore_git_shadow(repo: &Path, git_dir: &Path, commit_id: &str) -> io::Result<()> {
    let cur_tree = write_git_shadow_tree(repo, git_dir)?;
    let cur_paths = list_tree_paths(git_dir, &cur_tree)?;
    let target_paths: HashSet<String> = list_tree_paths(git_dir, commit_id)?.into_iter().collect();

    let out = shadow_git_command()
        .current_dir(repo)
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", repo)
        .args(["checkout", "-f", commit_id, "--", "."])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }

    for rel in cur_paths {
        if target_paths.contains(&rel) {
            continue;
        }
        if rel.is_empty()
            || rel.starts_with('/')
            || rel.contains("..")
            || rel == ".git"
            || rel.starts_with(".git/")
        {
            continue;
        }
        let candidate = repo.join(&rel);
        if !candidate.starts_with(repo) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&candidate)
            && !meta.is_dir()
        {
            let _ = fs::remove_file(&candidate);
            let mut parent = candidate.parent();
            while let Some(dir) = parent {
                if dir == repo {
                    break;
                }
                if fs::remove_dir(dir).is_err() {
                    break;
                }
                parent = dir.parent();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_removes_post_snapshot_files_and_keeps_excluded() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("hx_snap_{}_{nanos}", std::process::id()));
        let ws = root.join("ws");
        let shadow = root.join("shadow");
        fs::create_dir_all(ws.join(".harnix")).expect("mkdir");
        fs::write(ws.join("keep.txt"), "v1\n").expect("write keep");
        fs::write(ws.join(".harnix/mcp.json"), "{}\n").expect("write harnix");

        let mgr = ShadowSnapshotManager::new(ws.clone(), shadow).expect("open shadow");
        let snap1 = mgr.capture("before").expect("capture");

        // 快照后修改旧文件并新建带子目录的文件
        fs::write(ws.join("keep.txt"), "v2\n").expect("modify keep");
        fs::create_dir_all(ws.join("sub")).expect("mkdir sub");
        fs::write(ws.join("sub/created_later.txt"), "temp\n").expect("write created_later");

        mgr.restore(&snap1.id).expect("restore");
        assert_eq!(fs::read_to_string(ws.join("keep.txt")).unwrap(), "v1\n");
        assert!(!ws.join("sub/created_later.txt").exists());
        assert!(!ws.join("sub").exists());
        assert!(ws.join(".harnix/mcp.json").exists());

        let _ = fs::remove_dir_all(root);
    }
}
