//! F.2 第 6 条快照方案选型实测：外部 CAS（内容寻址）vs 外部 `GIT_DIR` 影子树。
//!
//! 两者都把快照存在沙箱可写根外部的目录，排除 `target/` 与 `.git/`，并在篡改/删文件后校验回滚一致性。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Serialize, Deserialize)]
struct CasManifest {
    files: BTreeMap<String, String>,
}

/// 采集除 `.git/` 与 `target/` 之外的所有常规文件相对路径。
fn collect_repo_files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    collect_recursive(root, root, &mut out)?;
    out.sort();
    Ok(out)
}

fn collect_recursive(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if name == ".git" || name == "target" || name == ".harnix" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            collect_recursive(root, &path, out)?;
        } else if meta.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn capture_cas(repo: &Path, cas_root: &Path, label: &str) -> io::Result<()> {
    let blobs_dir = cas_root.join("blobs");
    let manifests_dir = cas_root.join("manifests");
    fs::create_dir_all(&blobs_dir)?;
    fs::create_dir_all(&manifests_dir)?;

    let mut files = BTreeMap::new();
    for rel in collect_repo_files(repo)? {
        let bytes = fs::read(repo.join(&rel))?;
        let digest = sha256_hex(&bytes);
        let blob_path = blobs_dir.join(&digest);
        if !blob_path.exists() {
            fs::write(&blob_path, &bytes)?;
        }
        files.insert(rel.to_string_lossy().into_owned(), digest);
    }
    let manifest_bytes = serde_json::to_vec(&CasManifest { files })
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    fs::write(manifests_dir.join(format!("{label}.json")), manifest_bytes)?;
    Ok(())
}

fn restore_cas(repo: &Path, cas_root: &Path, label: &str) -> io::Result<()> {
    let raw = fs::read(cas_root.join("manifests").join(format!("{label}.json")))?;
    let manifest: CasManifest = serde_json::from_slice(&raw)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

    for (rel, digest) in manifest.files {
        let target = repo.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = fs::read(cas_root.join("blobs").join(digest))?;
        fs::write(&target, bytes)?;
    }
    Ok(())
}

fn init_external_git_dir(git_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(git_dir)?;
    let status = Command::new("git")
        .args(["init", "--bare"])
        .arg(git_dir)
        .output()?;
    if !status.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&status.stderr).to_string(),
        ));
    }
    // 排除 target/ 与 .git/，保持与 CAS 相同覆盖面。
    fs::create_dir_all(git_dir.join("info"))?;
    fs::write(git_dir.join("info").join("exclude"), "target/\n.harnix/\n")?;
    Ok(())
}

fn capture_git_shadow(repo: &Path, git_dir: &Path) -> io::Result<String> {
    let add = Command::new("git")
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", repo)
        .args(["add", "-A"])
        .output()?;
    if !add.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&add.stderr).to_string(),
        ));
    }
    let tree_out = Command::new("git")
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", repo)
        .args(["write-tree"])
        .output()?;
    if !tree_out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&tree_out.stderr).to_string(),
        ));
    }
    let tree = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
    let commit_out = Command::new("git")
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", repo)
        .env("GIT_AUTHOR_NAME", "Harnix Snapshot")
        .env("GIT_AUTHOR_EMAIL", "snapshot@harnix.local")
        .env("GIT_COMMITTER_NAME", "Harnix Snapshot")
        .env("GIT_COMMITTER_EMAIL", "snapshot@harnix.local")
        .args(["commit-tree", &tree, "-m", "snapshot"])
        .output()?;
    if !commit_out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&commit_out.stderr).to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&commit_out.stdout)
        .trim()
        .to_string())
}

fn restore_git_shadow(repo: &Path, git_dir: &Path, commit_id: &str) -> io::Result<()> {
    let out = Command::new("git")
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", repo)
        .args(["checkout", "-f", commit_id, "--", "."])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).to_string(),
        ));
    }
    Ok(())
}

fn dir_size_bytes(path: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let p = entry.path();
        let meta = fs::symlink_metadata(&p)?;
        if meta.is_dir() {
            total += dir_size_bytes(&p)?;
        } else if meta.is_file() {
            total += meta.len();
        }
    }
    Ok(total)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// 对目标仓库执行 10 轮 CAS vs 外部 `GIT_DIR` 基准测试与损坏回滚校验。
pub fn run_snapshot_bench(repo: &Path) -> io::Result<()> {
    let base = std::env::temp_dir().join(format!("harnix-m1b-snap-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let cas_root = base.join("cas-external");
    let git_dir = base.join("git-shadow-external");
    init_external_git_dir(&git_dir)?;

    let file_count = collect_repo_files(repo)?.len();
    let mut cas_ms = Vec::with_capacity(10);
    let mut git_ms = Vec::with_capacity(10);
    let mut last_commit = String::new();

    for i in 0..10 {
        let t0 = Instant::now();
        capture_cas(repo, &cas_root, &format!("snap-{i}"))?;
        cas_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = Instant::now();
        last_commit = capture_git_shadow(repo, &git_dir)?;
        git_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
    }

    let mut cas_sorted = cas_ms.clone();
    cas_sorted.sort_by(f64::total_cmp);
    let mut git_sorted = git_ms.clone();
    git_sorted.sort_by(f64::total_cmp);

    let cas_bytes = dir_size_bytes(&cas_root)?;
    let git_bytes = dir_size_bytes(&git_dir)?;

    println!(
        "SNAPSHOT_CAS files={file_count} cold_ms={:.2} p50_ms={:.2} p95_ms={:.2} store_bytes={cas_bytes}",
        cas_ms[0],
        percentile(&cas_sorted, 0.50),
        percentile(&cas_sorted, 0.95),
    );
    println!(
        "SNAPSHOT_GIT_SHADOW files={file_count} cold_ms={:.2} p50_ms={:.2} p95_ms={:.2} store_bytes={git_bytes} commit={last_commit}",
        git_ms[0],
        percentile(&git_sorted, 0.50),
        percentile(&git_sorted, 0.95),
    );

    // 校验“破坏工作区后从外部快照恢复”。
    let ws_copy = base.join("ws-copy");
    fs::create_dir_all(ws_copy.join("src"))?;
    fs::write(
        ws_copy.join("Cargo.toml"),
        b"[package]\nname = \"snap-demo\"\n",
    )?;
    fs::write(
        ws_copy.join("src/main.rs"),
        b"fn main() { println!(\"original\"); }\n",
    )?;

    let cas_verify = base.join("cas-verify");
    let git_verify = base.join("git-verify");
    init_external_git_dir(&git_verify)?;

    capture_cas(&ws_copy, &cas_verify, "v0")?;
    let c0 = capture_git_shadow(&ws_copy, &git_verify)?;

    // 模拟越界修改与删除
    fs::write(ws_copy.join("src/main.rs"), b"CORRUPTED")?;
    fs::remove_file(ws_copy.join("Cargo.toml"))?;

    restore_cas(&ws_copy, &cas_verify, "v0")?;
    assert_eq!(
        fs::read_to_string(ws_copy.join("src/main.rs"))?,
        "fn main() { println!(\"original\"); }\n"
    );
    assert!(ws_copy.join("Cargo.toml").is_file());

    // 再破坏一次，用 git shadow 恢复
    fs::write(ws_copy.join("src/main.rs"), b"CORRUPTED_AGAIN")?;
    restore_git_shadow(&ws_copy, &git_verify, &c0)?;
    assert_eq!(
        fs::read_to_string(ws_copy.join("src/main.rs"))?,
        "fn main() { println!(\"original\"); }\n"
    );
    println!("SNAPSHOT_RESTORE_VERIFY=PASS (CAS + GIT_SHADOW)");

    let _ = fs::remove_dir_all(&base);
    Ok(())
}
