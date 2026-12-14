//! 共用的 `DocumentBackend` 抽象与本地磁盘安全读写实现（FR-A17 / FR-A18）。
//!
//! 覆盖：编码识别（UTF-8 / UTF-8 BOM / UTF-16 LE/BE BOM）、二进制拒绝、
//! 断链符号链接检测、保留符号链接原子的写盘以及保存前磁盘 SHA-256 冲突检测。

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// 文本编码类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16LeBom,
    Utf16BeBom,
}

/// 文本行尾风格。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
}

/// 文件打开时的编码、行尾与磁盘哈希元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedMeta {
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    pub disk_sha256: String,
    pub total_bytes: u64,
}

/// 后端打开文件返回的载荷：要么直接返回内存全文，要么走流式文件描述符打开。
#[derive(Debug)]
pub enum OpenPayload {
    InMemory {
        text: String,
        meta: LoadedMeta,
    },
    StreamingUtf8 {
        resolved_path: PathBuf,
        meta: LoadedMeta,
    },
}

/// 检查磁盘外部变动的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalChangeState {
    Unchanged,
    CleanReload { text: String, meta: LoadedMeta },
    DirtyConflict { disk_sha256: String },
}

/// 打开文件失败原因。
#[derive(Debug)]
pub enum OpenError {
    BinaryFile,
    DanglingSymlink(PathBuf),
    InvalidUtf8NeedsEncoding,
    Io(io::Error),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BinaryFile => write!(f, "不是文本文件（疑似二进制内容）"),
            Self::DanglingSymlink(p) => write!(f, "符号链接目标不可达: {}", p.display()),
            Self::InvalidUtf8NeedsEncoding => {
                write!(f, "文件缺少 BOM 且不是合法 UTF-8，需选择编码")
            }
            Self::Io(err) => write!(f, "读取失败: {err}"),
        }
    }
}

impl std::error::Error for OpenError {}

impl From<io::Error> for OpenError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// 保存文件失败原因。
#[derive(Debug)]
pub enum SaveError {
    ExternalConflict {
        expected_sha256: String,
        actual_sha256: String,
    },
    Io(io::Error),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExternalConflict { .. } => {
                write!(f, "磁盘文件在打开后已被外部修改，需确认覆盖或重载")
            }
            Self::Io(err) => write!(f, "写入失败: {err}"),
        }
    }
}

impl std::error::Error for SaveError {}

impl From<io::Error> for SaveError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// 轻量模式与完整模式共用的后端抽象；M3 时远程端将提供基于协议的实现。
pub trait DocumentBackend {
    fn open_document(&self, path: &Path) -> Result<OpenPayload, OpenError>;

    fn save_atomic(
        &self,
        path: &Path,
        utf8_text: &str,
        encoding: TextEncoding,
        line_ending: LineEnding,
        expected_sha256: Option<&str>,
        force_overwrite: bool,
    ) -> Result<String, SaveError>;

    fn check_external_change(
        &self,
        path: &Path,
        known_sha256: &str,
        is_dirty: bool,
    ) -> Result<ExternalChangeState, OpenError>;
}

/// 本地磁盘后端（轻量模式及本地直开测试使用）。
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalDiskBackend;

const STREAM_THRESHOLD_BYTES: u64 = 1024 * 1024;

impl DocumentBackend for LocalDiskBackend {
    fn open_document(&self, path: &Path) -> Result<OpenPayload, OpenError> {
        let resolved_path = resolve_symlink_preserving_target(path)?;
        let meta = fs::metadata(&resolved_path)?;
        let total_bytes = meta.len();

        // 大于 1 MiB 先探查头部 BOM 与是否合法 UTF-8，确认是 UTF-8 文本后交由 EditorDocument 流式读取。
        if total_bytes > STREAM_THRESHOLD_BYTES {
            let mut f = File::open(&resolved_path)?;
            let mut head = vec![0u8; 64 * 1024];
            let n = f.read(&mut head)?;
            head.truncate(n);
            if !head.starts_with(&[0xFF, 0xFE])
                && !head.starts_with(&[0xFE, 0xFF])
                && !head.starts_with(&[0xEF, 0xBB, 0xBF])
            {
                if head.contains(&0) {
                    return Err(OpenError::BinaryFile);
                }
                if validate_utf8_prefix(&head).is_err() {
                    return Err(OpenError::InvalidUtf8NeedsEncoding);
                }
                let line_ending = detect_line_ending_bytes(&head);
                return Ok(OpenPayload::StreamingUtf8 {
                    resolved_path,
                    meta: LoadedMeta {
                        encoding: TextEncoding::Utf8,
                        line_ending,
                        disk_sha256: String::new(),
                        total_bytes,
                    },
                });
            }
        }

        let raw = fs::read(&resolved_path)?;
        let (text, encoding, line_ending) = decode_text_bytes(&raw)?;
        let disk_sha256 = compute_sha256_hex(&raw);
        Ok(OpenPayload::InMemory {
            text,
            meta: LoadedMeta {
                encoding,
                line_ending,
                disk_sha256,
                total_bytes,
            },
        })
    }

    fn save_atomic(
        &self,
        path: &Path,
        utf8_text: &str,
        encoding: TextEncoding,
        line_ending: LineEnding,
        expected_sha256: Option<&str>,
        force_overwrite: bool,
    ) -> Result<String, SaveError> {
        let target = resolve_write_target(path).map_err(|e| match e {
            OpenError::Io(err) => SaveError::Io(err),
            other => SaveError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                other.to_string(),
            )),
        })?;

        if !force_overwrite
            && let Some(expected) = expected_sha256
            && !expected.is_empty()
            && target.exists()
        {
            let actual = sha256_file(&target)?;
            if actual != expected {
                return Err(SaveError::ExternalConflict {
                    expected_sha256: expected.to_string(),
                    actual_sha256: actual,
                });
            }
        }

        let normalized = apply_line_ending(utf8_text, line_ending);
        let encoded = encode_text_bytes(&normalized, encoding);
        let new_sha256 = compute_sha256_hex(&encoded);

        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let file_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("harnix-file");
        let tmp = parent.join(format!(".{file_name}.harnix.tmp.{}", std::process::id()));
        fs::write(&tmp, &encoded)?;
        fs::rename(&tmp, &target)?;
        Ok(new_sha256)
    }

    fn check_external_change(
        &self,
        path: &Path,
        known_sha256: &str,
        is_dirty: bool,
    ) -> Result<ExternalChangeState, OpenError> {
        let resolved = resolve_symlink_preserving_target(path)?;
        let raw = fs::read(&resolved)?;
        let actual_sha256 = compute_sha256_hex(&raw);
        if !known_sha256.is_empty() && actual_sha256 == known_sha256 {
            return Ok(ExternalChangeState::Unchanged);
        }
        if is_dirty {
            return Ok(ExternalChangeState::DirtyConflict {
                disk_sha256: actual_sha256,
            });
        }
        let (text, encoding, line_ending) = decode_text_bytes(&raw)?;
        let total_bytes = raw.len() as u64;
        Ok(ExternalChangeState::CleanReload {
            text,
            meta: LoadedMeta {
                encoding,
                line_ending,
                disk_sha256: actual_sha256,
                total_bytes,
            },
        })
    }
}

/// 计算字节切片的小写十六进制 SHA-256 摘要。
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn resolve_symlink_preserving_target(path: &Path) -> Result<PathBuf, OpenError> {
    let link_meta = fs::symlink_metadata(path)?;
    if link_meta.file_type().is_symlink() {
        match fs::canonicalize(path) {
            Ok(target) => Ok(target),
            Err(_) => Err(OpenError::DanglingSymlink(path.to_path_buf())),
        }
    } else {
        Ok(path.to_path_buf())
    }
}

fn resolve_write_target(path: &Path) -> Result<PathBuf, OpenError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::canonicalize(path).map_err(|_| OpenError::DanglingSymlink(path.to_path_buf()))
        }
        Ok(_) => Ok(path.to_path_buf()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(err) => Err(OpenError::Io(err)),
    }
}

fn validate_utf8_prefix(bytes: &[u8]) -> Result<(), ()> {
    match std::str::from_utf8(bytes) {
        Ok(_) => Ok(()),
        Err(e) if e.error_len().is_none() => Ok(()),
        Err(_) => Err(()),
    }
}

/// 按 BOM 解码文本并记录原始行尾（注意 UTF-16 包含 `0x00` 字节，不能误判为二进制，FR-A18）。
pub fn decode_text_bytes(raw: &[u8]) -> Result<(String, TextEncoding, LineEnding), OpenError> {
    if let Some(rest) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        if rest.contains(&0) {
            return Err(OpenError::BinaryFile);
        }
        let s = std::str::from_utf8(rest).map_err(|_| OpenError::InvalidUtf8NeedsEncoding)?;
        let line_ending = detect_line_ending_str(s);
        return Ok((normalize_crlf_to_lf(s), TextEncoding::Utf8Bom, line_ending));
    }

    if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        if !rest.len().is_multiple_of(2) {
            return Err(OpenError::BinaryFile);
        }
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let s = String::from_utf16(&units).map_err(|_| OpenError::BinaryFile)?;
        let line_ending = detect_line_ending_str(&s);
        return Ok((
            normalize_crlf_to_lf(&s),
            TextEncoding::Utf16LeBom,
            line_ending,
        ));
    }

    if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        if !rest.len().is_multiple_of(2) {
            return Err(OpenError::BinaryFile);
        }
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        let s = String::from_utf16(&units).map_err(|_| OpenError::BinaryFile)?;
        let line_ending = detect_line_ending_str(&s);
        return Ok((
            normalize_crlf_to_lf(&s),
            TextEncoding::Utf16BeBom,
            line_ending,
        ));
    }

    if raw.contains(&0) {
        return Err(OpenError::BinaryFile);
    }
    let s = std::str::from_utf8(raw).map_err(|_| OpenError::InvalidUtf8NeedsEncoding)?;
    let line_ending = detect_line_ending_str(s);
    Ok((normalize_crlf_to_lf(s), TextEncoding::Utf8, line_ending))
}

/// 将内存 UTF-8（统一 LF）按原始编码写回磁盘字节。
pub fn encode_text_bytes(text: &str, encoding: TextEncoding) -> Vec<u8> {
    match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(3 + text.len());
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Utf16LeBom => {
            let mut out = vec![0xFF, 0xFE];
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
        TextEncoding::Utf16BeBom => {
            let mut out = vec![0xFE, 0xFF];
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            out
        }
    }
}

fn detect_line_ending_str(text: &str) -> LineEnding {
    if text.contains("\r\n") {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

fn detect_line_ending_bytes(bytes: &[u8]) -> LineEnding {
    if bytes.windows(2).any(|w| w == b"\r\n") {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

fn normalize_crlf_to_lf(s: &str) -> String {
    if s.contains("\r\n") {
        s.replace("\r\n", "\n")
    } else {
        s.to_owned()
    }
}

fn apply_line_ending(lf_text: &str, line_ending: LineEnding) -> String {
    match line_ending {
        LineEnding::Lf => lf_text.to_owned(),
        LineEnding::Crlf => {
            let stripped = lf_text.replace("\r\n", "\n");
            stripped.replace('\n', "\r\n")
        }
    }
}
