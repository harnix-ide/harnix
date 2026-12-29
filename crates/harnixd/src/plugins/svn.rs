//! 第一方 SVN 插件核心：`SvnBackend` 隔离、严格 `--xml` 解析、完整 Unified Diff、13 条 FR-D6 命令与写后核对。

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
        let bin = self.bin();
        let mut child = Command::new(&bin)
            .arg("--non-interactive")
            .args(args)
            .current_dir(workspace_root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| SvnError::BinaryMissing(install_guide_message()))?;

        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(SvnError::OutcomeUnknown("执行超时已终止".into()));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(SvnError::OutcomeUnknown(e.to_string())),
            }
        }
        let out = child
            .wait_with_output()
            .map_err(|e| SvnError::OutcomeUnknown(e.to_string()))?;
        Ok(SvnRawOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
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

// --- 严谨 XML 子集解析辅助 ---

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_attr(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    if let Some(pos) = attrs.find(&needle) {
        let rest = &attrs[pos + needle.len()..];
        let end = rest.find('"')?;
        return Some(xml_unescape(&rest[..end]));
    }
    let needle_sq = format!("{name}='");
    if let Some(pos) = attrs.find(&needle_sq) {
        let rest = &attrs[pos + needle_sq.len()..];
        let end = rest.find('\'')?;
        return Some(xml_unescape(&rest[..end]));
    }
    None
}

fn xml_tag_text(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = block.find(&open)?;
    let after_open = &block[start + open.len()..];
    let gt = after_open.find('>')?;
    let content_start = &after_open[gt + 1..];
    let end = content_start.find(&close)?;
    Some(xml_unescape(content_start[..end].trim()))
}

fn ensure_envelope(xml: &str, root: &str) -> Result<(), SvnError> {
    let trimmed = xml.trim();
    let open = format!("<{root}");
    let close = format!("</{root}>");
    if !trimmed.contains(&open) || !trimmed.contains(&close) {
        return Err(SvnError::XmlParse(format!(
            "缺少必需的根元素 <{root}>...</{root}>"
        )));
    }
    Ok(())
}

/// 解析 `svn status --xml`。
pub fn parse_status_xml(xml: &str) -> Result<Vec<SvnStatusEntry>, SvnError> {
    ensure_envelope(xml, "status")?;
    let mut entries = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<entry ") {
        let from_entry = &rest[pos..];
        let Some(end_entry) = from_entry.find("</entry>") else {
            return Err(SvnError::XmlParse("<entry> 未闭合".into()));
        };
        let block = &from_entry[..end_entry + "</entry>".len()];
        let header_end = block
            .find('>')
            .ok_or_else(|| SvnError::XmlParse("<entry> 头损坏".into()))?;
        let path = xml_attr(&block[..header_end], "path")
            .ok_or_else(|| SvnError::XmlParse("<entry> 缺少 path 属性".into()))?;
        let wc_pos = block.find("<wc-status");
        let (item, props, revision) = if let Some(wp) = wc_pos {
            let ws = &block[wp..];
            let wend = ws
                .find('>')
                .ok_or_else(|| SvnError::XmlParse("<wc-status> 头损坏".into()))?;
            let attrs = &ws[..wend];
            (
                xml_attr(attrs, "item").unwrap_or_else(|| "unknown".into()),
                xml_attr(attrs, "props").unwrap_or_else(|| "none".into()),
                xml_attr(attrs, "revision"),
            )
        } else {
            ("unknown".into(), "none".into(), None)
        };
        entries.push(SvnStatusEntry {
            path,
            item,
            props,
            revision,
        });
        rest = &from_entry[end_entry + "</entry>".len()..];
    }
    Ok(entries)
}

/// 解析 `svn info --xml`。
pub fn parse_info_xml(xml: &str) -> Result<SvnInfo, SvnError> {
    ensure_envelope(xml, "info")?;
    let entry_start = xml
        .find("<entry ")
        .ok_or_else(|| SvnError::XmlParse("缺少 <entry>".into()))?;
    let entry = &xml[entry_start..];
    let entry_end = entry
        .find("</entry>")
        .ok_or_else(|| SvnError::XmlParse("<entry> 未闭合".into()))?;
    let block = &entry[..entry_end];
    let header_end = block
        .find('>')
        .ok_or_else(|| SvnError::XmlParse("<entry> 头损坏".into()))?;
    let attrs = &block[..header_end];
    let url = xml_tag_text(block, "url").ok_or_else(|| SvnError::XmlParse("缺少 <url>".into()))?;
    let revision =
        xml_attr(attrs, "revision").ok_or_else(|| SvnError::XmlParse("缺少 revision".into()))?;
    let repository_root = xml_tag_text(block, "root").unwrap_or_default();
    let kind = xml_attr(attrs, "kind").unwrap_or_default();
    Ok(SvnInfo {
        url,
        revision,
        repository_root,
        kind,
    })
}

/// 解析 `svn log --xml`。
pub fn parse_log_xml(xml: &str) -> Result<Vec<SvnLogEntry>, SvnError> {
    ensure_envelope(xml, "log")?;
    let mut entries = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<logentry ") {
        let from_entry = &rest[pos..];
        let Some(end_entry) = from_entry.find("</logentry>") else {
            return Err(SvnError::XmlParse("<logentry> 未闭合".into()));
        };
        let block = &from_entry[..end_entry + "</logentry>".len()];
        let header_end = block
            .find('>')
            .ok_or_else(|| SvnError::XmlParse("<logentry> 头损坏".into()))?;
        let revision = xml_attr(&block[..header_end], "revision")
            .ok_or_else(|| SvnError::XmlParse("<logentry> 缺少 revision".into()))?;
        let author = xml_tag_text(block, "author").unwrap_or_default();
        let date = xml_tag_text(block, "date").unwrap_or_default();
        let msg = xml_tag_text(block, "msg").unwrap_or_default();
        entries.push(SvnLogEntry {
            revision,
            author,
            date,
            msg,
        });
        rest = &from_entry[end_entry + "</logentry>".len()..];
    }
    Ok(entries)
}

/// 解析 `svn ls --xml`。
pub fn parse_ls_xml(xml: &str) -> Result<Vec<SvnListEntry>, SvnError> {
    ensure_envelope(xml, "lists")?;
    let mut entries = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<entry ") {
        let from_entry = &rest[pos..];
        let Some(end_entry) = from_entry.find("</entry>") else {
            return Err(SvnError::XmlParse("<entry> 未闭合".into()));
        };
        let block = &from_entry[..end_entry + "</entry>".len()];
        let header_end = block
            .find('>')
            .ok_or_else(|| SvnError::XmlParse("<entry> 头损坏".into()))?;
        let kind = xml_attr(&block[..header_end], "kind").unwrap_or_else(|| "file".into());
        let name = xml_tag_text(block, "name")
            .ok_or_else(|| SvnError::XmlParse("ls <entry> 缺少 <name>".into()))?;
        let revision = block.find("<commit ").and_then(|cp| {
            let cs = &block[cp..];
            let ce = cs.find('>')?;
            xml_attr(&cs[..ce], "revision")
        });
        entries.push(SvnListEntry {
            name,
            kind,
            revision,
        });
        rest = &from_entry[end_entry + "</entry>".len()..];
    }
    Ok(entries)
}

/// 解析 `svn diff --summarize --xml`。
pub fn parse_diff_summarize_xml(xml: &str) -> Result<Vec<SvnDiffSummaryEntry>, SvnError> {
    ensure_envelope(xml, "diff")?;
    let mut entries = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<path ") {
        let from_path = &rest[pos..];
        let Some(end_path) = from_path.find("</path>") else {
            return Err(SvnError::XmlParse("<path> 未闭合".into()));
        };
        let block = &from_path[..end_path + "</path>".len()];
        let gt = block
            .find('>')
            .ok_or_else(|| SvnError::XmlParse("<path> 头损坏".into()))?;
        let attrs = &block[..gt];
        let text = xml_unescape(block[gt + 1..end_path].trim());
        entries.push(SvnDiffSummaryEntry {
            path: text,
            item: xml_attr(attrs, "item").unwrap_or_else(|| "none".into()),
            props: xml_attr(attrs, "props").unwrap_or_else(|| "none".into()),
            kind: xml_attr(attrs, "kind").unwrap_or_else(|| "file".into()),
        });
        rest = &from_path[end_path + "</path>".len()..];
    }
    Ok(entries)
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
        if line.starts_with("===") || line.starts_with("--- ") || line.starts_with("+++ ") {
            continue;
        }
        if line.starts_with("@@ ") {
            let (o, n) = parse_hunk_start(line);
            old_line = o;
            new_line = n;
            continue;
        }
        if let Some(text) = line.strip_prefix('+') {
            cur.lines.push(SvnDiffLine {
                kind: SvnDiffLineKind::Added,
                old_line: None,
                new_line: Some(new_line),
                text: text.to_owned(),
            });
            new_line += 1;
        } else if let Some(text) = line.strip_prefix('-') {
            cur.lines.push(SvnDiffLine {
                kind: SvnDiffLineKind::Removed,
                old_line: Some(old_line),
                new_line: None,
                text: text.to_owned(),
            });
            old_line += 1;
        } else if let Some(text) = line.strip_prefix(' ') {
            cur.lines.push(SvnDiffLine {
                kind: SvnDiffLineKind::Context,
                old_line: Some(old_line),
                new_line: Some(new_line),
                text: text.to_owned(),
            });
            old_line += 1;
            new_line += 1;
        }
    }
    if let Some(last) = current {
        files.push(last);
    }
    files
}

// --- SvnService（FR-D6 全部 13 条首版命令） ---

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

    fn run_ok(&self, ws: &Path, args: Vec<String>) -> Result<SvnRawOutput, SvnError> {
        let out = self.backend.exec(ws, &args, self.timeout)?;
        if out.exit_code != 0 {
            return Err(SvnError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr.trim().to_owned(),
            });
        }
        Ok(out)
    }

    pub fn status(&self, ws: &Path, path: Option<&str>) -> Result<Vec<SvnStatusEntry>, SvnError> {
        let mut args = vec!["status".into(), "--xml".into()];
        if let Some(p) = path.filter(|s| !s.trim().is_empty()) {
            args.push("--".into());
            args.push(p.into());
        }
        let out = self.run_ok(ws, args)?;
        parse_status_xml(&out.stdout)
    }

    pub fn info(&self, ws: &Path, target: Option<&str>) -> Result<SvnInfo, SvnError> {
        let mut args = vec!["info".into(), "--xml".into()];
        if let Some(t) = target.filter(|s| !s.trim().is_empty()) {
            args.push("--".into());
            args.push(t.into());
        }
        let out = self.run_ok(ws, args)?;
        parse_info_xml(&out.stdout)
    }

    pub fn log(
        &self,
        ws: &Path,
        target: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<SvnLogEntry>, SvnError> {
        let mut args = vec!["log".into(), "--xml".into()];
        if let Some(l) = limit {
            args.push("-l".into());
            args.push(l.max(1).to_string());
        }
        if let Some(t) = target.filter(|s| !s.trim().is_empty()) {
            args.push("--".into());
            args.push(t.into());
        }
        let out = self.run_ok(ws, args)?;
        parse_log_xml(&out.stdout)
    }

    pub fn ls(&self, ws: &Path, target: Option<&str>) -> Result<Vec<SvnListEntry>, SvnError> {
        let mut args = vec!["ls".into(), "--xml".into()];
        if let Some(t) = target.filter(|s| !s.trim().is_empty()) {
            args.push("--".into());
            args.push(t.into());
        }
        let out = self.run_ok(ws, args)?;
        parse_ls_xml(&out.stdout)
    }

    pub fn diff_summarize(
        &self,
        ws: &Path,
        target: Option<&str>,
    ) -> Result<Vec<SvnDiffSummaryEntry>, SvnError> {
        let mut args = vec!["diff".into(), "--summarize".into(), "--xml".into()];
        if let Some(t) = target.filter(|s| !s.trim().is_empty()) {
            args.push("--".into());
            args.push(t.into());
        }
        let out = self.run_ok(ws, args)?;
        parse_diff_summarize_xml(&out.stdout)
    }

    pub fn diff(
        &self,
        ws: &Path,
        target: Option<&str>,
    ) -> Result<(String, Vec<SvnFileDiff>), SvnError> {
        let mut args = vec!["diff".into()];
        if let Some(t) = target.filter(|s| !s.trim().is_empty()) {
            args.push("--".into());
            args.push(t.into());
        }
        let out = self.run_ok(ws, args)?;
        let parsed = parse_unified_diff(&out.stdout);
        Ok((out.stdout, parsed))
    }

    fn run_write_and_verify(
        &self,
        ws: &Path,
        action: &str,
        args: Vec<String>,
    ) -> Result<SvnWriteResult, SvnError> {
        let out = self.run_ok(ws, args)?;
        // FR-D7：写操作退出码为 0 后必须回查 status 确认工作副本状态
        let verified_status = self.status(ws, None)?;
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
        if url.trim().is_empty() {
            return Err(SvnError::InvalidArgument("checkout 缺少 url".into()));
        }
        let mut args = vec!["checkout".into(), "--".into(), url.into()];
        if let Some(d) = dir.filter(|s| !s.trim().is_empty()) {
            args.push(d.into());
        }
        self.run_write_and_verify(ws, "checkout", args)
    }

    pub fn update(&self, ws: &Path, paths: &[String]) -> Result<SvnWriteResult, SvnError> {
        let mut args = vec!["update".into()];
        if !paths.is_empty() {
            args.push("--".into());
            args.extend(paths.iter().cloned());
        }
        self.run_write_and_verify(ws, "update", args)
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
        let mut args = vec!["commit".into(), "-m".into(), message.into()];
        if !paths.is_empty() {
            args.push("--".into());
            args.extend(paths.iter().cloned());
        }
        self.run_write_and_verify(ws, "commit", args)
    }

    pub fn revert(&self, ws: &Path, paths: &[String]) -> Result<SvnWriteResult, SvnError> {
        if paths.is_empty() {
            return Err(SvnError::InvalidArgument("revert 至少需要一个路径".into()));
        }
        let mut args = vec!["revert".into(), "--".into()];
        args.extend(paths.iter().cloned());
        self.run_write_and_verify(ws, "revert", args)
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
        let mut args = vec![
            "resolve".into(),
            "--accept".into(),
            accept.into(),
            "--".into(),
        ];
        args.extend(paths.iter().cloned());
        self.run_write_and_verify(ws, "resolve", args)
    }

    pub fn add(&self, ws: &Path, paths: &[String]) -> Result<SvnWriteResult, SvnError> {
        if paths.is_empty() {
            return Err(SvnError::InvalidArgument("add 至少需要一个路径".into()));
        }
        let mut args = vec!["add".into(), "--".into()];
        args.extend(paths.iter().cloned());
        self.run_write_and_verify(ws, "add", args)
    }

    pub fn delete(&self, ws: &Path, paths: &[String]) -> Result<SvnWriteResult, SvnError> {
        if paths.is_empty() {
            return Err(SvnError::InvalidArgument("delete 至少需要一个路径".into()));
        }
        let mut args = vec!["delete".into(), "--".into()];
        args.extend(paths.iter().cloned());
        self.run_write_and_verify(ws, "delete", args)
    }

    pub fn mv(&self, ws: &Path, src: &str, dst: &str) -> Result<SvnWriteResult, SvnError> {
        if src.trim().is_empty() || dst.trim().is_empty() {
            return Err(SvnError::InvalidArgument("move 需要 src 和 dst".into()));
        }
        let args = vec!["move".into(), "--".into(), src.into(), dst.into()];
        self.run_write_and_verify(ws, "move", args)
    }

    pub fn dispatch(
        &self,
        ws: &Path,
        method: &str,
        params: &Value,
    ) -> Result<(String, Option<Vec<u8>>), SvnError> {
        let paths_of = || -> Vec<String> {
            params
                .get("paths")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let target = params.get("target").and_then(Value::as_str);

        match method {
            "svn.probe" => {
                let info = self.probe()?;
                Ok((serde_json::to_string(&info).unwrap(), None))
            }
            "svn.status" => {
                let entries = self.status(ws, target)?;
                Ok((
                    serde_json::to_string(&json!({ "entries": entries })).unwrap(),
                    None,
                ))
            }
            "svn.info" => {
                let info = self.info(ws, target)?;
                Ok((serde_json::to_string(&info).unwrap(), None))
            }
            "svn.log" => {
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as u32);
                let entries = self.log(ws, target, limit)?;
                Ok((
                    serde_json::to_string(&json!({ "entries": entries })).unwrap(),
                    None,
                ))
            }
            "svn.ls" => {
                let entries = self.ls(ws, target)?;
                Ok((
                    serde_json::to_string(&json!({ "entries": entries })).unwrap(),
                    None,
                ))
            }
            "svn.diff_summarize" => {
                let entries = self.diff_summarize(ws, target)?;
                Ok((
                    serde_json::to_string(&json!({ "entries": entries })).unwrap(),
                    None,
                ))
            }
            "svn.diff" => {
                let (raw, files) = self.diff(ws, target)?;
                Ok((
                    serde_json::to_string(&json!({ "files": files })).unwrap(),
                    Some(raw.into_bytes()),
                ))
            }
            "svn.checkout" => {
                let url = params.get("url").and_then(Value::as_str).unwrap_or("");
                let dir = params.get("dir").and_then(Value::as_str);
                let res = self.checkout(ws, url, dir)?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.update" => {
                let res = self.update(ws, &paths_of())?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.commit" => {
                let msg = params.get("message").and_then(Value::as_str).unwrap_or("");
                let res = self.commit(ws, msg, &paths_of())?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.revert" => {
                let res = self.revert(ws, &paths_of())?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.resolve" => {
                let accept = params.get("accept").and_then(Value::as_str).unwrap_or("");
                let res = self.resolve(ws, accept, &paths_of())?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.add" => {
                let res = self.add(ws, &paths_of())?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.delete" => {
                let res = self.delete(ws, &paths_of())?;
                Ok((serde_json::to_string(&res).unwrap(), None))
            }
            "svn.move" => {
                let src = params.get("src").and_then(Value::as_str).unwrap_or("");
                let dst = params.get("dst").and_then(Value::as_str).unwrap_or("");
                let res = self.mv(ws, src, dst)?;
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
