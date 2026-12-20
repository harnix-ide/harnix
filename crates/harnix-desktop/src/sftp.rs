//! 纯 SSH SFTP 工具模式封装（FR-G9/G10/G11：当远端未部署 `harnixd` 时作为独立非工作区传输工具，原子落盘不留半截文件）。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use harnix_protocol::FsEntry;

use crate::remote::{RemoteTarget, matches_exclude_pattern};

fn sftp_base_args(target: &RemoteTarget) -> Vec<String> {
    let mut args = vec![
        "-b".to_string(),
        "-".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        format!(
            "ConnectTimeout={}",
            target.connect_timeout_secs.clamp(2, 120)
        ),
    ];
    if let Some(cfg) = &target.ssh_config {
        args.push("-F".to_string());
        args.push(cfg.to_string_lossy().into_owned());
    }
    args.extend(target.extra_ssh_args.iter().cloned());
    args
}

fn sftp_quote(path: &str) -> String {
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn sftp_destination(host: &str) -> String {
    let (user, addr) = host.rsplit_once('@').map_or(("", host), |(_, addr)| {
        (&host[..host.len() - addr.len()], addr)
    });
    if addr.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("{user}[{addr}]")
    } else {
        host.to_owned()
    }
}

fn run_sftp_batch(target: &RemoteTarget, script: &str) -> Result<String, String> {
    if target.host.trim().is_empty() || target.host.starts_with('-') {
        return Err("SSH 主机不能为空".to_string());
    }
    let mut cmd = Command::new("sftp");
    cmd.args(sftp_base_args(target))
        .arg(sftp_destination(&target.host))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动系统 sftp 失败: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(script.as_bytes())
            .map_err(|e| format!("写入 SFTP 批处理命令失败: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("等待系统 sftp 退出失败: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr
            .to_ascii_lowercase()
            .contains("identification has changed")
            || stderr
                .to_ascii_lowercase()
                .contains("host key verification failed")
        {
            return Err("SFTP 主机密钥校验未通过，连接已硬拒绝".to_string());
        }
        return Err(format!("SFTP 执行失败: {}", stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 纯 SSH SFTP 浏览远端目录。
pub fn sftp_list_dir(target: &RemoteTarget, remote_dir: &str) -> Result<Vec<FsEntry>, String> {
    let dir = if remote_dir.trim().is_empty() {
        "."
    } else {
        remote_dir.trim()
    };
    let script = format!("cd {}\nls -la\n", sftp_quote(dir));
    let stdout = run_sftp_batch(target, &script)?;
    Ok(parse_sftp_ls_output(&stdout))
}

/// 解析 `sftp ls -la` 文本输出为统一 `FsEntry` 列表。
pub fn parse_sftp_ls_output(stdout: &str) -> Vec<FsEntry> {
    let mut entries = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("sftp>") || trimmed.starts_with("total ") {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 9 {
            continue;
        }
        let perms = cols[0];
        if !matches!(perms.chars().next(), Some('d' | '-' | 'l')) {
            continue;
        }
        let size_bytes = cols[4].parse::<u64>().unwrap_or(0);
        let raw_name = cols[8..].join(" ");
        let name = raw_name.rsplit('/').next().unwrap_or(&raw_name).to_string();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        let is_dir = perms.starts_with('d');
        let is_symlink = perms.starts_with('l');
        entries.push(FsEntry {
            name: name.clone(),
            rel_path: name,
            is_dir,
            size_bytes,
            modified_ms: 0,
            is_symlink,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries
}

/// 纯 SSH SFTP 原子下载：先下载到本地 `.harnix-part`，成功后原子 rename 为目标文件。
pub fn sftp_download_atomic(
    target: &RemoteTarget,
    remote_path: &str,
    local_dest: &Path,
) -> Result<(), String> {
    if let Some(parent) = local_dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建本地下载目录失败: {e}"))?;
    }
    let part = local_dest.with_file_name(format!(
        ".{}.harnix-sftp-part",
        local_dest
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
    ));
    let script = format!(
        "get {} {}\n",
        sftp_quote(remote_path),
        sftp_quote(&part.to_string_lossy())
    );
    if let Err(err) = run_sftp_batch(target, &script) {
        let _ = fs::remove_file(&part);
        return Err(err);
    }
    fs::rename(&part, local_dest).map_err(|e| {
        let _ = fs::remove_file(&part);
        format!("原子落盘下载文件失败: {e}")
    })
}

/// 纯 SSH SFTP 原子上传：先上传到远端 `.harnix-sftp-part`，再执行 SFTP `rename`（若失败自动清理 `.part`）。
pub fn sftp_upload_atomic(
    target: &RemoteTarget,
    local_src: &Path,
    remote_dest: &str,
) -> Result<(), String> {
    if !local_src.is_file() {
        return Err(format!("本地源文件不存在: {}", local_src.display()));
    }
    let remote_part = format!("{remote_dest}.harnix-sftp-part");
    let script = format!(
        "put {} {}\n-rm {}\nrename {} {}\n",
        sftp_quote(&local_src.to_string_lossy()),
        sftp_quote(&remote_part),
        sftp_quote(remote_dest),
        sftp_quote(&remote_part),
        sftp_quote(remote_dest)
    );
    if let Err(err) = run_sftp_batch(target, &script) {
        let cleanup = format!("-rm {}\n", sftp_quote(&remote_part));
        let _ = run_sftp_batch(target, &cleanup);
        return Err(err);
    }
    Ok(())
}

/// 纯 SSH SFTP 带排除规则与失败重试的批量上传（FR-G10/G11）。
pub fn sftp_batch_upload(
    target: &RemoteTarget,
    local_dir: &Path,
    remote_dir: &str,
    excludes: &[String],
) -> Result<Vec<String>, String> {
    if !local_dir.is_dir() {
        return Err(format!("本地批量上传目录不存在: {}", local_dir.display()));
    }
    let clean_remote = remote_dir.trim_end_matches('/');
    let _ = run_sftp_batch(target, &format!("-mkdir {}\n", sftp_quote(clean_remote)));
    let mut stack: Vec<PathBuf> = vec![local_dir.to_path_buf()];
    let mut uploaded = Vec::new();
    while let Some(cur) = stack.pop() {
        let entries = fs::read_dir(&cur).map_err(|e| format!("读取本地目录失败: {e}"))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(local_dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if matches_exclude_pattern(&rel, excludes) {
                continue;
            }
            let remote_target = format!("{}/{}", remote_dir.trim_end_matches('/'), rel);
            if path.is_dir() {
                let _ = run_sftp_batch(target, &format!("-mkdir {}\n", sftp_quote(&remote_target)));
                stack.push(path);
            } else if path.is_file() {
                let mut tries = 0u8;
                loop {
                    tries += 1;
                    match sftp_upload_atomic(target, &path, &remote_target) {
                        Ok(()) => break,
                        Err(_) if tries < 2 => continue,
                        Err(e) => return Err(e),
                    }
                }
                uploaded.push(rel);
            }
        }
    }
    uploaded.sort();
    Ok(uploaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sftp_ls_filters_dots_and_sorts_dirs_first() {
        let raw = "\
sftp> ls -la /tmp/ws
drwxr-xr-x    2 user group   4096 Dec 15 10:00 .
drwxr-xr-x    5 user group   4096 Dec 15 10:00 ..
-rw-r--r--    1 user group    128 Dec 15 10:00 Cargo.toml
drwxr-xr-x    3 user group   4096 Dec 15 10:00 src
";
        let list = parse_sftp_ls_output(raw);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "src");
        assert!(list[0].is_dir);
        assert_eq!(list[1].name, "Cargo.toml");
        assert!(!list[1].is_dir);
        assert_eq!(list[1].size_bytes, 128);
    }
}
