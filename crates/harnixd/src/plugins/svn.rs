//! 第一方 SVN 插件核心：`SvnBackend` 隔离、严格 `--xml` 解析、完整 Unified Diff、13 条 FR-D6 命令与写后核对。

use roxmltree::{Document, Node, ParsingOptions};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// SVN 探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnProbeInfo {
    pub binary: String,
    pub version_line: String,
}

/// SVN 原始执行输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvnRawOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// SVN 错误分类（禁止猜测本地化提示，断连/超时写操作标 `OutcomeUnknown` 禁止自动重试）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvnError {
    BinaryMissing(String),
    InvalidArgument(String),
    XmlParse(String),
    CommandFailed { code: i32, stderr: String },
    OutcomeUnknown(String),
    UnsupportedInV2FirstRelease(String),
}

impl SvnError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::BinaryMissing(_) => "SVN_BINARY_MISSING",
            Self::InvalidArgument(_) => "SVN_INVALID_ARGUMENT",
            Self::XmlParse(_) => "SVN_XML_PARSE",
            Self::CommandFailed { .. } => "SVN_COMMAND_FAILED",
            Self::OutcomeUnknown(_) => "RESULT_UNKNOWN",
            Self::UnsupportedInV2FirstRelease(_) => "SVN_UNSUPPORTED",
        }
    }
}

impl fmt::Display for SvnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BinaryMissing(msg) => write!(f, "{msg}"),
            Self::InvalidArgument(msg) => write!(f, "SVN 参数无效：{msg}"),
            Self::XmlParse(msg) => write!(f, "SVN XML 解析失败：{msg}"),
            Self::CommandFailed { code, stderr } => {
                write!(f, "SVN 命令失败 (exit={code})：{stderr}")
            }
            Self::OutcomeUnknown(msg) => write!(f, "SVN 操作结果未知（禁止自动重试）：{msg}"),
            Self::UnsupportedInV2FirstRelease(cmd) => {
                write!(f, "V2 首版 SVN 插件暂不包含 `{cmd}`（留到后续版本）")
            }
        }
    }
}

impl std::error::Error for SvnError {}

/// 分平台安装引导文案。
pub fn install_guide_message() -> String {
    "未检测到系统 svn 命令（不内置预编译二进制）。请先安装或指定自定义路径：\n\
     - macOS: brew install subversion\n\
     - Ubuntu/Debian: sudo apt install subversion\n\
     - Windows: winget install Apache.Subversion"
        .into()
}

/// 隔离系统 CLI 的后端接口（便于测试用 `MockSvnBackend` 替代）。
pub trait SvnBackend: Send + Sync {
    fn probe(&self) -> Result<SvnProbeInfo, SvnError>;
    fn exec(
        &self,
        workspace_root: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<SvnRawOutput, SvnError>;

    /// 支持在途取消的执行入口（默认回退到 `exec`）。
    fn exec_cancellable(
        &self,
        workspace_root: &Path,
        args: &[String],
        timeout: Duration,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<SvnRawOutput, SvnError> {
        self.exec(workspace_root, args, timeout)
    }
}

/// 系统 `svn` CLI 后端（支持用户指定自定义路径）。
#[derive(Debug, Clone, Default)]
pub struct SystemSvnBackend {
    custom_path: Option<PathBuf>,
}

impl SystemSvnBackend {
    pub fn new(custom_path: Option<PathBuf>) -> Self {
        Self { custom_path }
    }

    fn bin(&self) -> String {
        self.custom_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "svn".into())
    }
}

impl SvnBackend for SystemSvnBackend {
    fn probe(&self) -> Result<SvnProbeInfo, SvnError> {
        let bin = self.bin();
        let out = Command::new(&bin)
            .args(["--version", "--quiet"])
            .stdin(Stdio::null())
            .output()
            .map_err(|_| SvnError::BinaryMissing(install_guide_message()))?;
        if !out.status.success() {
            return Err(SvnError::BinaryMissing(install_guide_message()));
        }
        Ok(SvnProbeInfo {
            binary: bin,
            version_line: String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        })
    }

    fn exec(
        &self,
        workspace_root: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<SvnRawOutput, SvnError> {
        self.exec_cancellable(workspace_root, args, timeout, None)
    }

    fn exec_cancellable(
        &self,
        workspace_root: &Path,
        args: &[String],
        timeout: Duration,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<SvnRawOutput, SvnError> {
        let bin = self.bin();
        let child = Command::new(&bin)
            .arg("--non-interactive")
            .args(args)
            .current_dir(workspace_root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| SvnError::BinaryMissing(install_guide_message()))?;

        let out = super::sandbox::capture_child(
            harnix_agent::sandbox::policy::SandboxChild::Std(child),
            &[],
            timeout,
            cancel,
            32 * 1024 * 1024,
        )
        .map_err(|e| SvnError::OutcomeUnknown(e.message))?;
        if out.cancelled {
            return Err(SvnError::OutcomeUnknown("SVN 命令已被取消".into()));
        }
        let code = out
            .exit_code
            .ok_or_else(|| SvnError::OutcomeUnknown("命令超时或意外终止".into()))?;
        Ok(SvnRawOutput {
            exit_code: code,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

// --- 领域模型 ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnStatusEntry {
    pub path: String,
    pub item: String,
    pub props: String,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnInfo {
    pub url: String,
    pub revision: String,
    pub repository_root: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnLogEntry {
    pub revision: String,
    pub author: String,
    pub date: String,
    pub msg: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnListEntry {
    pub name: String,
    pub kind: String,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnDiffSummaryEntry {
    pub path: String,
    pub item: String,
    pub props: String,
    pub kind: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SvnDiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnDiffLine {
    pub kind: SvnDiffLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnFileDiff {
    pub path: String,
    pub is_binary: bool,
    pub property_changes: Vec<String>,
    pub lines: Vec<SvnDiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnWriteResult {
    pub action: String,
    pub exit_code: i32,
    pub verified_status: Vec<SvnStatusEntry>,
}

fn parse_xml<'a>(xml: &'a str, root: &str) -> Result<Document<'a>, SvnError> {
    let options = ParsingOptions {
        nodes_limit: 500_000,
        ..Default::default()
    };
    let doc = Document::parse_with_options(xml, options)
        .map_err(|e| SvnError::XmlParse(e.to_string()))?;
    if !doc.root_element().has_tag_name(root) {
        return Err(SvnError::XmlParse(format!("根元素应为 <{root}>")));
    }
    Ok(doc)
}

fn attr(node: Node<'_, '_>, name: &str) -> Result<String, SvnError> {
    node.attribute(name)
        .map(String::from)
        .ok_or_else(|| SvnError::XmlParse(format!("<{}> 缺少 {name} 属性", node.tag_name().name())))
}

fn child_text(node: Node<'_, '_>, name: &str) -> Option<String> {
    node.children()
        .find(|n| n.has_tag_name(name))
        .map(|n| n.text().unwrap_or_default().to_owned())
}

pub fn parse_status_xml(xml: &str) -> Result<Vec<SvnStatusEntry>, SvnError> {
    let doc = parse_xml(xml, "status")?;
    doc.descendants()
        .filter(|n| n.has_tag_name("entry"))
        .map(|entry| {
            let wc = entry
                .children()
                .find(|n| n.has_tag_name("wc-status"))
                .ok_or_else(|| SvnError::XmlParse("缺少 wc-status".into()))?;
            Ok(SvnStatusEntry {
                path: attr(entry, "path")?,
                item: attr(wc, "item")?,
                props: attr(wc, "props")?,
                revision: wc.attribute("revision").map(String::from),
            })
        })
        .collect()
}

pub fn parse_info_xml(xml: &str) -> Result<SvnInfo, SvnError> {
    let doc = parse_xml(xml, "info")?;
    let entry = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("entry"))
        .ok_or_else(|| SvnError::XmlParse("缺少 entry".into()))?;
    Ok(SvnInfo {
        url: child_text(entry, "url").ok_or_else(|| SvnError::XmlParse("缺少 url".into()))?,
        revision: attr(entry, "revision")?,
        repository_root: entry
            .children()
            .find(|n| n.has_tag_name("repository"))
            .and_then(|n| child_text(n, "root"))
            .unwrap_or_default(),
        kind: attr(entry, "kind")?,
    })
}

pub fn parse_log_xml(xml: &str) -> Result<Vec<SvnLogEntry>, SvnError> {
    let doc = parse_xml(xml, "log")?;
    doc.descendants()
        .filter(|n| n.has_tag_name("logentry"))
        .map(|entry| {
            Ok(SvnLogEntry {
                revision: attr(entry, "revision")?,
                author: child_text(entry, "author").unwrap_or_default(),
                date: child_text(entry, "date").unwrap_or_default(),
                msg: child_text(entry, "msg").unwrap_or_default(),
            })
        })
        .collect()
}

pub fn parse_ls_xml(xml: &str) -> Result<Vec<SvnListEntry>, SvnError> {
    let doc = parse_xml(xml, "lists")?;
    doc.descendants()
        .filter(|n| n.has_tag_name("entry"))
        .map(|entry| {
            Ok(SvnListEntry {
                name: child_text(entry, "name")
                    .ok_or_else(|| SvnError::XmlParse("缺少 name".into()))?,
                kind: attr(entry, "kind")?,
                revision: entry
                    .children()
                    .find(|n| n.has_tag_name("commit"))
                    .and_then(|n| n.attribute("revision"))
                    .map(String::from),
            })
        })
        .collect()
}

pub fn parse_diff_summarize_xml(xml: &str) -> Result<Vec<SvnDiffSummaryEntry>, SvnError> {
    let doc = parse_xml(xml, "diff")?;
    doc.descendants()
        .filter(|n| n.has_tag_name("path"))
        .map(|entry| {
            Ok(SvnDiffSummaryEntry {
                path: entry
                    .text()
                    .ok_or_else(|| SvnError::XmlParse("缺少差异路径".into()))?
                    .to_owned(),
                item: attr(entry, "item")?,
                props: attr(entry, "props")?,
                kind: attr(entry, "kind")?,
            })
        })
        .collect()
}

fn parse_hunk_start(hunk: &str) -> (u32, u32) {
    let mut old_start = 1u32;
    let mut new_start = 1u32;
    for part in hunk.split_whitespace() {
        if let Some(s) = part.strip_prefix('-') {
            let num = s.split(',').next().unwrap_or("1");
            if let Ok(n) = num.parse::<u32>() {
                old_start = n;
            }
        } else if let Some(s) = part.strip_prefix('+') {
            let num = s.split(',').next().unwrap_or("1");
            if let Ok(n) = num.parse::<u32>() {
                new_start = n;
            }
        }
    }
    (old_start, new_start)
}

/// 解析完整 SVN Unified Diff（保留文件路径、增删行、二进制标记与属性变更）。
pub fn parse_unified_diff(raw: &str) -> Vec<SvnFileDiff> {
    let mut files = Vec::new();
    let mut current: Option<SvnFileDiff> = None;
    let mut in_props = false;
    let mut in_hunk = false;
    let mut cur_prop_target: Option<String> = None;
    let mut old_line = 1u32;
    let mut new_line = 1u32;

    for line in raw.lines() {
        if let Some(path) = line.strip_prefix("Index: ") {
            if let Some(prev) = current.take() {
                files.push(prev);
            }
            current = Some(SvnFileDiff {
                path: path.trim().to_owned(),
                is_binary: false,
                property_changes: Vec::new(),
                lines: Vec::new(),
            });
            in_props = false;
            in_hunk = false;
            cur_prop_target = None;
            continue;
        }
        if let Some(prop_path) = line.strip_prefix("Property changes on: ") {
            let trimmed = prop_path.trim();
            if current.as_ref().is_some_and(|c| c.path != trimmed)
                && let Some(prev) = current.take()
            {
                files.push(prev);
            }
            if current.is_none() && !files.iter().any(|f| f.path == trimmed) {
                files.push(SvnFileDiff {
                    path: trimmed.to_owned(),
                    is_binary: false,
                    property_changes: Vec::new(),
                    lines: Vec::new(),
                });
            }
            in_props = true;
            cur_prop_target = Some(trimmed.to_owned());
            continue;
        }
        if let Some(prop_target) = cur_prop_target.as_deref()
            && in_props
        {
            if !line.starts_with("___") && !line.is_empty() {
                if let Some(cur) = current.as_mut().filter(|c| c.path == prop_target) {
                    cur.property_changes.push(line.to_owned());
                } else if let Some(existing) = files.iter_mut().find(|f| f.path == prop_target) {
                    existing.property_changes.push(line.to_owned());
                }
            }
            continue;
        }
        let Some(cur) = current.as_mut() else {
            continue;
        };
        if line.starts_with("Cannot display: file marked as a binary type") {
            cur.is_binary = true;
            continue;
        }
        if in_props {
            if !line.starts_with("___") && !line.is_empty() {
                cur.property_changes.push(line.to_owned());
            }
            continue;
        }
        if line.starts_with("@@ ") {
            in_hunk = true;
            let (o, n) = parse_hunk_start(line);
            old_line = o;
            new_line = n;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if let Some(text) = line.strip_prefix('+') {
            cur.lines.push(SvnDiffLine {
                kind: SvnDiffLineKind::Added,
                old_line: None,
                new_line: Some(new_line),
                text: text.to_owned(),
            });
            new_line = new_line.saturating_add(1);
        } else if let Some(text) = line.strip_prefix('-') {
            cur.lines.push(SvnDiffLine {
                kind: SvnDiffLineKind::Removed,
                old_line: Some(old_line),
                new_line: None,
                text: text.to_owned(),
            });
            old_line = old_line.saturating_add(1);
        } else if let Some(text) = line.strip_prefix(' ') {
            cur.lines.push(SvnDiffLine {
                kind: SvnDiffLineKind::Context,
                old_line: Some(old_line),
                new_line: Some(new_line),
                text: text.to_owned(),
            });
            old_line = old_line.saturating_add(1);
            new_line = new_line.saturating_add(1);
        }
    }
    if let Some(last) = current {
        files.push(last);
    }
    files
}

// --- SvnService（FR-D6 全部 13 条首版命令） ---

fn check_local_path(ws: &Path, path: &str) -> Result<(), SvnError> {
    let invalid = || SvnError::InvalidArgument(format!("工作区路径无效：{path}"));
    let normalized = path.replace('\\', "/");
    if path.trim().is_empty()
        || path.contains('\0')
        || normalized.starts_with('/')
        || normalized.contains("://")
        || normalized.as_bytes().get(1) == Some(&b':')
        || normalized.split('/').any(|part| part == "..")
    {
        return Err(invalid());
    }
    let mut current = ws.to_path_buf();
    for part in Path::new(path).components() {
        current.push(part);
        match current.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => return Err(invalid()),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(invalid()),
            _ => {}
        }
    }
    Ok(())
}

pub struct SvnService<B: SvnBackend> {
    backend: B,
    timeout: Duration,
}

impl<B: SvnBackend> SvnService<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            timeout: Duration::from_secs(30),
        }
    }

    pub fn probe(&self) -> Result<SvnProbeInfo, SvnError> {
        self.backend.probe()
    }

    fn run_ok_with_cancel(
        &self,
        ws: &Path,
        args: Vec<String>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<SvnRawOutput, SvnError> {
        let out = self
            .backend
            .exec_cancellable(ws, &args, self.timeout, cancel)?;
        if out.exit_code != 0 {
            return Err(SvnError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr.trim().to_owned(),
            });
        }
        Ok(out)
    }

    fn read_target_with_cancel(
        &self,
        ws: &Path,
        mut args: Vec<String>,
        target: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<SvnRawOutput, SvnError> {
        if let Some(path) = target {
            // info、log 和 ls 也能查询仓库地址，工作副本路径则只能指向工作区内。
            if !path.starts_with("^/")
                && !["https://", "http://", "svn://", "svn+ssh://"]
                    .iter()
                    .any(|scheme| path.starts_with(scheme))
            {
                check_local_path(ws, path)?;
            }
            args.push("--".into());
            args.push(path.into());
        }
        self.run_ok_with_cancel(ws, args, cancel)
    }

    pub fn status(&self, ws: &Path, path: Option<&str>) -> Result<Vec<SvnStatusEntry>, SvnError> {
        self.status_with_cancel(ws, path, None)
    }

    fn status_with_cancel(
        &self,
        ws: &Path,
        path: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<SvnStatusEntry>, SvnError> {
        let out =
            self.read_target_with_cancel(ws, vec!["status".into(), "--xml".into()], path, cancel)?;
        parse_status_xml(&out.stdout)
    }

    pub fn info(&self, ws: &Path, target: Option<&str>) -> Result<SvnInfo, SvnError> {
        self.info_with_cancel(ws, target, None)
    }

    fn info_with_cancel(
        &self,
        ws: &Path,
        target: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<SvnInfo, SvnError> {
        let args = vec!["info".into(), "--xml".into()];
        let out = self.read_target_with_cancel(ws, args, target, cancel)?;
        parse_info_xml(&out.stdout)
    }

    pub fn log(
        &self,
        ws: &Path,
        target: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<SvnLogEntry>, SvnError> {
        self.log_with_cancel(ws, target, limit, None)
    }

    fn log_with_cancel(
        &self,
        ws: &Path,
        target: Option<&str>,
        limit: Option<u32>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<SvnLogEntry>, SvnError> {
        let mut args = vec!["log".into(), "--xml".into()];
        if let Some(l) = limit {
            args.push("-l".into());
            args.push(l.max(1).to_string());
        }
        let out = self.read_target_with_cancel(ws, args, target, cancel)?;
        parse_log_xml(&out.stdout)
    }

    pub fn ls(&self, ws: &Path, target: Option<&str>) -> Result<Vec<SvnListEntry>, SvnError> {
        self.ls_with_cancel(ws, target, None)
    }

    fn ls_with_cancel(
        &self,
        ws: &Path,
        target: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<SvnListEntry>, SvnError> {
        let args = vec!["ls".into(), "--xml".into()];
        let out = self.read_target_with_cancel(ws, args, target, cancel)?;
        parse_ls_xml(&out.stdout)
    }

    pub fn diff_summarize(
        &self,
        ws: &Path,
        target: Option<&str>,
    ) -> Result<Vec<SvnDiffSummaryEntry>, SvnError> {
        self.diff_summarize_with_cancel(ws, target, None)
    }

    fn diff_summarize_with_cancel(
        &self,
        ws: &Path,
        target: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<SvnDiffSummaryEntry>, SvnError> {
        let args = vec!["diff".into(), "--summarize".into(), "--xml".into()];
        let out = self.read_target_with_cancel(ws, args, target, cancel)?;
        parse_diff_summarize_xml(&out.stdout)
    }

    pub fn diff(
        &self,
        ws: &Path,
        target: Option<&str>,
    ) -> Result<(String, Vec<SvnFileDiff>), SvnError> {
        self.diff_with_cancel(ws, target, None)
    }

    fn diff_with_cancel(
        &self,
        ws: &Path,
        target: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(String, Vec<SvnFileDiff>), SvnError> {
        let args = vec!["diff".into()];
        let out = self.read_target_with_cancel(ws, args, target, cancel)?;
        let parsed = parse_unified_diff(&out.stdout);
        Ok((out.stdout, parsed))
    }

    fn run_write_and_verify_with_cancel(
        &self,
        ws: &Path,
        action: &str,
        options: &[&str],
        paths: &[String],
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<SvnWriteResult, SvnError> {
        let mut args = vec![action.to_owned()];
        args.extend(options.iter().map(|s| (*s).to_owned()));
        if !paths.is_empty() {
            args.push("--".into());
            for path in paths {
                check_local_path(ws, path)?;
                args.push(path.clone());
            }
        }
        self.write_then_status_with_cancel(ws, action, args, None, cancel)
    }

    fn write_then_status_with_cancel(
        &self,
        ws: &Path,
        action: &str,
        args: Vec<String>,
        check_target: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<SvnWriteResult, SvnError> {
        let out = self.run_ok_with_cancel(ws, args, cancel)?;
        let verified_status = self
            .status_with_cancel(ws, check_target, cancel)
            .map_err(|e| {
                SvnError::OutcomeUnknown(format!("{action} 已返回成功，但无法回查工作副本：{e}"))
            })?;
        Ok(SvnWriteResult {
            action: action.into(),
            exit_code: out.exit_code,
            verified_status,
        })
    }

    pub fn checkout(
        &self,
        ws: &Path,
        url: &str,
        dir: Option<&str>,
    ) -> Result<SvnWriteResult, SvnError> {
        self.checkout_with_cancel(ws, url, dir, None)
    }

    fn checkout_with_cancel(
        &self,
        ws: &Path,
        url: &str,
        dir: Option<&str>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<SvnWriteResult, SvnError> {
        if url.trim().is_empty() {
            return Err(SvnError::InvalidArgument("checkout 缺少 url".into()));
        }
        let mut args = vec!["checkout".into(), "--".into(), url.into()];
        let destination = dir.unwrap_or_else(|| {
            url.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default()
        });
        check_local_path(ws, destination)?;
        args.push(destination.into());
        self.write_then_status_with_cancel(ws, "checkout", args, Some(destination), cancel)
    }

    pub fn update(&self, ws: &Path, paths: &[String]) -> Result<SvnWriteResult, SvnError> {
        self.run_write_and_verify_with_cancel(ws, "update", &[], paths, None)
    }

    pub fn commit(
        &self,
        ws: &Path,
        message: &str,
        paths: &[String],
    ) -> Result<SvnWriteResult, SvnError> {
        if message.trim().is_empty() {
            return Err(SvnError::InvalidArgument("commit 缺少提交说明".into()));
        }
        self.run_write_and_verify_with_cancel(ws, "commit", &["-m", message], paths, None)
    }

    pub fn revert(&self, ws: &Path, paths: &[String]) -> Result<SvnWriteResult, SvnError> {
        if paths.is_empty() {
            return Err(SvnError::InvalidArgument("revert 至少需要一个路径".into()));
        }
        self.run_write_and_verify_with_cancel(ws, "revert", &[], paths, None)
    }

    pub fn resolve(
        &self,
        ws: &Path,
        accept: &str,
        paths: &[String],
    ) -> Result<SvnWriteResult, SvnError> {
        if paths.is_empty() || accept.trim().is_empty() {
            return Err(SvnError::InvalidArgument(
                "resolve 需要 accept 与至少一个路径".into(),
            ));
        }
        self.run_write_and_verify_with_cancel(ws, "resolve", &["--accept", accept], paths, None)
    }

    pub fn add(&self, ws: &Path, paths: &[String]) -> Result<SvnWriteResult, SvnError> {
        if paths.is_empty() {
            return Err(SvnError::InvalidArgument("add 至少需要一个路径".into()));
        }
        self.run_write_and_verify_with_cancel(ws, "add", &[], paths, None)
    }

    pub fn delete(&self, ws: &Path, paths: &[String]) -> Result<SvnWriteResult, SvnError> {
        if paths.is_empty() {
            return Err(SvnError::InvalidArgument("delete 至少需要一个路径".into()));
        }
        self.run_write_and_verify_with_cancel(ws, "delete", &[], paths, None)
    }

    pub fn mv(&self, ws: &Path, src: &str, dst: &str) -> Result<SvnWriteResult, SvnError> {
        if src.trim().is_empty() || dst.trim().is_empty() {
            return Err(SvnError::InvalidArgument("move 需要 src 和 dst".into()));
        }
        self.run_write_and_verify_with_cancel(ws, "move", &[], &[src.into(), dst.into()], None)
    }

    pub fn dispatch(
        &self,
        ws: &Path,
        method: &str,
        params: &Value,
    ) -> Result<(String, Option<Vec<u8>>), SvnError> {
        self.dispatch_with_cancel(ws, method, params, None)
    }

    pub fn dispatch_with_cancel(
        &self,
        ws: &Path,
        method: &str,
        params: &Value,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(String, Option<Vec<u8>>), SvnError> {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
            return Err(SvnError::OutcomeUnknown("SVN 请求在启动前已取消".into()));
        }
        if !params.is_object() {
            return Err(SvnError::InvalidArgument("请求参数必须是对象".into()));
        }
        if method == "svn.exec_cancel_probe" {
            let args: Vec<String> = params
                .get("args")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let out = self
                .backend
                .exec_cancellable(ws, &args, self.timeout, cancel)?;
            return Ok((
                serde_json::to_string(&json!({
                    "exit_code": out.exit_code,
                    "stdout": out.stdout,
                    "stderr": out.stderr,
                }))
                .unwrap(),
                None,
            ));
        }
        let paths: Vec<String> = match params.get("paths") {
            None => vec![],
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|_| SvnError::InvalidArgument("paths 必须是字符串数组".into()))?,
        };
        let optional_text = |name: &str| {
            params
                .get(name)
                .map(|v| {
                    v.as_str()
                        .ok_or_else(|| SvnError::InvalidArgument(format!("{name} 必须是字符串")))
                })
                .transpose()
        };
        let target = optional_text("target")?;

        match method {
            "svn.probe" => {
                let info = self.probe()?;
                Ok((serde_json::to_string(&info).unwrap(), None))
            }
            "svn.status" => {
                let entries = self.status_with_cancel(ws, target, cancel)?;
                Ok((
                    serde_json::to_string(&json!({ "entries": entries })).unwrap(),
                    None,
                ))
            }
            "svn.info" => {
                let info = self.info_with_cancel(ws, target, cancel)?;
                Ok((serde_json::to_string(&info).unwrap(), None))
            }
            "svn.log" => {
                let limit = params
                    .get("limit")
                    .map(|v| {
                        v.as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or_else(|| {
                                SvnError::InvalidArgument(
                                    "limit 必须是非负整数且不能超过 u32".into(),
                                )
                            })
                    })
                    .transpose()?;
                let entries = self.log_with_cancel(ws, target, limit, cancel)?;
                Ok((
                    serde_json::to_string(&json!({ "entries": entries })).unwrap(),
                    None,
                ))
            }
            "svn.ls" => {
                let entries = self.ls_with_cancel(ws, target, cancel)?;
                Ok((
                    serde_json::to_string(&json!({ "entries": entries })).unwrap(),
                    None,
                ))
            }
            "svn.diff_summarize" => {
                let entries = self.diff_summarize_with_cancel(ws, target, cancel)?;
                Ok((
                    serde_json::to_string(&json!({ "entries": entries })).unwrap(),
                    None,
                ))
            }
            "svn.diff" => {
                let (raw, files) = self.diff_with_cancel(ws, target, cancel)?;
                Ok((
                    serde_json::to_string(&json!({ "files": files })).unwrap(),
                    Some(raw.into_bytes()),
                ))
            }
            "svn.checkout" => {
                let url = params.get("url").and_then(Value::as_str).unwrap_or("");
                let dir = optional_text("dir")?;
                let res = self.checkout_with_cancel(ws, url, dir, cancel)?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.update" => {
                let res =
                    self.run_write_and_verify_with_cancel(ws, "update", &[], &paths, cancel)?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.commit" => {
                let msg = params.get("message").and_then(Value::as_str).unwrap_or("");
                if msg.trim().is_empty() {
                    return Err(SvnError::InvalidArgument("commit 缺少提交说明".into()));
                }
                let res = self.run_write_and_verify_with_cancel(
                    ws,
                    "commit",
                    &["-m", msg],
                    &paths,
                    cancel,
                )?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.revert" => {
                if paths.is_empty() {
                    return Err(SvnError::InvalidArgument("revert 至少需要一个路径".into()));
                }
                let res =
                    self.run_write_and_verify_with_cancel(ws, "revert", &[], &paths, cancel)?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.resolve" => {
                let accept = params.get("accept").and_then(Value::as_str).unwrap_or("");
                if paths.is_empty() || accept.trim().is_empty() {
                    return Err(SvnError::InvalidArgument(
                        "resolve 需要 accept 与至少一个路径".into(),
                    ));
                }
                let res = self.run_write_and_verify_with_cancel(
                    ws,
                    "resolve",
                    &["--accept", accept],
                    &paths,
                    cancel,
                )?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.add" => {
                if paths.is_empty() {
                    return Err(SvnError::InvalidArgument("add 至少需要一个路径".into()));
                }
                let res = self.run_write_and_verify_with_cancel(ws, "add", &[], &paths, cancel)?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.delete" => {
                if paths.is_empty() {
                    return Err(SvnError::InvalidArgument("delete 至少需要一个路径".into()));
                }
                let res =
                    self.run_write_and_verify_with_cancel(ws, "delete", &[], &paths, cancel)?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.move" => {
                let src = params.get("src").and_then(Value::as_str).unwrap_or("");
                let dst = params.get("dst").and_then(Value::as_str).unwrap_or("");
                if src.trim().is_empty() || dst.trim().is_empty() {
                    return Err(SvnError::InvalidArgument("move 需要 src 和 dst".into()));
                }
                let res = self.run_write_and_verify_with_cancel(
                    ws,
                    "move",
                    &[],
                    &[src.into(), dst.into()],
                    cancel,
                )?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.merge" => Err(SvnError::UnsupportedInV2FirstRelease("merge".into())),
            "svn.externals" => Err(SvnError::UnsupportedInV2FirstRelease("externals".into())),
            other => Err(SvnError::InvalidArgument(format!("未知方法：{other}"))),
        }
    }
}

/// 供单元测试与 `harnix-svn-plugin --mock` 使用的确定性模拟后端。
#[derive(Debug, Default)]
pub struct MockSvnBackend {
    pub fail_next_write_unknown: bool,
    pub corrupt_status_xml: bool,
}

impl SvnBackend for MockSvnBackend {
    fn probe(&self) -> Result<SvnProbeInfo, SvnError> {
        Ok(SvnProbeInfo {
            binary: "mock-svn".into(),
            version_line: "1.14.3-mock".into(),
        })
    }

    fn exec(
        &self,
        _workspace_root: &Path,
        args: &[String],
        _timeout: Duration,
    ) -> Result<SvnRawOutput, SvnError> {
        let cmd = args.first().map(String::as_str).unwrap_or("");
        if matches!(
            cmd,
            "checkout" | "update" | "commit" | "revert" | "resolve" | "add" | "delete" | "move"
        ) && self.fail_next_write_unknown
        {
            return Err(SvnError::OutcomeUnknown("模拟网络中断".into()));
        }
        let stdout = match cmd {
            "status" if self.corrupt_status_xml => "本地化错误：无法读取状态".into(),
            "status" => r#"<?xml version="1.0" encoding="UTF-8"?>
<status>
  <target path=".">
    <entry path="src/lib.rs">
      <wc-status item="modified" props="none" revision="42"/>
    </entry>
  </target>
</status>"#
                .into(),
            "info" => r#"<?xml version="1.0" encoding="UTF-8"?>
<info>
  <entry kind="dir" path="." revision="42">
    <url>https://svn.example.com/repo/trunk</url>
    <repository><root>https://svn.example.com/repo</root></repository>
  </entry>
</info>"#
                .into(),
            "log" => r#"<?xml version="1.0" encoding="UTF-8"?>
<log>
  <logentry revision="42">
    <author>alice</author>
    <date>2026-12-29T00:00:00Z</date>
    <msg>fix &amp; improve</msg>
  </logentry>
</log>"#
                .into(),
            "ls" => r#"<?xml version="1.0" encoding="UTF-8"?>
<lists>
  <list path=".">
    <entry kind="file"><name>README.md</name><commit revision="42"/></entry>
  </list>
</lists>"#
                .into(),
            "diff" if args.iter().any(|a| a == "--summarize") => {
                r#"<?xml version="1.0" encoding="UTF-8"?>
<diff>
  <paths>
    <path item="modified" props="none" kind="file">src/lib.rs</path>
  </paths>
</diff>"#
                    .into()
            }
            "diff" => {
                "Index: src/lib.rs\n===================================================================\n--- src/lib.rs\t(revision 41)\n+++ src/lib.rs\t(working copy)\n@@ -1,3 +1,3 @@\n fn main() {\n-    println!(\"old\");\n+    println!(\"new\");\n }\nIndex: logo.png\nCannot display: file marked as a binary type.\nProperty changes on: src/lib.rs\n___________________________________________________________________\nAdded: svn:eol-style\n## -0,0 +1 ##\n+native\n".into()
            }
            _ => String::new(),
        };
        Ok(SvnRawOutput {
            exit_code: 0,
            stdout,
            stderr: String::new(),
        })
    }
}
