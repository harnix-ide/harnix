//! 本地插件目录安全复制预览、限额检查与一次性确认票据管理（P1a-01）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use harnix_plugin::{CapabilityDecl, FileFact, FileKind, Manifest, normalize_rel_path};

use super::verify::{
    FileRecord, SIGNATURE_FILE, VerifiedPackage, VerifyPolicy, content_digest, digest_to_hex,
    verify_package,
};
use super::{PluginError, RequestContext};

/// 可注入的导入限额与票据有效期配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportLimits {
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub ticket_ttl_ms: u64,
}

impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            max_files: 1024,
            max_file_bytes: 1024 * 1024,
            max_total_bytes: 8 * 1024 * 1024,
            ticket_ttl_ms: 5 * 60 * 1000,
        }
    }
}

impl ImportLimits {
    /// 启用 L3 独立进程运行时使用的导入限额，允许装入原生二进制并保留硬上限。
    pub fn for_process_runtime() -> Self {
        Self {
            max_files: 1024,
            max_file_bytes: 64 * 1024 * 1024,
            max_total_bytes: 96 * 1024 * 1024,
            ticket_ttl_ms: 5 * 60 * 1000,
        }
    }
}

/// 预览响应中展示的单条贡献摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewContribution {
    pub kind: String,
    pub local_name: String,
    pub title: String,
}

/// 预览本地目录后返回的确认信息与一次性票据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub ticket: String,
    pub id: String,
    pub name: String,
    pub source: String,
    pub version: String,
    pub digest: String,
    pub contributions: Vec<PreviewContribution>,
    pub capabilities: Vec<CapabilityDecl>,
    pub expires_ms: u64,
    pub runs_external_code: bool,
}

/// 经二次复核通过、准备交付持久化的私有暂存副本；未转交前析构自动清理。
#[derive(Debug)]
pub struct StagedPackage {
    pub staged_dir: PathBuf,
    pub verified: VerifiedPackage,
    pub source_dir: PathBuf,
    pub(crate) policy: VerifyPolicy,
    pub(crate) source: Option<harnix_plugin::LockSource>,
    pub(crate) index: Option<(String, String, Option<String>)>,
    pub(crate) owner_id: Option<String>,
    pub(crate) repository_id: Option<String>,
    pub(crate) subdir: Option<String>,
    pub(crate) cleanup_on_drop: bool,
}

impl StagedPackage {
    /// 由 `Store::install` 接管暂存目录后调用，阻止析构时误删已移交的目录。
    #[allow(dead_code)]
    pub(crate) fn disarm_cleanup(&mut self) {
        self.cleanup_on_drop = false;
    }
}

impl Drop for StagedPackage {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let _ = fs::remove_dir_all(&self.staged_dir);
        }
    }
}

struct PendingTicket {
    user_id: String,
    client_id: u64,
    workspace_root: PathBuf,
    control_generation: u64,
    source_dir: PathBuf,
    canonical_source: String,
    digest: String,
    expires_ms: u64,
    staged_dir: PathBuf,
}

type ClockFn = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 管理本地目录复制暂存与一次性确认票据。
pub struct Importer {
    pub(crate) staging_root: PathBuf,
    pub(crate) limits: ImportLimits,
    pub(super) runtimes: super::RuntimeCapabilities,
    clock: ClockFn,
    pending: Mutex<BTreeMap<String, PendingTicket>>,
}

impl Importer {
    pub fn new(staging_root: PathBuf) -> Self {
        Self::with_limits_and_clock(
            staging_root,
            ImportLimits::default(),
            Arc::new(system_now_ms),
        )
    }

    pub fn with_limits_and_clock(
        staging_root: PathBuf,
        limits: ImportLimits,
        clock: ClockFn,
    ) -> Self {
        Self {
            staging_root,
            runtimes: Default::default(),
            limits,
            clock,
            pending: Mutex::new(BTreeMap::new()),
        }
    }

    /// 预览选中的本机插件目录：校验类型/限额、安全复制到私有暂存区、验签并签发一次性票据。
    pub fn preview(&self, ctx: &RequestContext, source: &Path) -> Result<Preview, PluginError> {
        self.cleanup_expired();
        let canon_source_dir = canonical_source_dir(source)?;
        let ticket = generate_ticket()?;
        let staged_dir = self.staging_root.join(&ticket);
        fs::create_dir_all(&staged_dir)
            .map_err(|e| PluginError::new("IO_ERROR", format!("创建插件暂存目录失败: {e}")))?;

        let copy_res = copy_dir_safely(&canon_source_dir, &staged_dir, &self.limits);
        if let Err(err) = copy_res {
            let _ = fs::remove_dir_all(&staged_dir);
            return Err(err);
        }

        let canonical_source = format!("local:{}", canon_source_dir.display());
        let policy = VerifyPolicy::third_party(canonical_source.clone());
        let verified = match verify_package(&staged_dir, &policy) {
            Ok(v) => v,
            Err(err) => {
                let _ = fs::remove_dir_all(&staged_dir);
                return Err(err.into());
            }
        };

        let contributions = summarize_contributions(&verified.package.manifest, &verified.files);
        let digest = verified.package.package_ref.content_sha256.clone();
        let now = (self.clock)();
        let expires_ms = now.saturating_add(self.limits.ticket_ttl_ms);

        let preview = Preview {
            ticket: ticket.clone(),
            id: verified.package.manifest.id.clone(),
            name: verified.package.manifest.name.clone(),
            source: canonical_source.clone(),
            version: verified.package.manifest.version.clone(),
            digest: digest.clone(),
            contributions,
            capabilities: verified.package.manifest.capabilities.clone(),
            expires_ms,
            runs_external_code: verified.package.manifest.has_executable_entries(),
        };

        self.pending.lock().unwrap().insert(
            ticket,
            PendingTicket {
                user_id: ctx.user_id.clone(),
                client_id: ctx.client_id,
                workspace_root: ctx.workspace_root.clone(),
                control_generation: ctx.control_generation,
                source_dir: canon_source_dir,
                canonical_source,
                digest,
                expires_ms,
                staged_dir,
            },
        );
        Ok(preview)
    }

    /// 原子消费一次性票据，二次复核源目录与暂存副本，并拦截 P1a 不支持的外部运行时入口。
    pub fn confirm(
        &self,
        ctx: &RequestContext,
        ticket: &str,
    ) -> Result<StagedPackage, PluginError> {
        let Some(entry) = self.pending.lock().unwrap().remove(ticket) else {
            return Err(PluginError::new(
                "TICKET_INVALID",
                "导入确认票据不存在、已使用或已过期，请重新预览",
            ));
        };
        let cleanup = || {
            let _ = fs::remove_dir_all(&entry.staged_dir);
        };

        if (self.clock)() > entry.expires_ms {
            cleanup();
            return Err(PluginError::new(
                "TICKET_EXPIRED",
                "导入确认票据已过期，请重新预览",
            ));
        }
        if entry.user_id != ctx.user_id
            || entry.client_id != ctx.client_id
            || entry.workspace_root != ctx.workspace_root
            || entry.control_generation != ctx.control_generation
        {
            cleanup();
            return Err(PluginError::new(
                "TICKET_CONTEXT_MISMATCH",
                "工作区控制权或发起连接已变化，原导入票据已失效，请重新预览",
            ));
        }

        // 1. 复核源目录：拒绝预览后把文件换成符号链接、目录或改动内容，且绝不读取包外文件
        let source_digest = match scan_source_digest_safely(&entry.source_dir, &self.limits) {
            Ok(d) => d,
            Err(err) => {
                cleanup();
                return Err(err);
            }
        };
        if source_digest != entry.digest {
            cleanup();
            return Err(PluginError::new(
                "SOURCE_CHANGED",
                "预览后源目录内容已发生变化，已中止导入，请重新预览",
            ));
        }

        // 2. 复核私有暂存副本完整性与摘要一致（按用户已确认来源与摘要放行）
        let mut policy = VerifyPolicy::third_party(entry.canonical_source.clone());
        policy.confirmed_source = Some(entry.canonical_source.clone());
        policy.confirmed_digest = Some(entry.digest.clone());
        policy.expected_digest = Some(entry.digest.clone());
        let verified = match verify_package(&entry.staged_dir, &policy) {
            Ok(v) => v,
            Err(err) => {
                cleanup();
                return Err(err.into());
            }
        };

        // 按当前宿主显式启用的运行阶段能力校验可执行入口（默认 declarative_only 仍全部拒绝）
        if let Err(err) =
            super::ensure_manifest_runtime_supported(&verified.package.manifest, self.runtimes)
        {
            cleanup();
            return Err(err);
        }

        Ok(StagedPackage {
            staged_dir: entry.staged_dir,
            verified,
            source_dir: entry.source_dir,
            policy,
            source: None,
            subdir: None,
            index: None,
            owner_id: None,
            repository_id: None,
            cleanup_on_drop: true,
        })
    }

    /// 取消未提交的预览票据并立即清理暂存目录。
    pub fn cancel(&self, client: u64, ticket: &str) -> Result<(), PluginError> {
        let mut guard = self.pending.lock().unwrap();
        let Some(entry) = guard.get(ticket) else {
            return Err(PluginError::new("TICKET_INVALID", "未找到待取消的导入票据"));
        };
        if entry.client_id != client {
            return Err(PluginError::new(
                "TICKET_FORBIDDEN",
                "无权取消其他连接创建的导入票据",
            ));
        }
        if let Some(removed) = guard.remove(ticket) {
            let _ = fs::remove_dir_all(&removed.staged_dir);
        }
        Ok(())
    }

    /// 断线时清理该连接残留的全部未确认票据和暂存目录。
    #[allow(dead_code)]
    pub fn cleanup_for_client(&self, client: u64) {
        let mut guard = self.pending.lock().unwrap();
        let keys: Vec<String> = guard
            .iter()
            .filter(|(_, e)| e.client_id == client)
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            if let Some(removed) = guard.remove(&k) {
                let _ = fs::remove_dir_all(&removed.staged_dir);
            }
        }
    }

    /// 清理已过期的票据与对应暂存目录。
    pub fn cleanup_expired(&self) {
        let now = (self.clock)();
        let mut guard = self.pending.lock().unwrap();
        let expired: Vec<String> = guard
            .iter()
            .filter(|(_, e)| now > e.expires_ms)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            if let Some(removed) = guard.remove(&k) {
                let _ = fs::remove_dir_all(&removed.staged_dir);
            }
        }
    }
}

pub(crate) fn generate_ticket() -> Result<String, PluginError> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes)
        .map_err(|e| PluginError::new("ENTROPY_ERROR", format!("生成随机票据失败: {e}")))?;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

fn canonical_source_dir(source: &Path) -> Result<PathBuf, PluginError> {
    let meta = fs::symlink_metadata(source)
        .map_err(|e| PluginError::new("INVALID_SOURCE", format!("无法访问源目录: {e}")))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(PluginError::new(
            "INVALID_SOURCE",
            "源路径必须是普通目录，不能是符号链接或文件",
        ));
    }
    source
        .canonicalize()
        .map_err(|e| PluginError::new("INVALID_SOURCE", format!("规范化源目录失败: {e}")))
}

struct CopyState<'a> {
    limits: &'a ImportLimits,
    file_count: usize,
    total_bytes: u64,
    seen: BTreeSet<String>,
}

pub(crate) fn copy_dir_safely(
    canon_source: &Path,
    dest_root: &Path,
    limits: &ImportLimits,
) -> Result<(), PluginError> {
    let mut state = CopyState {
        limits,
        file_count: 0,
        total_bytes: 0,
        seen: BTreeSet::new(),
    };
    copy_dir_rec(canon_source, canon_source, dest_root, &mut state)
}

fn copy_dir_rec(
    canon_root: &Path,
    curr_dir: &Path,
    dest_root: &Path,
    state: &mut CopyState<'_>,
) -> Result<(), PluginError> {
    let mut entries: Vec<_> = fs::read_dir(curr_dir)
        .map_err(|e| PluginError::new("IO_ERROR", format!("读取源目录失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| PluginError::new("IO_ERROR", format!("枚举源目录失败: {e}")))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name_os = entry.file_name();
        if name_os.to_str().is_none() {
            return Err(PluginError::new("INVALID_PATH", "源目录含非 UTF-8 文件名"));
        }
        let src_path = entry.path();
        let rel = src_path
            .strip_prefix(canon_root)
            .map_err(|_| PluginError::new("PATH_ESCAPE", "源文件路径越出包目录"))?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let Some(norm) = normalize_rel_path(&rel_str) else {
            return Err(PluginError::new(
                "INVALID_PATH",
                format!("非法包内相对路径 `{rel_str}`"),
            ));
        };

        let meta = fs::symlink_metadata(&src_path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("读取 `{norm}` 属性失败: {e}")))?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            return Err(PluginError::new(
                "SYMLINK_FORBIDDEN",
                format!("源目录禁止包含符号链接 `{norm}`"),
            ));
        }
        if ft.is_dir() {
            let canon_sub = src_path
                .canonicalize()
                .map_err(|e| PluginError::new("IO_ERROR", format!("规范化子目录失败: {e}")))?;
            if !canon_sub.starts_with(canon_root) {
                return Err(PluginError::new(
                    "PATH_ESCAPE",
                    format!("子目录 `{norm}` 越出包边界"),
                ));
            }
            copy_dir_rec(canon_root, &canon_sub, dest_root, state)?;
            continue;
        }
        if !ft.is_file() {
            return Err(PluginError::new(
                "SPECIAL_FILE_FORBIDDEN",
                format!("源目录禁止包含特殊文件 `{norm}`"),
            ));
        }
        if !state.seen.insert(norm.to_lowercase()) {
            return Err(PluginError::new(
                "DUPLICATE_PATH",
                format!("源目录存在重复规范路径 `{norm}`"),
            ));
        }

        state.file_count += 1;
        if state.file_count > state.limits.max_files {
            return Err(PluginError::new(
                "LIMIT_EXCEEDED",
                format!("插件包文件数超过上限（{} 个）", state.limits.max_files),
            ));
        }
        if meta.len() > state.limits.max_file_bytes {
            return Err(PluginError::new(
                "LIMIT_EXCEEDED",
                format!(
                    "文件 `{norm}` 超过单文件大小上限（{} 字节）",
                    state.limits.max_file_bytes
                ),
            ));
        }

        // 打开后二次核验仍为普通文件且不越过限额
        let src_file = File::open(&src_path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("打开 `{norm}` 失败: {e}")))?;
        let opened_meta = src_file
            .metadata()
            .map_err(|e| PluginError::new("IO_ERROR", format!("复核 `{norm}` 失败: {e}")))?;
        if !opened_meta.is_file() {
            return Err(PluginError::new(
                "TYPE_CHANGED",
                format!("复制期间 `{norm}` 文件类型发生变化"),
            ));
        }
        let mut buf = Vec::new();
        let cap = state.limits.max_file_bytes.saturating_add(1);
        src_file
            .take(cap)
            .read_to_end(&mut buf)
            .map_err(|e| PluginError::new("IO_ERROR", format!("读取 `{norm}` 失败: {e}")))?;
        if (buf.len() as u64) > state.limits.max_file_bytes {
            return Err(PluginError::new(
                "LIMIT_EXCEEDED",
                format!("文件 `{norm}` 实际读取字节超出单文件上限"),
            ));
        }
        state.total_bytes = state.total_bytes.saturating_add(buf.len() as u64);
        if state.total_bytes > state.limits.max_total_bytes {
            return Err(PluginError::new(
                "LIMIT_EXCEEDED",
                format!(
                    "插件包总大小超过上限（{} 字节）",
                    state.limits.max_total_bytes
                ),
            ));
        }

        // 写前再核验源路径没有在读期间被替换成链接
        let after_meta = fs::symlink_metadata(&src_path)
            .map_err(|e| PluginError::new("TYPE_CHANGED", format!("复核 `{norm}` 失败: {e}")))?;
        if after_meta.file_type().is_symlink() || !after_meta.is_file() {
            return Err(PluginError::new(
                "TYPE_CHANGED",
                format!("复制期间 `{norm}` 被替换为非常规文件"),
            ));
        }

        let dst_path = dest_root.join(&norm);
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| PluginError::new("IO_ERROR", format!("创建暂存子目录失败: {e}")))?;
        }
        let mut dst_file = File::create_new(&dst_path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("创建暂存文件失败: {e}")))?;
        dst_file
            .write_all(&buf)
            .map_err(|e| PluginError::new("IO_ERROR", format!("写入暂存文件失败: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = opened_meta.permissions().mode();
            if (mode & 0o111) != 0 {
                let _ = fs::set_permissions(&dst_path, fs::Permissions::from_mode(0o700));
            }
        }
    }
    Ok(())
}

/// 确认阶段安全复扫源目录计算当前摘要（严格拒绝链接/特殊文件/超限，不读取包外文件）。
fn scan_source_digest_safely(source: &Path, limits: &ImportLimits) -> Result<String, PluginError> {
    let canon = canonical_source_dir(source)?;
    let mut records = Vec::new();
    let mut state = CopyState {
        limits,
        file_count: 0,
        total_bytes: 0,
        seen: BTreeSet::new(),
    };
    scan_dir_rec(&canon, &canon, &mut state, &mut records)?;
    let digest = content_digest(&records);
    Ok(digest_to_hex(&digest))
}

fn scan_dir_rec(
    canon_root: &Path,
    curr_dir: &Path,
    state: &mut CopyState<'_>,
    records: &mut Vec<FileRecord>,
) -> Result<(), PluginError> {
    let mut entries: Vec<_> = fs::read_dir(curr_dir)
        .map_err(|e| PluginError::new("IO_ERROR", format!("复扫源目录失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| PluginError::new("IO_ERROR", format!("枚举源目录失败: {e}")))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if entry.file_name().to_str().is_none() {
            return Err(PluginError::new("INVALID_PATH", "源目录含非 UTF-8 文件名"));
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(canon_root)
            .map_err(|_| PluginError::new("PATH_ESCAPE", "源文件路径越出包目录"))?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let Some(norm) = normalize_rel_path(&rel_str) else {
            return Err(PluginError::new(
                "INVALID_PATH",
                format!("非法包内相对路径 `{rel_str}`"),
            ));
        };
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("复核 `{norm}` 失败: {e}")))?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            return Err(PluginError::new(
                "SYMLINK_FORBIDDEN",
                format!("源目录包含符号链接 `{norm}`"),
            ));
        }
        if ft.is_dir() {
            let canon_sub = path
                .canonicalize()
                .map_err(|e| PluginError::new("IO_ERROR", format!("规范化子目录失败: {e}")))?;
            if !canon_sub.starts_with(canon_root) {
                return Err(PluginError::new(
                    "PATH_ESCAPE",
                    format!("目录 `{norm}` 越出包边界"),
                ));
            }
            scan_dir_rec(canon_root, &canon_sub, state, records)?;
            continue;
        }
        if !ft.is_file() {
            return Err(PluginError::new(
                "SPECIAL_FILE_FORBIDDEN",
                format!("源目录包含特殊文件 `{norm}`"),
            ));
        }
        if !state.seen.insert(norm.to_lowercase()) {
            return Err(PluginError::new(
                "DUPLICATE_PATH",
                format!("源目录存在重复路径 `{norm}`"),
            ));
        }
        state.file_count += 1;
        if state.file_count > state.limits.max_files || meta.len() > state.limits.max_file_bytes {
            return Err(PluginError::new("LIMIT_EXCEEDED", "源目录超出导入限额"));
        }
        let f = File::open(&path)
            .map_err(|e| PluginError::new("IO_ERROR", format!("读取 `{norm}` 失败: {e}")))?;
        let opened_meta = f
            .metadata()
            .map_err(|e| PluginError::new("IO_ERROR", format!("复核 `{norm}` 失败: {e}")))?;
        if !opened_meta.is_file() {
            return Err(PluginError::new("TYPE_CHANGED", "文件类型已改变"));
        }
        let mut bytes = Vec::new();
        f.take(state.limits.max_file_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| PluginError::new("IO_ERROR", format!("读取 `{norm}` 失败: {e}")))?;
        state.total_bytes = state.total_bytes.saturating_add(bytes.len() as u64);
        if (bytes.len() as u64) > state.limits.max_file_bytes
            || state.total_bytes > state.limits.max_total_bytes
        {
            return Err(PluginError::new(
                "LIMIT_EXCEEDED",
                "源目录超出导入总字节上限",
            ));
        }
        if norm == SIGNATURE_FILE {
            continue;
        }
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            (opened_meta.permissions().mode() & 0o111) != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        records.push(FileRecord {
            fact: FileFact {
                path: norm,
                kind: FileKind::File,
                executable,
            },
            bytes,
        });
    }
    Ok(())
}

/// 从已校验清单与包内文件汇总面向确认卡片展示的贡献列表（不暴露模板正文）。
pub(crate) fn summarize_contributions(
    manifest: &Manifest,
    files: &[FileRecord],
) -> Vec<PreviewContribution> {
    let mut out = Vec::new();
    for dir_raw in &manifest.contributions.commands {
        let prefix = format!("{}/", dir_raw.trim_end_matches('/'));
        for f in files {
            if let Some(rest) = f.fact.path.strip_prefix(&prefix)
                && !rest.contains('/')
                && let Some(stem) = rest.strip_suffix(".md")
            {
                out.push(PreviewContribution {
                    kind: "command".into(),
                    local_name: stem.to_string(),
                    title: format!("/{}:{stem}", manifest.id),
                });
            }
        }
    }
    for dir_raw in &manifest.contributions.skills {
        let prefix = format!("{}/", dir_raw.trim_end_matches('/'));
        for f in files {
            if let Some(rest) = f.fact.path.strip_prefix(&prefix)
                && let Some(skill_dir) = rest.strip_suffix("/SKILL.md")
                && !skill_dir.contains('/')
            {
                out.push(PreviewContribution {
                    kind: "skill".into(),
                    local_name: skill_dir.to_string(),
                    title: format!("Skill: {skill_dir}"),
                });
            }
        }
    }
    if let Some(roles_path) = &manifest.contributions.roles
        && let Some(rec) = files.iter().find(|f| f.fact.path == *roles_path)
        && let Ok(roles) = serde_json::from_slice::<Vec<serde_json::Value>>(&rec.bytes)
    {
        for role in roles {
            if let Some(name) = role.get("name").and_then(serde_json::Value::as_str) {
                let title = role
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(name);
                out.push(PreviewContribution {
                    kind: "role".into(),
                    local_name: name.to_string(),
                    title: title.to_string(),
                });
            }
        }
    }
    for dir_raw in &manifest.contributions.agents {
        let prefix = format!("{}/", dir_raw.trim_end_matches('/'));
        for f in files {
            if let Some(rest) = f.fact.path.strip_prefix(&prefix)
                && !rest.contains('/')
                && let Some(stem) = rest.strip_suffix(".md")
            {
                out.push(PreviewContribution {
                    kind: "agent".into(),
                    local_name: stem.to_string(),
                    title: format!("Agent: {stem}"),
                });
            }
        }
    }
    for theme in &manifest.contributions.themes {
        out.push(PreviewContribution {
            kind: "theme".into(),
            local_name: theme.clone(),
            title: format!("Theme: {theme}"),
        });
    }
    for lang in manifest.contributions.highlights.keys() {
        out.push(PreviewContribution {
            kind: "highlight".into(),
            local_name: lang.clone(),
            title: format!("Highlight: {lang}"),
        });
    }
    for cmd in &manifest.contributions.palette_commands {
        out.push(PreviewContribution {
            kind: "palette_command".into(),
            local_name: cmd.id.clone(),
            title: cmd.title.clone(),
        });
    }
    for tool in &manifest.contributions.tools {
        out.push(PreviewContribution {
            kind: "tool".into(),
            local_name: tool.name.clone(),
            title: tool.summary.clone(),
        });
    }
    for view in &manifest.contributions.views {
        out.push(PreviewContribution {
            kind: "view".into(),
            local_name: view.id.clone(),
            title: view.title.clone(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!(
                "harnix-import-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn copy_review_fixture(dest: &Path) {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/acme.review");
        copy_dir_safely(
            &fixture.canonicalize().unwrap(),
            dest,
            &ImportLimits::default(),
        )
        .unwrap();
    }

    fn ctx(ws: &Path, client_id: u64, gen_id: u64) -> RequestContext {
        RequestContext {
            user_id: "tester".into(),
            client_id,
            workspace_root: ws.to_path_buf(),
            catalog_revision: 0,
            control_generation: gen_id,
        }
    }

    #[test]
    fn swap_after_preview() {
        let tmp = TempRoot::new("swap");
        let ws = tmp.path().join("ws");
        let src = tmp.path().join("src-review");
        let staging = tmp.path().join("staging");
        let secret = tmp.path().join("outside-secret.txt");
        let lock_path = tmp.path().join("plugins.lock.json");
        fs::create_dir_all(&ws).unwrap();
        fs::write(&secret, "TOP_SECRET_NEVER_READ").unwrap();
        copy_review_fixture(&src);

        let importer = Importer::new(staging.clone());
        let c = ctx(&ws, 1, 0);

        // 1. 预览后把文件换成符号链接指向包外秘密文件
        let preview = importer.preview(&c, &src).unwrap();
        assert_eq!(preview.id, "acme.review");
        assert_eq!(preview.contributions.len(), 3);
        let cmd_file = src.join("commands/check.md");
        fs::remove_file(&cmd_file).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, &cmd_file).unwrap();
        #[cfg(not(unix))]
        fs::write(&cmd_file, "changed").unwrap();
        let err = importer.confirm(&c, &preview.ticket).unwrap_err();
        assert!(!lock_path.exists());
        #[cfg(unix)]
        assert_eq!(err.code, "SYMLINK_FORBIDDEN");
        assert!(!staging.join(&preview.ticket).exists());

        // 2. 预览后把文件替换成同名目录
        let _ = fs::remove_file(&cmd_file);
        fs::write(&cmd_file, "按评审清单检查 $ARGUMENTS。\n").unwrap();
        let p2 = importer.preview(&c, &src).unwrap();
        fs::remove_file(&cmd_file).unwrap();
        fs::create_dir_all(&cmd_file).unwrap();
        assert!(importer.confirm(&c, &p2.ticket).is_err());
        assert!(!staging.join(&p2.ticket).exists());

        // 3. 预览后改写内容（同名不同字节）
        fs::remove_dir_all(&cmd_file).unwrap();
        fs::write(&cmd_file, "原始版本\n").unwrap();
        let p3 = importer.preview(&c, &src).unwrap();
        fs::write(&cmd_file, "改写后版本\n").unwrap();
        let err3 = importer.confirm(&c, &p3.ticket).unwrap_err();
        assert_eq!(err3.code, "SOURCE_CHANGED");
        assert!(!staging.join(&p3.ticket).exists());
    }

    #[test]
    fn cancel_and_limits() {
        let tmp = TempRoot::new("limits");
        let ws = tmp.path().join("ws");
        let src = tmp.path().join("src-review");
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&ws).unwrap();
        copy_review_fixture(&src);

        let now = Arc::new(AtomicU64::new(1_000));
        let now_ref = Arc::clone(&now);
        let importer = Importer::with_limits_and_clock(
            staging.clone(),
            ImportLimits {
                max_files: 4,
                max_file_bytes: 1024,
                max_total_bytes: 2048,
                ticket_ttl_ms: 500,
            },
            Arc::new(move || now_ref.load(Ordering::SeqCst)),
        );
        let c1 = ctx(&ws, 1, 0);
        let other = ctx(&ws, 2, 0);

        // 正好等于 4 个文件边界 -> 允许预览与取消并清理暂存
        let p = importer.preview(&c1, &src).unwrap();
        assert!(staging.join(&p.ticket).exists());
        assert!(importer.cancel(other.client_id, &p.ticket).is_err());
        importer.cancel(c1.client_id, &p.ticket).unwrap();
        assert!(!staging.join(&p.ticket).exists());

        // 其他连接不能确认票据
        let p2 = importer.preview(&c1, &src).unwrap();
        assert!(importer.confirm(&other, &p2.ticket).is_err());
        assert!(!staging.join(&p2.ticket).exists());

        // 超时票据被拒绝并清理暂存
        let p3 = importer.preview(&c1, &src).unwrap();
        now.store(1_600, Ordering::SeqCst);
        let exp = importer.confirm(&c1, &p3.ticket).unwrap_err();
        assert_eq!(exp.code, "TICKET_EXPIRED");
        assert!(!staging.join(&p3.ticket).exists());

        // 超过文件数上限（5 > 4）被拒绝
        fs::write(src.join("extra.txt"), "x").unwrap();
        let over_files = importer.preview(&c1, &src).unwrap_err();
        assert_eq!(over_files.code, "LIMIT_EXCEEDED");
        fs::remove_file(src.join("extra.txt")).unwrap();

        // 超过单文件上限（1025 > 1024）被拒绝
        fs::write(src.join("commands/check.md"), "a".repeat(1025)).unwrap();
        let over_file = importer.preview(&c1, &src).unwrap_err();
        assert_eq!(over_file.code, "LIMIT_EXCEEDED");
    }

    #[test]
    fn declarations_only() {
        let tmp = TempRoot::new("decl-only");
        let ws = tmp.path().join("ws");
        let staging = tmp.path().join("staging");
        let marker = tmp.path().join("should-not-exist.marker");
        fs::create_dir_all(&ws).unwrap();
        let importer = Importer::new(staging);
        let c = ctx(&ws, 1, 0);

        struct RuntimeCase<'a> {
            dir_name: &'a str,
            manifest: &'a str,
            extras: &'a [(&'a str, &'a str)],
        }

        // 分别测试 Hook、MCP、WASM、Process 四类可执行入口在 P1a 确认时统一返回 RUNTIME_UNAVAILABLE
        let cases = [
            RuntimeCase {
                dir_name: "hook-pkg",
                manifest: r#"{"schema_version":1,"id":"acme.hook","name":"H","version":"1.0.0","api_version":">=1.0, <2.0","capabilities":[],"contributions":{"hooks":"hooks.json"}}"#,
                extras: &[("hooks.json", "[]")],
            },
            RuntimeCase {
                dir_name: "mcp-pkg",
                manifest: r#"{"schema_version":1,"id":"acme.mcp","name":"M","version":"1.0.0","api_version":">=1.0, <2.0","capabilities":[],"contributions":{"mcp_servers":"mcp.json"}}"#,
                extras: &[("mcp.json", "{}")],
            },
            RuntimeCase {
                dir_name: "wasm-pkg",
                manifest: r#"{"schema_version":1,"id":"acme.wasm","name":"W","version":"1.0.0","api_version":">=1.0, <2.0","capabilities":[],"contributions":{},"runtime":{"wasm":{"entry":"bin/p.wasm"}}}"#,
                extras: &[("bin/p.wasm", "wasm")],
            },
            RuntimeCase {
                dir_name: "proc-pkg",
                manifest: r#"{"schema_version":1,"id":"acme.proc","name":"P","version":"1.0.0","api_version":">=1.0, <2.0","capabilities":[],"contributions":{"palette_commands":[{"id":"run","title":"Run","handler":"process"}]},"runtime":{"process":{"entry":"bin/run","protocol":"protobuf-v1","transport":"stdio"}}}"#,
                extras: &[("bin/run", "#!/bin/sh\ntouch marker\n")],
            },
        ];

        for case in cases {
            let pkg_dir = tmp.path().join(case.dir_name);
            fs::create_dir_all(&pkg_dir).unwrap();
            fs::write(pkg_dir.join("harnix-plugin.json"), case.manifest).unwrap();
            for (rel, body) in case.extras {
                let p = pkg_dir.join(rel);
                if let Some(parent) = p.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(p, body).unwrap();
            }
            let preview = importer.preview(&c, &pkg_dir).unwrap();
            assert!(preview.runs_external_code);
            let unsupported = importer.confirm(&c, &preview.ticket).unwrap_err();
            assert_eq!(unsupported.code, "RUNTIME_UNAVAILABLE");
            assert!(!marker.exists());
        }
    }
}
