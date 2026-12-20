//! 服务端工作区文件读写与 `StreamKind::FileTransfer` 统一分片/断点续传/校验模块（FR-G9/G11）。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use harnix_protocol::{
    FileTransferChunk, FileTransferDone, FileTransferInitReq, FileTransferInitResp, FsEntry,
    FsListReq, FsListResp, FsReadReq, FsReadResp, FsWriteReq, FsWriteResp, MuxStream, PriorityGate,
    read_frame, write_frame,
};
use sha2::{Digest, Sha256};

use crate::events::EventLog;

const DEFAULT_READ_LIMIT: u64 = 10 * 1024 * 1024;
const DEFAULT_CHUNK_SIZE: usize = 64 * 1024;
const MIN_CHUNK_SIZE: usize = 4 * 1024;
const MAX_CHUNK_SIZE: usize = 512 * 1024;

/// 解析并校验相对路径是否安全落在工作区根目录内，禁止绝对路径、`..` 与越界符号链接。
pub fn resolve_safe_workspace_path(
    workspace_root: &str,
    rel_path: &str,
    allow_root: bool,
) -> Result<(PathBuf, PathBuf), String> {
    let root_raw = Path::new(workspace_root);
    if !root_raw.is_dir() {
        return Err(format!("工作区目录不存在: {workspace_root}"));
    }
    let canon_root = root_raw
        .canonicalize()
        .map_err(|e| format!("规范化工作区路径失败: {e}"))?;

    let trimmed = rel_path.trim();
    if trimmed.is_empty() || trimmed == "." {
        if allow_root {
            return Ok((canon_root.clone(), canon_root));
        }
        return Err("相对路径不能为空".to_string());
    }

    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(format!("不允许绝对路径越界访问: {rel_path}"));
    }

    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("路径包含越界片段: {rel_path}"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        if allow_root {
            return Ok((canon_root.clone(), canon_root));
        }
        return Err("无效相对路径".to_string());
    }

    let candidate = canon_root.join(&clean);
    if candidate.exists() {
        let canon_target = candidate
            .canonicalize()
            .map_err(|e| format!("规范化目标路径失败: {e}"))?;
        if !canon_target.starts_with(&canon_root) {
            return Err(format!("符号链接目标越出工作区边界: {rel_path}"));
        }
        return Ok((canon_root, canon_target));
    }

    // 检查最近已存在祖先目录，防止通过软链目录绕出工作区
    let mut ancestor = candidate.parent();
    while let Some(dir) = ancestor {
        if dir.exists() {
            let canon_dir = dir
                .canonicalize()
                .map_err(|e| format!("规范化父目录失败: {e}"))?;
            if !canon_dir.starts_with(&canon_root) {
                return Err(format!("父目录符号链接越出工作区边界: {rel_path}"));
            }
            break;
        }
        ancestor = dir.parent();
    }

    Ok((canon_root, candidate))
}

fn modified_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_lower(&digest)
}

fn sha256_hex_file(path: &Path) -> Result<(String, u64), String> {
    let mut file = File::open(path).map_err(|e| format!("打开文件校验失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取文件计算校验和失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex_lower(&hasher.finalize()), total))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// 列出工作区目录条目。
pub fn handle_fs_list(req: &FsListReq) -> Result<FsListResp, String> {
    let (canon_root, dir_path) =
        resolve_safe_workspace_path(&req.workspace_root, &req.rel_path, true)?;
    if !dir_path.is_dir() {
        return Err(format!("目标不是目录: {}", req.rel_path));
    }

    let read_dir = fs::read_dir(&dir_path).map_err(|e| format!("读取目录失败: {e}"))?;
    let mut entries = Vec::new();
    for item in read_dir {
        let Ok(entry) = item else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !req.show_hidden && name.starts_with('.') {
            continue;
        }
        if name == "target" && dir_path == canon_root {
            continue;
        }
        let path = entry.path();
        let sym_meta = fs::symlink_metadata(&path);
        let is_symlink = sym_meta.as_ref().is_ok_and(|m| m.file_type().is_symlink());
        let meta = fs::metadata(&path).or(sym_meta);
        let Ok(meta) = meta else { continue };
        let rel = path
            .strip_prefix(&canon_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        entries.push(FsEntry {
            name,
            rel_path: rel,
            is_dir: meta.is_dir(),
            size_bytes: if meta.is_file() { meta.len() } else { 0 },
            modified_ms: modified_ms(&meta),
            is_symlink,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(FsListResp { entries })
}

/// 读取工作区文件内容，附带 SHA-256 与截断标识。
pub fn handle_fs_read(req: &FsReadReq) -> Result<FsReadResp, String> {
    let (_root, target) = resolve_safe_workspace_path(&req.workspace_root, &req.rel_path, false)?;
    if !target.is_file() {
        return Err(format!("文件不存在: {}", req.rel_path));
    }
    let meta = fs::metadata(&target).map_err(|e| format!("读取文件元信息失败: {e}"))?;
    let limit = if req.max_bytes == 0 {
        DEFAULT_READ_LIMIT
    } else {
        req.max_bytes
    };
    let (sha256, size_bytes) = sha256_hex_file(&target)?;

    let mut file = File::open(&target).map_err(|e| format!("打开文件失败: {e}"))?;
    let to_read = size_bytes.min(limit) as usize;
    let mut content = vec![0u8; to_read];
    file.read_exact(&mut content)
        .map_err(|e| format!("读取文件内容失败: {e}"))?;

    Ok(FsReadResp {
        content,
        size_bytes,
        modified_ms: modified_ms(&meta),
        truncated: size_bytes > limit,
        sha256,
    })
}

/// 原子写入工作区文件，支持乐观并发修改时间冲突检测。
pub fn handle_fs_write(req: &FsWriteReq, events: &EventLog) -> Result<FsWriteResp, String> {
    let (_root, target) = resolve_safe_workspace_path(&req.workspace_root, &req.rel_path, false)?;
    if req.expected_modified_ms > 0 && !req.force && target.exists() {
        let cur_meta = fs::metadata(&target).map_err(|e| format!("读取磁盘文件时间失败: {e}"))?;
        let cur_ms = modified_ms(&cur_meta);
        if cur_ms != req.expected_modified_ms {
            return Ok(FsWriteResp {
                ok: false,
                modified_ms: cur_ms,
                sha256: String::new(),
                conflict: true,
                message: format!(
                    "远端文件已在外部修改（当前 {cur_ms} != 期望 {}）",
                    req.expected_modified_ms
                ),
            });
        }
    }

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败: {e}"))?;
    }
    let tmp_name = format!(
        ".{}.harnix-write-{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file"),
        std::process::id()
    );
    let tmp_path = target.with_file_name(tmp_name);
    {
        let mut f = File::create(&tmp_path).map_err(|e| format!("创建临时写入文件失败: {e}"))?;
        f.write_all(&req.content)
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        f.sync_all().map_err(|e| format!("落盘临时文件失败: {e}"))?;
    }
    fs::rename(&tmp_path, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("原子替换目标文件失败: {e}")
    })?;

    let new_meta = fs::metadata(&target).map_err(|e| format!("读取写后文件时间失败: {e}"))?;
    let sha = sha256_hex_bytes(&req.content);
    events.record(
        "fs_write",
        &req.workspace_root,
        format!("写入 {} ({} bytes)", req.rel_path, req.content.len()),
    );

    Ok(FsWriteResp {
        ok: true,
        modified_ms: modified_ms(&new_meta),
        sha256: sha,
        conflict: false,
        message: "保存成功".to_string(),
    })
}

fn staging_paths(canon_root: &Path, transfer_id: &str, rel_path: &str) -> (PathBuf, PathBuf) {
    let key_input = if transfer_id.trim().is_empty() {
        rel_path
    } else {
        transfer_id.trim()
    };
    let key = sha256_hex_bytes(key_input.as_bytes());
    let dir = canon_root.join(".harnix").join(".tmp");
    (
        dir.join(format!("{key}.part")),
        dir.join(format!("{key}.meta.json")),
    )
}

fn write_transfer_meta(meta_path: &Path, rel_path: &str, total_bytes: u64, expected_sha256: &str) {
    let payload = serde_json::json!({
        "rel_path": rel_path,
        "total_bytes": total_bytes,
        "expected_sha256": expected_sha256,
    });
    let _ = fs::write(meta_path, payload.to_string());
}

fn meta_matches(meta_path: &Path, rel_path: &str, total_bytes: u64, expected_sha256: &str) -> bool {
    let Ok(raw) = fs::read_to_string(meta_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    val.get("rel_path").and_then(|v| v.as_str()) == Some(rel_path)
        && val.get("total_bytes").and_then(|v| v.as_u64()) == Some(total_bytes)
        && val.get("expected_sha256").and_then(|v| v.as_str()) == Some(expected_sha256)
}

/// 处理 `StreamKind::FileTransfer` 统一传输子流（上传 / 下载 + 分片 + 续传 + 取消 + SHA-256）。
pub(crate) async fn handle_file_transfer_stream(
    mut stream: MuxStream,
    events: &EventLog,
    gate: &Arc<PriorityGate>,
    access: &Arc<crate::access::Access>,
    client: u64,
    mut rbuf: Vec<u8>,
    mut wbuf: Vec<u8>,
) {
    let init: FileTransferInitReq = match read_frame(&mut stream, &mut rbuf).await {
        Ok(Some(r)) => r,
        _ => return,
    };

    let (canon_root, target) =
        match resolve_safe_workspace_path(&init.workspace_root, &init.rel_path, false) {
            Ok(p) => p,
            Err(err) => {
                let deny = FileTransferInitResp {
                    accepted: false,
                    resume_offset: 0,
                    total_bytes: 0,
                    sha256: String::new(),
                    error_message: err,
                };
                let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
                return;
            }
        };

    match init.direction.trim().to_ascii_lowercase().as_str() {
        "upload" => {
            handle_upload_stream(
                stream,
                &canon_root,
                &target,
                init,
                events,
                gate,
                access,
                client,
                rbuf,
                wbuf,
            )
            .await;
        }
        "download" => {
            handle_download_stream(stream, &target, init, events, gate, wbuf).await;
        }
        other => {
            let deny = FileTransferInitResp {
                accepted: false,
                resume_offset: 0,
                total_bytes: 0,
                sha256: String::new(),
                error_message: format!("未知文件传输方向: {other}"),
            };
            let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_upload_stream(
    mut stream: MuxStream,
    canon_root: &Path,
    target: &Path,
    init: FileTransferInitReq,
    events: &EventLog,
    gate: &Arc<PriorityGate>,
    access: &Arc<crate::access::Access>,
    client: u64,
    mut rbuf: Vec<u8>,
    mut wbuf: Vec<u8>,
) {
    let (part_path, meta_path) = staging_paths(canon_root, &init.transfer_id, &init.rel_path);
    let paths = [target.to_path_buf(), part_path.clone(), meta_path.clone()];
    let begin = |notify| access.begin(client, &init.workspace_root, &paths, notify);
    let setup = match begin(false) {
        Ok(permit) => permit,
        Err(error_message) => {
            let deny = FileTransferInitResp {
                error_message,
                ..Default::default()
            };
            let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
            return;
        }
    };
    if let Some(parent) = part_path.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        let deny = FileTransferInitResp {
            accepted: false,
            resume_offset: 0,
            total_bytes: 0,
            sha256: String::new(),
            error_message: format!("创建暂存目录失败: {err}"),
        };
        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
        return;
    }

    let existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let same_transfer = !init.transfer_id.trim().is_empty()
        && meta_matches(
            &meta_path,
            &init.rel_path,
            init.total_bytes,
            &init.expected_sha256,
        );
    let resume_offset = if init.resume_offset > 0 {
        init.resume_offset.min(existing_len).min(init.total_bytes)
    } else if same_transfer {
        existing_len.min(init.total_bytes)
    } else {
        0
    };

    let mut file = match OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .truncate(false)
        .open(&part_path)
    {
        Ok(f) => f,
        Err(err) => {
            let deny = FileTransferInitResp {
                accepted: false,
                resume_offset: 0,
                total_bytes: 0,
                sha256: String::new(),
                error_message: format!("打开暂存文件失败: {err}"),
            };
            let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
            return;
        }
    };

    if file.set_len(resume_offset).is_err() || file.seek(SeekFrom::Start(resume_offset)).is_err() {
        let deny = FileTransferInitResp {
            accepted: false,
            resume_offset: 0,
            total_bytes: 0,
            sha256: String::new(),
            error_message: "定位续传偏移量失败".to_string(),
        };
        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
        return;
    }

    write_transfer_meta(
        &meta_path,
        &init.rel_path,
        init.total_bytes,
        &init.expected_sha256,
    );

    drop(setup);
    let init_resp = FileTransferInitResp {
        accepted: true,
        resume_offset,
        total_bytes: init.total_bytes,
        sha256: String::new(),
        error_message: String::new(),
    };
    if write_frame(&mut stream, &init_resp, &mut wbuf)
        .await
        .is_err()
    {
        return;
    }

    let mut written = resume_offset;
    // 等待下一片期间可以交接。旧连接恢复时，连暂存文件都不能再改。
    let (cancelled, _permit) = loop {
        let chunk: FileTransferChunk = match read_frame(&mut stream, &mut rbuf).await {
            Ok(Some(c)) => c,
            _ => {
                let _ = file.flush();
                return;
            }
        };
        let permit = match begin(chunk.eof && !chunk.cancel) {
            Ok(permit) => permit,
            Err(message) => {
                let done = FileTransferDone {
                    message,
                    bytes_transferred: written,
                    ..Default::default()
                };
                let _ = write_frame(&mut stream, &done, &mut wbuf).await;
                return;
            }
        };
        if chunk.cancel {
            break (true, permit);
        }
        if chunk.offset != written {
            let done = FileTransferDone {
                ok: false,
                bytes_transferred: written,
                sha256: String::new(),
                message: format!("分片偏移不一致: 期望 {written} 实际 {}", chunk.offset),
            };
            let _ = write_frame(&mut stream, &done, &mut wbuf).await;
            return;
        }
        if !chunk.data.is_empty() {
            if let Err(err) = file.write_all(&chunk.data) {
                let done = FileTransferDone {
                    ok: false,
                    bytes_transferred: written,
                    sha256: String::new(),
                    message: format!("写入暂存分片失败: {err}"),
                };
                let _ = write_frame(&mut stream, &done, &mut wbuf).await;
                return;
            }
            written += chunk.data.len() as u64;
        }
        if chunk.eof {
            break (false, permit);
        }
        drop(permit);
        gate.yield_for_high().await;
    };

    if cancelled {
        drop(file);
        let _ = fs::remove_file(&part_path);
        let _ = fs::remove_file(&meta_path);
        let done = FileTransferDone {
            ok: false,
            bytes_transferred: written,
            sha256: String::new(),
            message: "上传已取消并清理暂存文件".to_string(),
        };
        let _ = write_frame(&mut stream, &done, &mut wbuf).await;
        return;
    }

    let _ = file.sync_all();
    drop(file);

    if init.total_bytes > 0 && written != init.total_bytes {
        let done = FileTransferDone {
            ok: false,
            bytes_transferred: written,
            sha256: String::new(),
            message: format!("上传总字节不匹配: 期望 {} 实际 {written}", init.total_bytes),
        };
        let _ = write_frame(&mut stream, &done, &mut wbuf).await;
        return;
    }

    let (actual_sha, _) = match sha256_hex_file(&part_path) {
        Ok(res) => res,
        Err(err) => {
            let done = FileTransferDone {
                ok: false,
                bytes_transferred: written,
                sha256: String::new(),
                message: err,
            };
            let _ = write_frame(&mut stream, &done, &mut wbuf).await;
            return;
        }
    };

    if !init.expected_sha256.is_empty() && actual_sha != init.expected_sha256 {
        let _ = fs::remove_file(&part_path);
        let _ = fs::remove_file(&meta_path);
        let done = FileTransferDone {
            ok: false,
            bytes_transferred: written,
            sha256: actual_sha,
            message: "SHA-256 校验失败，已清理损坏暂存文件".to_string(),
        };
        let _ = write_frame(&mut stream, &done, &mut wbuf).await;
        return;
    }

    if let Some(parent) = target.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        let done = FileTransferDone {
            ok: false,
            bytes_transferred: written,
            sha256: actual_sha,
            message: format!("创建目标目录失败: {err}"),
        };
        let _ = write_frame(&mut stream, &done, &mut wbuf).await;
        return;
    }

    if let Err(err) = fs::rename(&part_path, target) {
        let done = FileTransferDone {
            ok: false,
            bytes_transferred: written,
            sha256: actual_sha,
            message: format!("原子替换目标文件失败: {err}"),
        };
        let _ = write_frame(&mut stream, &done, &mut wbuf).await;
        return;
    }
    let _ = fs::remove_file(&meta_path);

    events.record(
        "file_upload",
        &init.workspace_root,
        format!("上传 {} ({written} bytes)", init.rel_path),
    );
    let done = FileTransferDone {
        ok: true,
        bytes_transferred: written,
        sha256: actual_sha,
        message: "上传并校验完成".to_string(),
    };
    let _ = write_frame(&mut stream, &done, &mut wbuf).await;
}

async fn handle_download_stream(
    mut stream: MuxStream,
    target: &Path,
    init: FileTransferInitReq,
    events: &EventLog,
    gate: &Arc<PriorityGate>,
    mut wbuf: Vec<u8>,
) {
    if !target.is_file() {
        let deny = FileTransferInitResp {
            accepted: false,
            resume_offset: 0,
            total_bytes: 0,
            sha256: String::new(),
            error_message: format!("下载源文件不存在: {}", init.rel_path),
        };
        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
        return;
    }

    let (file_sha, total_bytes) = match sha256_hex_file(target) {
        Ok(res) => res,
        Err(err) => {
            let deny = FileTransferInitResp {
                accepted: false,
                resume_offset: 0,
                total_bytes: 0,
                sha256: String::new(),
                error_message: err,
            };
            let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
            return;
        }
    };

    let start_offset = init.resume_offset.min(total_bytes);
    let mut file = match File::open(target) {
        Ok(f) => f,
        Err(err) => {
            let deny = FileTransferInitResp {
                accepted: false,
                resume_offset: 0,
                total_bytes: 0,
                sha256: String::new(),
                error_message: format!("打开下载文件失败: {err}"),
            };
            let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
            return;
        }
    };
    if file.seek(SeekFrom::Start(start_offset)).is_err() {
        let deny = FileTransferInitResp {
            accepted: false,
            resume_offset: 0,
            total_bytes: 0,
            sha256: String::new(),
            error_message: "定位下载偏移失败".to_string(),
        };
        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
        return;
    }

    let init_resp = FileTransferInitResp {
        accepted: true,
        resume_offset: start_offset,
        total_bytes,
        sha256: file_sha.clone(),
        error_message: String::new(),
    };
    if write_frame(&mut stream, &init_resp, &mut wbuf)
        .await
        .is_err()
    {
        return;
    }

    let chunk_size = if init.chunk_size == 0 {
        DEFAULT_CHUNK_SIZE
    } else {
        (init.chunk_size as usize).clamp(MIN_CHUNK_SIZE, MAX_CHUNK_SIZE)
    };
    let mut buf = vec![0u8; chunk_size];
    let mut offset = start_offset;

    loop {
        gate.yield_for_high().await;

        let n = match file.read(&mut buf) {
            Ok(n) => n,
            Err(err) => {
                let done = FileTransferDone {
                    ok: false,
                    bytes_transferred: offset,
                    sha256: file_sha,
                    message: format!("读取下载分片失败: {err}"),
                };
                let _ = write_frame(&mut stream, &done, &mut wbuf).await;
                return;
            }
        };

        let eof = n == 0 || offset + n as u64 >= total_bytes;
        let frame = FileTransferChunk {
            offset,
            data: buf[..n].to_vec(),
            eof,
            cancel: false,
        };
        if write_frame(&mut stream, &frame, &mut wbuf).await.is_err() {
            return;
        }
        offset += n as u64;
        tokio::task::yield_now().await;

        if eof {
            break;
        }
    }

    events.record(
        "file_download",
        &init.workspace_root,
        format!("下载 {} ({offset} bytes)", init.rel_path),
    );
    let done = FileTransferDone {
        ok: true,
        bytes_transferred: offset,
        sha256: file_sha,
        message: "下载完成".to_string(),
    };
    let _ = write_frame(&mut stream, &done, &mut wbuf).await;
}
