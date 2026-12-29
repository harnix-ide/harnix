//! Harnix 协议 v2 protobuf 消息定义与版本协商辅助函数。

use prost::Message;

mod plugins;
pub use plugins::*;

/// 当前协议支持的最小主版本号。
pub const PROTOCOL_VERSION_MIN: u32 = 2;
/// 当前协议支持的最大主版本号。
pub const PROTOCOL_VERSION_MAX: u32 = 2;

/// `yamux` 逻辑流类型，由每条流首帧 `StreamHeader.kind` 标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum StreamKind {
    Control = 1,
    Pty = 2,
    FileTransfer = 3,
    AgentEvents = 4,
    PortForward = 5,
    ProviderCheck = 6,
    Workspace = 7,
}

impl StreamKind {
    /// 转为 wire 编码整数。
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

impl TryFrom<u32> for StreamKind {
    type Error = u32;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Control),
            2 => Ok(Self::Pty),
            3 => Ok(Self::FileTransfer),
            4 => Ok(Self::AgentEvents),
            5 => Ok(Self::PortForward),
            6 => Ok(Self::ProviderCheck),
            7 => Ok(Self::Workspace),
            other => Err(other),
        }
    }
}

/// 三级流优先级（高优防队头阻塞：高优编辑/控制 > 中优转发/查询 > 低优终端/传输）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum StreamPriority {
    High = 1,
    Medium = 2,
    Low = 3,
}

impl StreamPriority {
    /// 按流类别选取默认优先级。
    pub const fn default_for_kind(kind: StreamKind) -> Self {
        match kind {
            StreamKind::Control | StreamKind::Workspace => Self::High,
            StreamKind::PortForward | StreamKind::AgentEvents | StreamKind::ProviderCheck => {
                Self::Medium
            }
            StreamKind::Pty | StreamKind::FileTransfer => Self::Low,
        }
    }

    /// 转为 wire 编码整数。
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

impl TryFrom<u32> for StreamPriority {
    type Error = u32;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::High),
            2 => Ok(Self::Medium),
            3 => Ok(Self::Low),
            other => Err(other),
        }
    }
}

/// 每条新建 `yamux` 流的头帧，声明通道类别、关联会话编号与调度优先级。
#[derive(Clone, PartialEq, Message)]
pub struct StreamHeader {
    #[prost(uint32, tag = "1")]
    pub kind: u32,
    #[prost(uint64, tag = "2")]
    pub session_id: u64,
    #[prost(uint32, tag = "3")]
    pub priority: u32,
}

impl StreamHeader {
    /// 解析生效优先级；`priority == 0` 时按流类别自动回退。
    pub fn resolved_priority(&self) -> StreamPriority {
        if let Ok(p) = StreamPriority::try_from(self.priority) {
            return p;
        }
        StreamKind::try_from(self.kind)
            .map(StreamPriority::default_for_kind)
            .unwrap_or(StreamPriority::Low)
    }
}

/// 客户端在控制流建立后发送的第一条握手请求。
#[derive(Clone, PartialEq, Message)]
pub struct HelloReq {
    #[prost(uint32, tag = "1")]
    pub min_version: u32,
    #[prost(uint32, tag = "2")]
    pub max_version: u32,
    #[prost(string, tag = "3")]
    pub client_id: String,
    #[prost(string, tag = "4")]
    pub client_version: String,
    #[prost(string, tag = "5")]
    pub token: String,
    #[prost(string, repeated, tag = "6")]
    pub features: Vec<String>,
}

/// 服务端对 `HelloReq` 的握手响应。
#[derive(Clone, PartialEq, Message)]
pub struct HelloResp {
    #[prost(bool, tag = "1")]
    pub accepted: bool,
    #[prost(uint32, tag = "2")]
    pub chosen_version: u32,
    #[prost(string, tag = "3")]
    pub server_version: String,
    #[prost(uint32, tag = "4")]
    pub server_pid: u32,
    #[prost(string, tag = "5")]
    pub error_message: String,
    #[prost(string, repeated, tag = "6")]
    pub features: Vec<String>,
}

/// 连通性与往返延迟探测请求。
#[derive(Clone, PartialEq, Message)]
pub struct PingReq {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub client_time_ms: u64,
}

/// `PingReq` 的回显响应。
#[derive(Clone, PartialEq, Message)]
pub struct PongResp {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub server_time_ms: u64,
}

/// 查询服务端版本、运行环境和运行时长。
#[derive(Clone, PartialEq, Message)]
pub struct ServerInfoReq {}

/// 服务端基础元信息响应。
#[derive(Clone, PartialEq, Message)]
pub struct ServerInfoResp {
    #[prost(string, tag = "1")]
    pub version: String,
    #[prost(uint32, tag = "2")]
    pub protocol_version: u32,
    #[prost(uint32, tag = "3")]
    pub pid: u32,
    #[prost(string, tag = "4")]
    pub os: String,
    #[prost(string, tag = "5")]
    pub arch: String,
    #[prost(uint64, tag = "6")]
    pub uptime_ms: u64,
}

/// 按请求编号取消仍在执行的控制请求（M0 预留）。
#[derive(Clone, PartialEq, Message)]
pub struct CancelReq {
    #[prost(uint64, tag = "1")]
    pub target_id: u64,
}

/// 协议层通用错误响应。
#[derive(Clone, PartialEq, Message)]
pub struct ErrorResp {
    #[prost(string, tag = "1")]
    pub code: String,
    #[prost(string, tag = "2")]
    pub message: String,
}

/// 全文检索请求（FR-C13/C15，后端走 ripgrep 进程外执行）。
#[derive(Clone, PartialEq, Message)]
pub struct SearchReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub query: String,
    #[prost(bool, tag = "3")]
    pub regex: bool,
    #[prost(bool, tag = "4")]
    pub case_sensitive: bool,
    #[prost(bool, tag = "5")]
    pub respect_gitignore: bool,
    #[prost(string, tag = "6")]
    pub file_glob: String,
    #[prost(uint32, tag = "7")]
    pub max_results: u32,
}

/// 单条全文检索命中（行列按 0-based 行 + UTF-16 列交付）。
#[derive(Clone, PartialEq, Message)]
pub struct SearchMatch {
    #[prost(string, tag = "1")]
    pub file: String,
    #[prost(uint32, tag = "2")]
    pub line: u32,
    #[prost(uint32, tag = "3")]
    pub col_utf16: u32,
    #[prost(string, tag = "4")]
    pub text: String,
}

/// 全文检索响应。
#[derive(Clone, PartialEq, Message)]
pub struct SearchResp {
    #[prost(message, repeated, tag = "1")]
    pub matches: Vec<SearchMatch>,
    #[prost(bool, tag = "2")]
    pub truncated: bool,
    #[prost(uint64, tag = "3")]
    pub elapsed_ms: u64,
}

/// Git 仓库状态查询请求（FR-D1）。
#[derive(Clone, PartialEq, Message)]
pub struct GitStatusReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
}

/// 单个工作树条目状态。
#[derive(Clone, PartialEq, Message)]
pub struct GitStatusEntry {
    #[prost(string, tag = "1")]
    pub path: String,
    #[prost(string, tag = "2")]
    pub staged: String,
    #[prost(string, tag = "3")]
    pub unstaged: String,
    #[prost(bool, tag = "4")]
    pub conflicted: bool,
}

/// Git 状态响应。
#[derive(Clone, PartialEq, Message)]
pub struct GitStatusResp {
    #[prost(string, tag = "1")]
    pub branch: String,
    #[prost(uint32, tag = "2")]
    pub ahead: u32,
    #[prost(uint32, tag = "3")]
    pub behind: u32,
    #[prost(message, repeated, tag = "4")]
    pub entries: Vec<GitStatusEntry>,
    #[prost(bool, tag = "5")]
    pub is_repo: bool,
}

/// Git 差异查询请求。
#[derive(Clone, PartialEq, Message)]
pub struct GitDiffReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub path: String,
    #[prost(bool, tag = "3")]
    pub staged: bool,
}

/// 结构化 Diff 行（与未来 Agent 补丁视图共用，FR-D3）。
#[derive(Clone, PartialEq, Message)]
pub struct GitDiffLine {
    #[prost(string, tag = "1")]
    pub kind: String,
    #[prost(string, tag = "2")]
    pub text: String,
    #[prost(uint32, tag = "3")]
    pub old_line: u32,
    #[prost(uint32, tag = "4")]
    pub new_line: u32,
}

/// 单个 Hunk 段。
#[derive(Clone, PartialEq, Message)]
pub struct GitDiffHunk {
    #[prost(string, tag = "1")]
    pub header: String,
    #[prost(message, repeated, tag = "2")]
    pub lines: Vec<GitDiffLine>,
}

/// 单文件结构化 Diff。
#[derive(Clone, PartialEq, Message)]
pub struct GitFileDiff {
    #[prost(string, tag = "1")]
    pub path: String,
    #[prost(bool, tag = "2")]
    pub has_conflicts: bool,
    #[prost(message, repeated, tag = "3")]
    pub hunks: Vec<GitDiffHunk>,
}

/// Git 差异响应。
#[derive(Clone, PartialEq, Message)]
pub struct GitDiffResp {
    #[prost(message, repeated, tag = "1")]
    pub files: Vec<GitFileDiff>,
    #[prost(string, tag = "2")]
    pub raw_diff: String,
}

/// 提交记录摘要。
#[derive(Clone, PartialEq, Message)]
pub struct GitCommitSummary {
    #[prost(string, tag = "1")]
    pub hash: String,
    #[prost(string, tag = "2")]
    pub author: String,
    #[prost(string, tag = "3")]
    pub summary: String,
    #[prost(string, tag = "4")]
    pub time: String,
}

/// Git 操作请求（stage/unstage/commit/branch_create/checkout/stash_push/stash_pop/log/branches）。
#[derive(Clone, PartialEq, Message)]
pub struct GitActionReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub action: String,
    #[prost(string, repeated, tag = "3")]
    pub paths: Vec<String>,
    #[prost(string, tag = "4")]
    pub arg: String,
}

/// Git 操作响应。
#[derive(Clone, PartialEq, Message)]
pub struct GitActionResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub message: String,
    #[prost(message, repeated, tag = "3")]
    pub commits: Vec<GitCommitSummary>,
    #[prost(string, repeated, tag = "4")]
    pub branches: Vec<String>,
}

/// 按工作区确保或重启对应语言服务器（FR-C6/D65）。
#[derive(Clone, PartialEq, Message)]
pub struct LspEnsureReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub language: String,
}

/// LSP 实例与信任策略状态响应。
#[derive(Clone, PartialEq, Message)]
pub struct LspEnsureResp {
    #[prost(bool, tag = "1")]
    pub running: bool,
    #[prost(uint32, tag = "2")]
    pub pid: u32,
    #[prost(string, tag = "3")]
    pub language: String,
    #[prost(bool, tag = "4")]
    pub trusted: bool,
    #[prost(bool, tag = "5")]
    pub build_scripts_enabled: bool,
    #[prost(bool, tag = "6")]
    pub proc_macros_enabled: bool,
    #[prost(uint32, tag = "7")]
    pub restarted_count: u32,
    #[prost(string, tag = "8")]
    pub message: String,
}

/// LSP 文档同步请求（open / change / save / close）。
#[derive(Clone, PartialEq, Message)]
pub struct LspDocSyncReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub language: String,
    #[prost(string, tag = "3")]
    pub file_path: String,
    #[prost(string, tag = "4")]
    pub action: String,
    #[prost(int32, tag = "5")]
    pub version: i32,
    #[prost(string, tag = "6")]
    pub text: String,
}

/// 单条 LSP 诊断。
#[derive(Clone, PartialEq, Message)]
pub struct LspDiagnostic {
    #[prost(string, tag = "1")]
    pub file_path: String,
    #[prost(uint32, tag = "2")]
    pub line: u32,
    #[prost(uint32, tag = "3")]
    pub col_utf16: u32,
    #[prost(uint32, tag = "4")]
    pub end_line: u32,
    #[prost(uint32, tag = "5")]
    pub end_col_utf16: u32,
    #[prost(string, tag = "6")]
    pub severity: String,
    #[prost(string, tag = "7")]
    pub message: String,
    #[prost(string, tag = "8")]
    pub source: String,
}

/// LSP 文档同步响应。
#[derive(Clone, PartialEq, Message)]
pub struct LspDocSyncResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(bool, tag = "2")]
    pub restarted: bool,
    #[prost(message, repeated, tag = "3")]
    pub diagnostics: Vec<LspDiagnostic>,
}

/// LSP 代码位置。
#[derive(Clone, PartialEq, Message)]
pub struct LspLocation {
    #[prost(string, tag = "1")]
    pub file_path: String,
    #[prost(uint32, tag = "2")]
    pub line: u32,
    #[prost(uint32, tag = "3")]
    pub col_utf16: u32,
    #[prost(string, tag = "4")]
    pub preview: String,
}

/// LSP 工作区符号条目。
#[derive(Clone, PartialEq, Message)]
pub struct LspSymbol {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(string, tag = "3")]
    pub container: String,
    #[prost(message, optional, tag = "4")]
    pub location: Option<LspLocation>,
}

/// LSP 文本替换编辑。
#[derive(Clone, PartialEq, Message)]
pub struct LspTextEdit {
    #[prost(string, tag = "1")]
    pub file_path: String,
    #[prost(uint32, tag = "2")]
    pub start_line: u32,
    #[prost(uint32, tag = "3")]
    pub start_col_utf16: u32,
    #[prost(uint32, tag = "4")]
    pub end_line: u32,
    #[prost(uint32, tag = "5")]
    pub end_col_utf16: u32,
    #[prost(string, tag = "6")]
    pub new_text: String,
}

/// 补全只替换当前文档、当前行的一个区间。列号使用 UTF-16。
#[derive(Clone, PartialEq, Message)]
pub struct LspCompletion {
    #[prost(string, tag = "1")]
    pub label: String,
    #[prost(string, tag = "2")]
    pub detail: String,
    #[prost(string, tag = "3")]
    pub insert_text: String,
    #[prost(uint32, tag = "4")]
    pub start_col_utf16: u32,
    #[prost(uint32, tag = "5")]
    pub end_col_utf16: u32,
}

/// 当前调用的函数签名和光标所在的参数。
#[derive(Clone, PartialEq, Message)]
pub struct LspSignature {
    #[prost(string, tag = "1")]
    pub label: String,
    #[prost(string, tag = "2")]
    pub parameter: String,
    #[prost(string, tag = "3")]
    pub documentation: String,
}

/// 查询类型由 kind 指定。completion 的 query 是光标前已输入的标识符前缀。
#[derive(Clone, PartialEq, Message)]
pub struct LspQueryReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub language: String,
    #[prost(string, tag = "3")]
    pub kind: String,
    #[prost(string, tag = "4")]
    pub file_path: String,
    #[prost(uint32, tag = "5")]
    pub line: u32,
    #[prost(uint32, tag = "6")]
    pub col_utf16: u32,
    #[prost(string, tag = "7")]
    pub query: String,
}

/// 重命名预览的文件基线。已打开的文件只传缓冲区摘要和磁盘元数据。
#[derive(Clone, PartialEq, Message)]
pub struct LspRenameFile {
    #[prost(string, tag = "1")]
    pub rel_path: String,
    #[prost(message, optional, tag = "2")]
    pub disk: Option<FsReadResp>,
    #[prost(string, tag = "3")]
    pub open_sha256: String,
}

/// 代码操作（快速修复 / 重构）返回的单条可执行编辑项。
#[derive(Clone, PartialEq, Message)]
pub struct LspCodeAction {
    #[prost(string, tag = "1")]
    pub title: String,
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(bool, tag = "3")]
    pub is_preferred: bool,
    #[prost(message, repeated, tag = "4")]
    pub edits: Vec<LspTextEdit>,
}

/// LSP 查询响应。
#[derive(Clone, PartialEq, Message)]
pub struct LspQueryResp {
    #[prost(string, tag = "1")]
    pub hover_markdown: String,
    #[prost(message, repeated, tag = "2")]
    pub locations: Vec<LspLocation>,
    #[prost(message, repeated, tag = "3")]
    pub symbols: Vec<LspSymbol>,
    #[prost(message, repeated, tag = "4")]
    pub diagnostics: Vec<LspDiagnostic>,
    #[prost(message, repeated, tag = "5")]
    pub edits: Vec<LspTextEdit>,
    #[prost(string, repeated, tag = "6")]
    pub action_titles: Vec<String>,
    #[prost(uint64, tag = "7")]
    pub elapsed_ms: u64,
    #[prost(bool, tag = "8")]
    pub restarted: bool,
    /// true 表示索引仍在更新。未收到状态通知时留空。
    #[prost(bool, optional, tag = "9")]
    pub indexing: Option<bool>,
    #[prost(message, repeated, tag = "10")]
    pub completions: Vec<LspCompletion>,
    #[prost(message, optional, tag = "11")]
    pub signature: Option<LspSignature>,
    #[prost(message, repeated, tag = "12")]
    pub rename_files: Vec<LspRenameFile>,
    #[prost(message, repeated, tag = "13")]
    pub code_actions: Vec<LspCodeAction>,
}

/// 持久化 PTY 会话元信息。
#[derive(Clone, PartialEq, Message)]
pub struct PtySessionInfo {
    #[prost(uint64, tag = "1")]
    pub session_id: u64,
    #[prost(uint32, tag = "2")]
    pub pid: u32,
    #[prost(string, tag = "3")]
    pub cwd: String,
    #[prost(bool, tag = "4")]
    pub alive: bool,
    #[prost(uint32, tag = "5")]
    pub clients_attached: u32,
    #[prost(bool, tag = "6")]
    pub allow_osc52: bool,
}

/// 列出持久化 PTY 会话请求。
#[derive(Clone, PartialEq, Message)]
pub struct PtyListReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
}

/// PTY 会话列表响应。
#[derive(Clone, PartialEq, Message)]
pub struct PtyListResp {
    #[prost(message, repeated, tag = "1")]
    pub sessions: Vec<PtySessionInfo>,
}

/// 显式关闭 PTY 会话请求。
#[derive(Clone, PartialEq, Message)]
pub struct PtyKillReq {
    #[prost(uint64, tag = "1")]
    pub session_id: u64,
}

/// PTY 关闭结果响应。
#[derive(Clone, PartialEq, Message)]
pub struct PtyKillResp {
    #[prost(bool, tag = "1")]
    pub killed: bool,
}

/// 仅用于 `StreamKind::Pty` 流建连首帧：新建（`session_id=0`）或重附着已有会话。
#[derive(Clone, PartialEq, Message)]
pub struct PtyOpenReq {
    #[prost(uint64, tag = "1")]
    pub session_id: u64,
    #[prost(string, tag = "2")]
    pub workspace_root: String,
    #[prost(uint32, tag = "3")]
    pub cols: u32,
    #[prost(uint32, tag = "4")]
    pub rows: u32,
    #[prost(string, tag = "5")]
    pub shell: String,
}

/// `StreamKind::Pty` 建连响应，重附着时携带离线期间的缓冲回放。
#[derive(Clone, PartialEq, Message)]
pub struct PtyOpenResp {
    #[prost(bool, tag = "1")]
    pub accepted: bool,
    #[prost(uint64, tag = "2")]
    pub session_id: u64,
    #[prost(uint32, tag = "3")]
    pub pid: u32,
    #[prost(bool, tag = "4")]
    pub reattached: bool,
    #[prost(bool, tag = "5")]
    pub allow_osc52: bool,
    #[prost(bytes = "vec", tag = "6")]
    pub scrollback: Vec<u8>,
    #[prost(string, tag = "7")]
    pub error_message: String,
}

/// 终端尺寸调整载荷。
#[derive(Clone, PartialEq, Message)]
pub struct PtyResize {
    #[prost(uint32, tag = "1")]
    pub cols: u32,
    #[prost(uint32, tag = "2")]
    pub rows: u32,
}

/// `StreamKind::Pty` 双向流数据帧。
#[derive(Clone, PartialEq, Message)]
pub struct PtyFrame {
    #[prost(oneof = "pty_frame::Payload", tags = "1, 2, 3, 4, 5")]
    pub payload: Option<pty_frame::Payload>,
}

pub mod pty_frame {
    use super::PtyResize;

    #[derive(Clone, PartialEq, ::prost::Oneof)]
    pub enum Payload {
        #[prost(bytes, tag = "1")]
        Input(Vec<u8>),
        #[prost(bytes, tag = "2")]
        Output(Vec<u8>),
        #[prost(message, tag = "3")]
        Resize(PtyResize),
        #[prost(int32, tag = "4")]
        Exit(i32),
        #[prost(bool, tag = "5")]
        Detach(bool),
    }
}

/// 三级配置诊断项。
#[derive(Clone, PartialEq, Message)]
pub struct ConfigDiagnosticProto {
    #[prost(string, tag = "1")]
    pub level: String,
    #[prost(string, tag = "2")]
    pub source: String,
    #[prost(string, tag = "3")]
    pub path: String,
    #[prost(string, tag = "4")]
    pub message: String,
}

/// 三级配置读取与工作区信任更新请求。
#[derive(Clone, PartialEq, Message)]
pub struct ConfigInspectReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(bool, tag = "2")]
    pub set_trust: bool,
    #[prost(bool, tag = "3")]
    pub trusted: bool,
    #[prost(bool, tag = "4")]
    pub allow_build_scripts: bool,
    #[prost(bool, tag = "5")]
    pub allow_proc_macros: bool,
}

/// 三级配置生效详情响应。
#[derive(Clone, PartialEq, Message)]
pub struct ConfigInspectResp {
    #[prost(string, tag = "1")]
    pub effective_json: String,
    #[prost(string, tag = "2")]
    pub schema_json: String,
    #[prost(string, repeated, tag = "3")]
    pub sources: Vec<String>,
    #[prost(message, repeated, tag = "4")]
    pub diagnostics: Vec<ConfigDiagnosticProto>,
    #[prost(bool, tag = "5")]
    pub trusted: bool,
    #[prost(bool, tag = "6")]
    pub allow_build_scripts: bool,
    #[prost(bool, tag = "7")]
    pub allow_proc_macros: bool,
    #[prost(bool, tag = "8")]
    pub allow_osc52: bool,
}

/// 远程/工作区目录条目。
#[derive(Clone, PartialEq, Message)]
pub struct FsEntry {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub rel_path: String,
    #[prost(bool, tag = "3")]
    pub is_dir: bool,
    #[prost(uint64, tag = "4")]
    pub size_bytes: u64,
    #[prost(uint64, tag = "5")]
    pub modified_ms: u64,
    #[prost(bool, tag = "6")]
    pub is_symlink: bool,
}

/// 工作区目录列举请求。
#[derive(Clone, PartialEq, Message)]
pub struct FsListReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub rel_path: String,
    #[prost(bool, tag = "3")]
    pub show_hidden: bool,
}

/// 工作区目录列举响应。
#[derive(Clone, PartialEq, Message)]
pub struct FsListResp {
    #[prost(message, repeated, tag = "1")]
    pub entries: Vec<FsEntry>,
}

/// 远程工作区文本文件读取请求。
#[derive(Clone, PartialEq, Message)]
pub struct FsReadReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub rel_path: String,
    #[prost(uint64, tag = "3")]
    pub max_bytes: u64,
}

/// 远程工作区文本文件读取响应。
#[derive(Clone, PartialEq, Message)]
pub struct FsReadResp {
    #[prost(bytes, tag = "1")]
    pub content: Vec<u8>,
    #[prost(uint64, tag = "2")]
    pub size_bytes: u64,
    #[prost(uint64, tag = "3")]
    pub modified_ms: u64,
    #[prost(bool, tag = "4")]
    pub truncated: bool,
    #[prost(string, tag = "5")]
    pub sha256: String,
}

/// 远程工作区文件保存请求（支持乐观并发时间戳检测）。
#[derive(Clone, PartialEq, Message)]
pub struct FsWriteReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub rel_path: String,
    #[prost(bytes, tag = "3")]
    pub content: Vec<u8>,
    #[prost(uint64, tag = "4")]
    pub expected_modified_ms: u64,
    #[prost(bool, tag = "5")]
    pub force: bool,
}

/// 远程工作区文件保存响应。
#[derive(Clone, PartialEq, Message)]
pub struct FsWriteResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(uint64, tag = "2")]
    pub modified_ms: u64,
    #[prost(string, tag = "3")]
    pub sha256: String,
    #[prost(bool, tag = "4")]
    pub conflict: bool,
    #[prost(string, tag = "5")]
    pub message: String,
}

/// 会话有界审计事件条目（供断线重连按游标补拉）。
#[derive(Clone, PartialEq, Message)]
pub struct SessionEvent {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub timestamp_ms: u64,
    #[prost(string, tag = "3")]
    pub kind: String,
    #[prost(string, tag = "4")]
    pub workspace_root: String,
    #[prost(string, tag = "5")]
    pub summary: String,
}

/// 事件游标补拉请求（FR-G8）。
#[derive(Clone, PartialEq, Message)]
pub struct EventPollReq {
    #[prost(uint64, tag = "1")]
    pub since_seq: u64,
    #[prost(uint32, tag = "2")]
    pub limit: u32,
}

/// 事件游标补拉响应。
#[derive(Clone, PartialEq, Message)]
pub struct EventPollResp {
    #[prost(uint64, tag = "1")]
    pub latest_seq: u64,
    #[prost(message, repeated, tag = "2")]
    pub events: Vec<SessionEvent>,
}

/// 端口转发规则描述（`direction`: `"local"` / `"remote"`）。
#[derive(Clone, PartialEq, Message)]
pub struct PortForwardSpec {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub direction: String,
    #[prost(string, tag = "3")]
    pub bind_host: String,
    #[prost(uint32, tag = "4")]
    pub bind_port: u32,
    #[prost(string, tag = "5")]
    pub target_host: String,
    #[prost(uint32, tag = "6")]
    pub target_port: u32,
    #[prost(bool, tag = "7")]
    pub active: bool,
    #[prost(string, tag = "8")]
    pub status: String,
}

/// 端口转发增删查控制请求（`action`: `"add"` / `"remove"` / `"list"`）。
#[derive(Clone, PartialEq, Message)]
pub struct PortForwardReq {
    #[prost(string, tag = "1")]
    pub action: String,
    #[prost(string, tag = "2")]
    pub direction: String,
    #[prost(string, tag = "3")]
    pub bind_host: String,
    #[prost(uint32, tag = "4")]
    pub bind_port: u32,
    #[prost(string, tag = "5")]
    pub target_host: String,
    #[prost(uint32, tag = "6")]
    pub target_port: u32,
    #[prost(string, tag = "7")]
    pub id: String,
}

/// 端口转发管理响应。
#[derive(Clone, PartialEq, Message)]
pub struct PortForwardResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub message: String,
    #[prost(message, repeated, tag = "3")]
    pub forwards: Vec<PortForwardSpec>,
}

/// `StreamKind::PortForward` 逻辑流首帧，声明目标主机与端口。
#[derive(Clone, PartialEq, Message)]
pub struct PortForwardOpenReq {
    #[prost(string, tag = "1")]
    pub forward_id: String,
    #[prost(string, tag = "2")]
    pub target_host: String,
    #[prost(uint32, tag = "3")]
    pub target_port: u32,
}

/// `StreamKind::PortForward` 建连结果响应。
#[derive(Clone, PartialEq, Message)]
pub struct PortForwardOpenResp {
    #[prost(bool, tag = "1")]
    pub accepted: bool,
    #[prost(string, tag = "2")]
    pub error_message: String,
}

/// `StreamKind::FileTransfer` 首帧初始化请求（支持 64KB 分片、断点续传与 SHA-256 校验）。
#[derive(Clone, PartialEq, Message)]
pub struct FileTransferInitReq {
    #[prost(string, tag = "1")]
    pub direction: String,
    #[prost(string, tag = "2")]
    pub workspace_root: String,
    #[prost(string, tag = "3")]
    pub rel_path: String,
    #[prost(uint64, tag = "4")]
    pub total_bytes: u64,
    #[prost(uint64, tag = "5")]
    pub resume_offset: u64,
    #[prost(string, tag = "6")]
    pub expected_sha256: String,
    #[prost(uint32, tag = "7")]
    pub chunk_size: u32,
    #[prost(string, tag = "8")]
    pub transfer_id: String,
}

/// `StreamKind::FileTransfer` 初始化响应（返回服务端当前可续传偏移量）。
#[derive(Clone, PartialEq, Message)]
pub struct FileTransferInitResp {
    #[prost(bool, tag = "1")]
    pub accepted: bool,
    #[prost(uint64, tag = "2")]
    pub resume_offset: u64,
    #[prost(uint64, tag = "3")]
    pub total_bytes: u64,
    #[prost(string, tag = "4")]
    pub sha256: String,
    #[prost(string, tag = "5")]
    pub error_message: String,
}

/// 文件传输分片数据帧。
#[derive(Clone, PartialEq, Message)]
pub struct FileTransferChunk {
    #[prost(uint64, tag = "1")]
    pub offset: u64,
    #[prost(bytes, tag = "2")]
    pub data: Vec<u8>,
    #[prost(bool, tag = "3")]
    pub eof: bool,
    #[prost(bool, tag = "4")]
    pub cancel: bool,
}

/// 文件传输结束与校验结果帧。
#[derive(Clone, PartialEq, Message)]
pub struct FileTransferDone {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(uint64, tag = "2")]
    pub bytes_transferred: u64,
    #[prost(string, tag = "3")]
    pub sha256: String,
    #[prost(string, tag = "4")]
    pub message: String,
}

// ---------------- M4a 单 Agent 顾问模式与审计协议 ----------------

#[derive(Clone, PartialEq, Message)]
pub struct AgentRoleInfo {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub title: String,
    #[prost(string, tag = "3")]
    pub description: String,
    #[prost(string, tag = "4")]
    pub source: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPendingPatch {
    #[prost(string, tag = "1")]
    pub patch_id: String,
    #[prost(string, tag = "2")]
    pub task_id: String,
    #[prost(string, tag = "3")]
    pub rel_path: String,
    #[prost(string, tag = "4")]
    pub summary: String,
    #[prost(string, tag = "5")]
    pub unified_diff: String,
    #[prost(string, tag = "6")]
    pub human_exec_trigger_warning: String,
    #[prost(string, tag = "7")]
    pub approval_token: String,
    #[prost(string, tag = "8")]
    pub status: String,
    #[prost(bool, tag = "9")]
    pub disk_conflicted: bool,
    #[prost(string, tag = "10")]
    pub conflict_reason: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPendingGrant {
    #[prost(string, tag = "1")]
    pub request_id: String,
    #[prost(string, tag = "2")]
    pub task_id: String,
    #[prost(string, tag = "3")]
    pub profile: String,
    #[prost(string, tag = "4")]
    pub reason: String,
    #[prost(string, tag = "5")]
    pub command_preview: String,
    #[prost(string, tag = "6")]
    pub approval_token: String,
    #[prost(string, tag = "7")]
    pub status: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentActiveGrant {
    #[prost(string, tag = "1")]
    pub grant_id: String,
    #[prost(string, tag = "2")]
    pub profile: String,
    #[prost(string, tag = "3")]
    pub scope: String,
    #[prost(bool, tag = "4")]
    pub revoked: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentShadowSnapshot {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub label: String,
    #[prost(uint64, tag = "3")]
    pub created_ms: u64,
    #[prost(string, tag = "4")]
    pub git_commit: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentProvenanceSummary {
    #[prost(string, tag = "1")]
    pub task_id: String,
    #[prost(string, tag = "2")]
    pub role: String,
    #[prost(string, tag = "3")]
    pub provider: String,
    #[prost(string, tag = "4")]
    pub model: String,
    #[prost(string, tag = "5")]
    pub status: String,
    #[prost(string, tag = "6")]
    pub prompt: String,
    #[prost(uint64, tag = "7")]
    pub created_ms: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentRunReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub prompt: String,
    #[prost(string, tag = "3")]
    pub role: String,
    #[prost(string, tag = "4")]
    pub active_file: String,
    #[prost(string, tag = "5")]
    pub provider_override: String,
    #[prost(string, tag = "6")]
    pub model_override: String,
    #[prost(string, tag = "7")]
    pub base_url_override: String,
    #[prost(string, tag = "8")]
    pub api_key_override: String,
    #[prost(string, tag = "9")]
    pub egress_mode: String,
    #[prost(string, tag = "10")]
    pub implementer_model: String,
    #[prost(bool, tag = "11")]
    pub enable_package_proxy: bool,
    #[prost(bool, tag = "12")]
    pub proxy_offline_only: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentRunResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub task_id: String,
    #[prost(string, tag = "3")]
    pub status: String,
    #[prost(string, tag = "4")]
    pub assistant_summary: String,
    #[prost(string, tag = "5")]
    pub role: String,
    #[prost(string, tag = "6")]
    pub provider: String,
    #[prost(string, tag = "7")]
    pub model: String,
    #[prost(string, tag = "8")]
    pub model_source_layer: String,
    #[prost(string, repeated, tag = "9")]
    pub binding_warnings: Vec<String>,
    #[prost(string, repeated, tag = "10")]
    pub loaded_instructions: Vec<String>,
    #[prost(string, repeated, tag = "11")]
    pub degradations: Vec<String>,
    #[prost(uint64, tag = "12")]
    pub input_tokens: u64,
    #[prost(uint64, tag = "13")]
    pub output_tokens: u64,
    #[prost(string, tag = "14")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentCancelReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub task_id: String,
    #[prost(bool, tag = "3")]
    pub pause_after_step: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentCancelResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPatchDecisionReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub patch_id: String,
    #[prost(bool, tag = "3")]
    pub approved: bool,
    #[prost(bool, tag = "4")]
    pub is_trusted_input: bool,
    #[prost(string, tag = "5")]
    pub approval_token: String,
    #[prost(string, repeated, tag = "6")]
    pub dirty_files: Vec<String>,
    #[prost(uint32, repeated, tag = "7")]
    pub accepted_hunks: Vec<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPatchDecisionResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub patch_id: String,
    #[prost(string, tag = "3")]
    pub status: String,
    #[prost(string, tag = "4")]
    pub snapshot_id: String,
    #[prost(string, tag = "5")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPatchBatchItem {
    #[prost(string, tag = "1")]
    pub patch_id: String,
    #[prost(string, tag = "2")]
    pub approval_token: String,
    #[prost(uint32, repeated, tag = "3")]
    pub accepted_hunks: Vec<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPatchBatchDecisionReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(message, repeated, tag = "2")]
    pub items: Vec<AgentPatchBatchItem>,
    #[prost(bool, tag = "3")]
    pub approved: bool,
    #[prost(bool, tag = "4")]
    pub is_trusted_input: bool,
    #[prost(string, repeated, tag = "5")]
    pub dirty_files: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPatchBatchDecisionResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, repeated, tag = "2")]
    pub applied_patch_ids: Vec<String>,
    #[prost(string, tag = "3")]
    pub snapshot_id: String,
    #[prost(string, repeated, tag = "4")]
    pub conflicted_paths: Vec<String>,
    #[prost(string, tag = "5")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPatchRebaseReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub patch_id: String,
    #[prost(bool, tag = "3")]
    pub is_trusted_input: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPatchRebaseResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub patch_id: String,
    #[prost(string, tag = "3")]
    pub status: String,
    #[prost(string, tag = "4")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentGrantDecisionReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub request_id: String,
    #[prost(bool, tag = "3")]
    pub approved: bool,
    #[prost(bool, tag = "4")]
    pub is_trusted_input: bool,
    #[prost(string, tag = "5")]
    pub approval_token: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentGrantDecisionResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub request_id: String,
    #[prost(string, tag = "3")]
    pub grant_id: String,
    #[prost(string, tag = "4")]
    pub status: String,
    #[prost(string, tag = "5")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentStatusReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct AgentActiveTaskProto {
    #[prost(string, tag = "1")]
    pub task_id: String,
    #[prost(string, tag = "2")]
    pub session_id: String,
    #[prost(string, tag = "3")]
    pub title: String,
    #[prost(string, tag = "4")]
    pub mode: String,
    #[prost(string, tag = "5")]
    pub role: String,
    #[prost(string, tag = "6")]
    pub status: String,
    #[prost(uint32, tag = "7")]
    pub current_step: u32,
    #[prost(string, tag = "9")]
    pub active_tool: String,
    #[prost(uint64, tag = "10")]
    pub started_ms: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentStatusResp {
    #[prost(string, tag = "1")]
    pub active_task_id: String,
    #[prost(string, tag = "2")]
    pub active_task_status: String,
    #[prost(message, repeated, tag = "3")]
    pub roles: Vec<AgentRoleInfo>,
    #[prost(message, repeated, tag = "4")]
    pub pending_patches: Vec<AgentPendingPatch>,
    #[prost(message, repeated, tag = "5")]
    pub pending_grants: Vec<AgentPendingGrant>,
    #[prost(message, repeated, tag = "6")]
    pub active_grants: Vec<AgentActiveGrant>,
    #[prost(message, repeated, tag = "7")]
    pub snapshots: Vec<AgentShadowSnapshot>,
    #[prost(uint64, tag = "8")]
    pub audit_head_seq: u64,
    #[prost(string, tag = "9")]
    pub audit_head_hash: String,
    #[prost(bool, tag = "10")]
    pub audit_ok: bool,
    #[prost(message, repeated, tag = "11")]
    pub pending_questions: Vec<AgentPendingQuestionProto>,
    #[prost(message, repeated, tag = "12")]
    pub background_procs: Vec<AgentBgProcProto>,
    #[prost(message, repeated, tag = "13")]
    pub custom_commands: Vec<AgentCustomCommandProto>,
    #[prost(string, tag = "14")]
    pub memory_summary: String,
    #[prost(string, tag = "15")]
    pub code_index_summary: String,
    #[prost(message, repeated, tag = "16")]
    pub active_tasks: Vec<AgentActiveTaskProto>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentGitDraftReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub provider_override: String,
    #[prost(string, tag = "3")]
    pub model_override: String,
    #[prost(string, tag = "4")]
    pub base_url_override: String,
    #[prost(string, tag = "5")]
    pub api_key_override: String,
    #[prost(string, tag = "6")]
    pub egress_mode_override: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentGitDraftResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub commit_message: String,
    #[prost(string, tag = "3")]
    pub pr_title: String,
    #[prost(string, tag = "4")]
    pub pr_body: String,
    #[prost(bool, tag = "5")]
    pub suggest_signoff: bool,
    #[prost(string, tag = "6")]
    pub changed_summary: String,
    #[prost(string, tag = "7")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentInlineEditReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub file_path: String,
    #[prost(string, tag = "3")]
    pub selected_text: String,
    #[prost(string, tag = "4")]
    pub prefix_context: String,
    #[prost(string, tag = "5")]
    pub suffix_context: String,
    #[prost(string, tag = "6")]
    pub instruction: String,
    #[prost(string, tag = "7")]
    pub provider_override: String,
    #[prost(string, tag = "8")]
    pub model_override: String,
    #[prost(string, tag = "9")]
    pub base_url_override: String,
    #[prost(string, tag = "10")]
    pub api_key_override: String,
    #[prost(string, tag = "11")]
    pub egress_mode_override: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentInlineEditResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub replacement: String,
    #[prost(string, tag = "3")]
    pub unified_diff: String,
    #[prost(string, tag = "4")]
    pub message: String,
    #[prost(string, tag = "5")]
    pub provider: String,
    #[prost(string, tag = "6")]
    pub model: String,
    #[prost(uint64, tag = "7")]
    pub input_tokens: u64,
    #[prost(uint64, tag = "8")]
    pub output_tokens: u64,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct AgentCustomCommandProto {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub description: String,
    #[prost(string, tag = "3")]
    pub template: String,
    #[prost(string, tag = "4")]
    pub source_path: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentBgProcProto {
    #[prost(string, tag = "1")]
    pub bg_id: String,
    #[prost(string, tag = "2")]
    pub command_preview: String,
    #[prost(string, tag = "3")]
    pub backend_name: String,
    #[prost(uint32, tag = "4")]
    pub pid: u32,
    #[prost(bool, tag = "5")]
    pub running: bool,
    #[prost(int32, tag = "6")]
    pub exit_code: i32,
    #[prost(bool, tag = "7")]
    pub has_exit_code: bool,
    #[prost(uint64, tag = "8")]
    pub elapsed_ms: u64,
    #[prost(uint64, tag = "9")]
    pub total_bytes: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentBgProcStopReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub bg_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentBgProcStopResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentPendingQuestionProto {
    #[prost(string, tag = "1")]
    pub question_id: String,
    #[prost(string, tag = "2")]
    pub task_id: String,
    #[prost(string, tag = "3")]
    pub session_id: String,
    #[prost(string, tag = "4")]
    pub question: String,
    #[prost(string, repeated, tag = "5")]
    pub options: Vec<String>,
    #[prost(bool, tag = "6")]
    pub allow_multiple: bool,
    #[prost(uint64, tag = "7")]
    pub created_ms: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSteerReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub task_id: String,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSteerResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(uint32, tag = "2")]
    pub pending_count: u32,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentQuestionAnswerReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub question_id: String,
    #[prost(string, repeated, tag = "3")]
    pub selected_options: Vec<String>,
    #[prost(string, tag = "4")]
    pub free_text: String,
    #[prost(bool, tag = "5")]
    pub skipped: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentQuestionAnswerResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentAuditVerifyReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentAuditVerifyResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(uint64, tag = "2")]
    pub entry_count: u64,
    #[prost(uint64, tag = "3")]
    pub head_seq: u64,
    #[prost(string, tag = "4")]
    pub head_hash: String,
    #[prost(uint64, tag = "5")]
    pub checkpoint_seq: u64,
    #[prost(string, tag = "6")]
    pub summary: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentAuditExportReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(bool, tag = "2")]
    pub confirmed: bool,
    #[prost(string, tag = "3")]
    pub exporter: String,
    #[prost(string, tag = "4")]
    pub dest_path: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentAuditExportResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(uint64, tag = "2")]
    pub exported_count: u64,
    #[prost(string, tag = "3")]
    pub dest_path: String,
    #[prost(string, tag = "4")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentProvenanceReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub task_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentProvenanceResp {
    #[prost(message, repeated, tag = "1")]
    pub entries: Vec<AgentProvenanceSummary>,
    #[prost(string, tag = "2")]
    pub detail_json: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentRollbackReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub snapshot_id: String,
    #[prost(bool, tag = "3")]
    pub is_trusted_input: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentRollbackResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub snapshot_id: String,
    #[prost(string, tag = "3")]
    pub message: String,
}

/// `StreamKind::AgentEvents` 订阅初始化帧。
#[derive(Clone, PartialEq, Message)]
pub struct AgentEventsSubReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
}

/// `StreamKind::AgentEvents` 服务端流式推送事件帧。
#[derive(Clone, PartialEq, Message)]
pub struct AgentStreamEvent {
    #[prost(string, tag = "1")]
    pub task_id: String,
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(string, tag = "3")]
    pub delta: String,
    #[prost(string, tag = "4")]
    pub detail_json: String,
    #[prost(uint64, tag = "5")]
    pub timestamp_ms: u64,
}

/// 控制流统一信封：`id` 对应请求/响应匹配编号。
#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionSummaryProto {
    #[prost(string, tag = "1")]
    pub session_id: String,
    #[prost(string, tag = "2")]
    pub title: String,
    #[prost(string, tag = "3")]
    pub mode: String,
    #[prost(string, tag = "4")]
    pub role: String,
    #[prost(string, tag = "5")]
    pub provider: String,
    #[prost(string, tag = "6")]
    pub model: String,
    #[prost(string, tag = "7")]
    pub status: String,
    #[prost(uint32, tag = "8")]
    pub message_count: u32,
    #[prost(uint64, tag = "9")]
    pub updated_ms: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionListReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionListResp {
    #[prost(message, repeated, tag = "1")]
    pub sessions: Vec<AgentSessionSummaryProto>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionGetReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub session_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionGetResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub session_json: String,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionTurnReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub session_id: String,
    #[prost(string, tag = "3")]
    pub prompt: String,
    #[prost(string, tag = "4")]
    pub mode: String,
    #[prost(string, tag = "5")]
    pub role: String,
    #[prost(string, tag = "6")]
    pub active_file: String,
    #[prost(string, tag = "7")]
    pub provider_override: String,
    #[prost(string, tag = "8")]
    pub model_override: String,
    #[prost(string, tag = "9")]
    pub base_url_override: String,
    #[prost(string, tag = "10")]
    pub api_key_override: String,
    #[prost(string, tag = "11")]
    pub egress_mode_override: String,
    #[prost(string, repeated, tag = "12")]
    pub dirty_files: Vec<String>,
    #[prost(bool, tag = "14")]
    pub enable_package_proxy: bool,
    #[prost(bool, tag = "15")]
    pub proxy_offline_only: bool,
    #[prost(string, repeated, tag = "16")]
    pub image_paths: Vec<String>,
    #[prost(message, repeated, tag = "17")]
    pub inline_images: Vec<AgentInlineImageProto>,
    #[prost(string, tag = "18")]
    pub reasoning_effort: String,
    #[prost(string, tag = "19")]
    pub ide_context: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentInlineImageProto {
    #[prost(string, tag = "1")]
    pub filename: String,
    #[prost(string, tag = "2")]
    pub mime: String,
    #[prost(bytes, tag = "3")]
    pub data: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionTurnResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub session_id: String,
    #[prost(string, tag = "3")]
    pub task_id: String,
    #[prost(string, tag = "4")]
    pub status: String,
    #[prost(string, tag = "5")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentAvailableModelProto {
    #[prost(string, tag = "1")]
    pub provider: String,
    #[prost(string, tag = "2")]
    pub provider_name: String,
    #[prost(string, tag = "3")]
    pub id: String,
    #[prost(string, tag = "4")]
    pub display_name: String,
    #[prost(bool, tag = "5")]
    pub supports_vision: bool,
    #[prost(bool, tag = "6")]
    pub supports_reasoning: bool,
    #[prost(uint32, tag = "7")]
    pub context_window: u32,
    #[prost(string, tag = "8")]
    pub source: String,
    #[prost(string, tag = "9")]
    pub provider_kind: String,
    #[prost(bool, tag = "10")]
    pub supports_reasoning_effort: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentProviderConnectionProto {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(string, tag = "3")]
    pub display_name: String,
    #[prost(string, tag = "4")]
    pub base_url: String,
    #[prost(string, tag = "5")]
    pub default_base_url: String,
    #[prost(string, tag = "6")]
    pub api_key_env: String,
    #[prost(bool, tag = "7")]
    pub is_local: bool,
    #[prost(bool, tag = "8")]
    pub has_credential: bool,
    #[prost(string, tag = "9")]
    pub credential_source: String,
    #[prost(string, repeated, tag = "10")]
    pub fetched_models: Vec<String>,
    #[prost(bool, tag = "11")]
    pub models_fetched_live: bool,
    #[prost(string, tag = "12")]
    pub fetch_error: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentProviderPresetProto {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub display_name: String,
    #[prost(string, tag = "3")]
    pub default_base_url: String,
    #[prost(string, tag = "4")]
    pub default_model: String,
    #[prost(string, repeated, tag = "5")]
    pub suggested_models: Vec<String>,
    #[prost(string, tag = "6")]
    pub api_key_env: String,
    #[prost(bool, tag = "7")]
    pub is_local: bool,
    #[prost(bool, tag = "8")]
    pub has_credential: bool,
    #[prost(string, tag = "9")]
    pub credential_source: String,
    #[prost(string, tag = "10")]
    pub configured_base_url: String,
    #[prost(string, repeated, tag = "11")]
    pub fetched_models: Vec<String>,
    #[prost(bool, tag = "12")]
    pub models_fetched_live: bool,
    #[prost(string, tag = "13")]
    pub fetch_error: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentRoleBindingProto {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub title: String,
    #[prost(string, tag = "3")]
    pub description: String,
    #[prost(string, tag = "4")]
    pub source: String,
    #[prost(string, tag = "5")]
    pub template_model: String,
    #[prost(string, tag = "6")]
    pub configured_binding: String,
    #[prost(string, repeated, tag = "7")]
    pub configured_fallbacks: Vec<String>,
    #[prost(string, tag = "8")]
    pub effective_provider: String,
    #[prost(string, tag = "9")]
    pub effective_model: String,
    #[prost(string, tag = "10")]
    pub source_layer: String,
    #[prost(string, repeated, tag = "11")]
    pub warnings: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentRoleBindingUpdateProto {
    #[prost(string, tag = "1")]
    pub role: String,
    #[prost(string, tag = "2")]
    pub binding: String,
    #[prost(string, repeated, tag = "3")]
    pub fallbacks: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
#[prost(skip_debug)]
pub struct ProviderCheckReq {
    #[prost(string, tag = "1")]
    pub provider: String,
    #[prost(string, tag = "2")]
    pub model: String,
    #[prost(string, tag = "3")]
    pub base_url: String,
    #[prost(string, tag = "4")]
    pub egress_mode: String,
    #[prost(string, tag = "5")]
    pub api_key: String,
    #[prost(string, tag = "6")]
    pub saved_connection_id: String,
    #[prost(string, tag = "7")]
    pub provider_kind: String,
}

impl std::fmt::Debug for ProviderCheckReq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderCheckReq").finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct ProviderCheckResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentProviderConfigReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(bool, tag = "2")]
    pub save: bool,
    #[prost(string, tag = "3")]
    pub default_provider: String,
    #[prost(string, tag = "4")]
    pub default_model: String,
    #[prost(string, tag = "5")]
    pub base_url: String,
    #[prost(string, tag = "6")]
    pub egress_mode: String,
    #[prost(string, tag = "7")]
    pub api_key: String,
    #[prost(bool, tag = "8")]
    pub save_roles: bool,
    #[prost(message, repeated, tag = "9")]
    pub role_updates: Vec<AgentRoleBindingUpdateProto>,
    #[prost(bool, tag = "12")]
    pub ignore_same_model_review_warning: bool,
    #[prost(bool, tag = "13")]
    pub require_verification_before_finish: bool,
    #[prost(bool, tag = "14")]
    pub enable_project_hooks: bool,
    #[prost(string, tag = "15")]
    pub reasoning_effort: String,
    #[prost(bool, tag = "16")]
    pub save_provider_only: bool,
    #[prost(bool, tag = "17")]
    pub clear_api_key: bool,
    #[prost(bool, tag = "18")]
    pub refresh_models: bool,
    #[prost(bool, tag = "19")]
    pub connection_save: bool,
    #[prost(bool, tag = "20")]
    pub connection_delete: bool,
    #[prost(string, tag = "21")]
    pub connection_id: String,
    #[prost(string, tag = "22")]
    pub connection_kind: String,
    #[prost(string, tag = "23")]
    pub connection_display_name: String,
    #[prost(uint32, tag = "24")]
    pub max_budget_cents: u32,
    #[prost(string, tag = "25")]
    pub web_search_provider: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentProviderConfigResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub default_provider: String,
    #[prost(string, tag = "3")]
    pub default_model: String,
    #[prost(string, tag = "4")]
    pub base_url: String,
    #[prost(string, tag = "5")]
    pub egress_mode: String,
    #[prost(message, repeated, tag = "6")]
    pub presets: Vec<AgentProviderPresetProto>,
    #[prost(string, tag = "7")]
    pub message: String,
    #[prost(message, repeated, tag = "8")]
    pub roles: Vec<AgentRoleBindingProto>,
    #[prost(bool, tag = "11")]
    pub ignore_same_model_review_warning: bool,
    #[prost(bool, tag = "12")]
    pub require_verification_before_finish: bool,
    #[prost(bool, tag = "13")]
    pub enable_project_hooks: bool,
    #[prost(string, tag = "14")]
    pub reasoning_effort: String,
    #[prost(message, repeated, tag = "15")]
    pub available_models: Vec<AgentAvailableModelProto>,
    #[prost(string, tag = "16")]
    pub auto_resolved_label: String,
    #[prost(message, repeated, tag = "17")]
    pub connections: Vec<AgentProviderConnectionProto>,
    #[prost(string, repeated, tag = "18")]
    pub config_notices: Vec<String>,
    #[prost(string, tag = "19")]
    pub config_error: String,
    /// 普通配置诊断（如未知配置键），和连接迁移提示分开显示。
    #[prost(string, repeated, tag = "20")]
    pub config_warnings: Vec<String>,
    /// 会导致配置回退或越界的错误诊断，不能当作可关闭的普通提示。
    #[prost(string, repeated, tag = "21")]
    pub config_errors: Vec<String>,
    #[prost(uint32, tag = "22")]
    pub max_budget_cents: u32,
    #[prost(string, tag = "23")]
    pub web_search_provider: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionDeleteReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub session_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionDeleteResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpToolInfo {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub namespaced_name: String,
    #[prost(string, tag = "3")]
    pub description: String,
    #[prost(string, tag = "4")]
    pub input_schema_json: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpResourceInfo {
    #[prost(string, tag = "1")]
    pub uri: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub description: String,
    #[prost(string, tag = "4")]
    pub mime_type: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpResourceTemplateInfo {
    #[prost(string, tag = "1")]
    pub uri_template: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub description: String,
    #[prost(string, tag = "4")]
    pub mime_type: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpPromptArgInfo {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub description: String,
    #[prost(bool, tag = "3")]
    pub required: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpPromptInfo {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub description: String,
    #[prost(message, repeated, tag = "3")]
    pub arguments: Vec<AgentMcpPromptArgInfo>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpServerInfo {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub scope: String,
    #[prost(string, tag = "3")]
    pub command_preview: String,
    #[prost(string, repeated, tag = "4")]
    pub env_keys: Vec<String>,
    #[prost(string, repeated, tag = "5")]
    pub capabilities: Vec<String>,
    #[prost(bool, tag = "6")]
    pub allow_network: bool,
    #[prost(bool, tag = "7")]
    pub enabled: bool,
    #[prost(bool, tag = "8")]
    pub trusted: bool,
    #[prost(string, tag = "9")]
    pub status: String,
    #[prost(string, tag = "10")]
    pub fingerprint: String,
    #[prost(uint32, tag = "11")]
    pub consecutive_failures: u32,
    #[prost(string, tag = "12")]
    pub last_error: String,
    #[prost(message, repeated, tag = "13")]
    pub tools: Vec<AgentMcpToolInfo>,
    #[prost(string, tag = "14")]
    pub transport: String,
    #[prost(string, tag = "15")]
    pub url: String,
    #[prost(message, repeated, tag = "16")]
    pub resources: Vec<AgentMcpResourceInfo>,
    #[prost(message, repeated, tag = "17")]
    pub resource_templates: Vec<AgentMcpResourceTemplateInfo>,
    #[prost(message, repeated, tag = "18")]
    pub prompts: Vec<AgentMcpPromptInfo>,
    #[prost(string, repeated, tag = "19")]
    pub recent_logs: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpListReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpListResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(message, repeated, tag = "2")]
    pub servers: Vec<AgentMcpServerInfo>,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpUpsertReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub scope: String,
    #[prost(string, tag = "4")]
    pub command: String,
    #[prost(string, repeated, tag = "5")]
    pub args: Vec<String>,
    #[prost(string, repeated, tag = "6")]
    pub env_pairs: Vec<String>,
    #[prost(string, repeated, tag = "7")]
    pub capabilities: Vec<String>,
    #[prost(bool, tag = "8")]
    pub allow_network: bool,
    #[prost(bool, tag = "9")]
    pub enabled: bool,
    #[prost(uint64, tag = "10")]
    pub timeout_ms: u64,
    #[prost(string, tag = "11")]
    pub transport: String,
    #[prost(string, tag = "12")]
    pub url: String,
    #[prost(string, repeated, tag = "13")]
    pub header_pairs: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpUpsertResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(message, optional, tag = "2")]
    pub server: Option<AgentMcpServerInfo>,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpTrustReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(bool, tag = "3")]
    pub trusted: bool,
    #[prost(bool, tag = "4")]
    pub enabled: bool,
    #[prost(bool, tag = "5")]
    pub is_trusted_input: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpTrustResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(message, optional, tag = "2")]
    pub server: Option<AgentMcpServerInfo>,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpDeleteReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub scope: String,
    #[prost(string, tag = "3")]
    pub name: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpDeleteResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpResourceReadReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub server_name: String,
    #[prost(string, tag = "3")]
    pub uri: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpResourceReadResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub content: String,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpPromptGetReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub server_name: String,
    #[prost(string, tag = "3")]
    pub prompt_name: String,
    #[prost(string, repeated, tag = "4")]
    pub arg_pairs: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentMcpPromptGetResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub content: String,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionCompactReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub session_id: String,
    #[prost(string, tag = "3")]
    pub focus_hint: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionCompactResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub session_id: String,
    #[prost(string, tag = "3")]
    pub mode: String,
    #[prost(uint64, tag = "4")]
    pub saved_chars: u64,
    #[prost(string, tag = "5")]
    pub summary: String,
    #[prost(string, tag = "6")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionSearchReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub query: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionSearchHitProto {
    #[prost(string, tag = "1")]
    pub session_id: String,
    #[prost(string, tag = "2")]
    pub title: String,
    #[prost(string, tag = "3")]
    pub mode: String,
    #[prost(string, tag = "4")]
    pub role: String,
    #[prost(string, tag = "5")]
    pub provider: String,
    #[prost(string, tag = "6")]
    pub model: String,
    #[prost(string, tag = "7")]
    pub status: String,
    #[prost(uint32, tag = "8")]
    pub message_count: u32,
    #[prost(uint64, tag = "9")]
    pub updated_ms: u64,
    #[prost(string, tag = "10")]
    pub matched_snippet: String,
    #[prost(string, tag = "11")]
    pub matched_in: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionSearchResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(message, repeated, tag = "2")]
    pub hits: Vec<AgentSessionSearchHitProto>,
    #[prost(string, tag = "3")]
    pub message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionBranchReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub session_id: String,
    #[prost(uint32, tag = "3")]
    pub target_message_index: u32,
    #[prost(string, tag = "4")]
    pub action: String,
    #[prost(bool, tag = "5")]
    pub is_trusted_input: bool,
    #[prost(string, repeated, tag = "6")]
    pub dirty_files: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AgentSessionBranchResp {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub session_id: String,
    #[prost(string, tag = "3")]
    pub restored_snapshot_id: String,
    #[prost(string, tag = "4")]
    pub session_json: String,
    #[prost(string, tag = "5")]
    pub message: String,
    #[prost(string, tag = "6")]
    pub pre_rewind_snapshot_id: String,
    #[prost(string, tag = "7")]
    pub rewound_prompt: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ControlEnvelope {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(
        oneof = "control_envelope::Payload",
        tags = "10, 11, 12, 13, 14, 15, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122, 123, 124, 125"
    )]
    pub payload: Option<control_envelope::Payload>,
}

pub mod control_envelope {
    use super::{
        AgentAuditExportReq, AgentAuditExportResp, AgentAuditVerifyReq, AgentAuditVerifyResp,
        AgentBgProcStopReq, AgentBgProcStopResp, AgentCancelReq, AgentCancelResp, AgentGitDraftReq,
        AgentGitDraftResp, AgentGrantDecisionReq, AgentGrantDecisionResp, AgentInlineEditReq,
        AgentInlineEditResp, AgentMcpDeleteReq, AgentMcpDeleteResp, AgentMcpListReq,
        AgentMcpListResp, AgentMcpPromptGetReq, AgentMcpPromptGetResp, AgentMcpResourceReadReq,
        AgentMcpResourceReadResp, AgentMcpTrustReq, AgentMcpTrustResp, AgentMcpUpsertReq,
        AgentMcpUpsertResp, AgentPatchBatchDecisionReq, AgentPatchBatchDecisionResp,
        AgentPatchDecisionReq, AgentPatchDecisionResp, AgentPatchRebaseReq, AgentPatchRebaseResp,
        AgentProvenanceReq, AgentProvenanceResp, AgentProviderConfigReq, AgentProviderConfigResp,
        AgentQuestionAnswerReq, AgentQuestionAnswerResp, AgentRollbackReq, AgentRollbackResp,
        AgentRunReq, AgentRunResp, AgentSessionBranchReq, AgentSessionBranchResp,
        AgentSessionCompactReq, AgentSessionCompactResp, AgentSessionDeleteReq,
        AgentSessionDeleteResp, AgentSessionGetReq, AgentSessionGetResp, AgentSessionListReq,
        AgentSessionListResp, AgentSessionSearchReq, AgentSessionSearchResp, AgentSessionTurnReq,
        AgentSessionTurnResp, AgentStatusReq, AgentStatusResp, AgentSteerReq, AgentSteerResp,
        CancelReq, ConfigInspectReq, ConfigInspectResp, ErrorResp, EventPollReq, EventPollResp,
        FsListReq, FsListResp, FsReadReq, FsReadResp, FsWriteReq, FsWriteResp, GitActionReq,
        GitActionResp, GitDiffReq, GitDiffResp, GitStatusReq, GitStatusResp, LspDocSyncReq,
        LspDocSyncResp, LspEnsureReq, LspEnsureResp, LspQueryReq, LspQueryResp, PingReq,
        PluginApplyReq, PluginApplyResp, PluginCatalogReq, PluginCatalogResp, PluginInvokeReq,
        PluginInvokeResp, PluginPreviewReq, PluginPreviewResp, PluginRequestStatusReq,
        PluginRequestStatusResp, PongResp, PortForwardReq, PortForwardResp, PtyKillReq,
        PtyKillResp, PtyListReq, PtyListResp, SearchReq, SearchResp, ServerInfoReq, ServerInfoResp,
    };

    #[derive(Clone, PartialEq, ::prost::Oneof)]
    pub enum Payload {
        #[prost(message, tag = "10")]
        Ping(PingReq),
        #[prost(message, tag = "11")]
        Pong(PongResp),
        #[prost(message, tag = "12")]
        ServerInfoReq(ServerInfoReq),
        #[prost(message, tag = "13")]
        ServerInfoResp(ServerInfoResp),
        #[prost(message, tag = "14")]
        Cancel(CancelReq),
        #[prost(message, tag = "15")]
        Error(ErrorResp),
        #[prost(message, tag = "20")]
        SearchReq(SearchReq),
        #[prost(message, tag = "21")]
        SearchResp(SearchResp),
        #[prost(message, tag = "22")]
        GitStatusReq(GitStatusReq),
        #[prost(message, tag = "23")]
        GitStatusResp(GitStatusResp),
        #[prost(message, tag = "24")]
        GitDiffReq(GitDiffReq),
        #[prost(message, tag = "25")]
        GitDiffResp(GitDiffResp),
        #[prost(message, tag = "26")]
        GitActionReq(GitActionReq),
        #[prost(message, tag = "27")]
        GitActionResp(GitActionResp),
        #[prost(message, tag = "28")]
        LspEnsureReq(LspEnsureReq),
        #[prost(message, tag = "29")]
        LspEnsureResp(LspEnsureResp),
        #[prost(message, tag = "30")]
        LspDocSyncReq(LspDocSyncReq),
        #[prost(message, tag = "31")]
        LspDocSyncResp(LspDocSyncResp),
        #[prost(message, tag = "32")]
        LspQueryReq(LspQueryReq),
        #[prost(message, tag = "33")]
        LspQueryResp(LspQueryResp),
        #[prost(message, tag = "34")]
        PtyListReq(PtyListReq),
        #[prost(message, tag = "35")]
        PtyListResp(PtyListResp),
        #[prost(message, tag = "36")]
        PtyKillReq(PtyKillReq),
        #[prost(message, tag = "37")]
        PtyKillResp(PtyKillResp),
        #[prost(message, tag = "38")]
        ConfigInspectReq(ConfigInspectReq),
        #[prost(message, tag = "39")]
        ConfigInspectResp(ConfigInspectResp),
        #[prost(message, tag = "40")]
        FsListReq(FsListReq),
        #[prost(message, tag = "41")]
        FsListResp(FsListResp),
        #[prost(message, tag = "42")]
        FsReadReq(FsReadReq),
        #[prost(message, tag = "43")]
        FsReadResp(FsReadResp),
        #[prost(message, tag = "44")]
        FsWriteReq(FsWriteReq),
        #[prost(message, tag = "45")]
        FsWriteResp(FsWriteResp),
        #[prost(message, tag = "46")]
        EventPollReq(EventPollReq),
        #[prost(message, tag = "47")]
        EventPollResp(EventPollResp),
        #[prost(message, tag = "48")]
        PortForwardReq(PortForwardReq),
        #[prost(message, tag = "49")]
        PortForwardResp(PortForwardResp),
        #[prost(message, tag = "50")]
        AgentRunReq(AgentRunReq),
        #[prost(message, tag = "51")]
        AgentRunResp(AgentRunResp),
        #[prost(message, tag = "52")]
        AgentCancelReq(AgentCancelReq),
        #[prost(message, tag = "53")]
        AgentCancelResp(AgentCancelResp),
        #[prost(message, tag = "54")]
        AgentPatchDecisionReq(AgentPatchDecisionReq),
        #[prost(message, tag = "55")]
        AgentPatchDecisionResp(AgentPatchDecisionResp),
        #[prost(message, tag = "56")]
        AgentGrantDecisionReq(AgentGrantDecisionReq),
        #[prost(message, tag = "57")]
        AgentGrantDecisionResp(AgentGrantDecisionResp),
        #[prost(message, tag = "58")]
        AgentStatusReq(AgentStatusReq),
        #[prost(message, tag = "59")]
        AgentStatusResp(AgentStatusResp),
        #[prost(message, tag = "60")]
        AgentAuditVerifyReq(AgentAuditVerifyReq),
        #[prost(message, tag = "61")]
        AgentAuditVerifyResp(AgentAuditVerifyResp),
        #[prost(message, tag = "62")]
        AgentAuditExportReq(AgentAuditExportReq),
        #[prost(message, tag = "63")]
        AgentAuditExportResp(AgentAuditExportResp),
        #[prost(message, tag = "64")]
        AgentProvenanceReq(AgentProvenanceReq),
        #[prost(message, tag = "65")]
        AgentProvenanceResp(AgentProvenanceResp),
        #[prost(message, tag = "66")]
        AgentRollbackReq(AgentRollbackReq),
        #[prost(message, tag = "67")]
        AgentRollbackResp(AgentRollbackResp),
        #[prost(message, tag = "68")]
        AgentSessionListReq(AgentSessionListReq),
        #[prost(message, tag = "69")]
        AgentSessionListResp(AgentSessionListResp),
        #[prost(message, tag = "70")]
        AgentSessionGetReq(AgentSessionGetReq),
        #[prost(message, tag = "71")]
        AgentSessionGetResp(AgentSessionGetResp),
        #[prost(message, tag = "72")]
        AgentSessionTurnReq(AgentSessionTurnReq),
        #[prost(message, tag = "73")]
        AgentSessionTurnResp(AgentSessionTurnResp),
        #[prost(message, tag = "74")]
        AgentProviderConfigReq(AgentProviderConfigReq),
        #[prost(message, tag = "75")]
        AgentProviderConfigResp(AgentProviderConfigResp),
        #[prost(message, tag = "76")]
        AgentSessionDeleteReq(AgentSessionDeleteReq),
        #[prost(message, tag = "77")]
        AgentSessionDeleteResp(AgentSessionDeleteResp),
        #[prost(message, tag = "78")]
        AgentMcpListReq(AgentMcpListReq),
        #[prost(message, tag = "79")]
        AgentMcpListResp(AgentMcpListResp),
        #[prost(message, tag = "80")]
        AgentMcpUpsertReq(AgentMcpUpsertReq),
        #[prost(message, tag = "81")]
        AgentMcpUpsertResp(AgentMcpUpsertResp),
        #[prost(message, tag = "82")]
        AgentMcpTrustReq(AgentMcpTrustReq),
        #[prost(message, tag = "83")]
        AgentMcpTrustResp(AgentMcpTrustResp),
        #[prost(message, tag = "84")]
        AgentMcpDeleteReq(AgentMcpDeleteReq),
        #[prost(message, tag = "85")]
        AgentMcpDeleteResp(AgentMcpDeleteResp),
        #[prost(message, tag = "86")]
        AgentSessionCompactReq(AgentSessionCompactReq),
        #[prost(message, tag = "87")]
        AgentSessionCompactResp(AgentSessionCompactResp),
        #[prost(message, tag = "88")]
        AgentSessionSearchReq(AgentSessionSearchReq),
        #[prost(message, tag = "89")]
        AgentSessionSearchResp(AgentSessionSearchResp),
        #[prost(message, tag = "90")]
        AgentSessionBranchReq(AgentSessionBranchReq),
        #[prost(message, tag = "91")]
        AgentSessionBranchResp(AgentSessionBranchResp),
        #[prost(message, tag = "92")]
        AgentPatchBatchDecisionReq(AgentPatchBatchDecisionReq),
        #[prost(message, tag = "93")]
        AgentPatchBatchDecisionResp(AgentPatchBatchDecisionResp),
        #[prost(message, tag = "94")]
        AgentPatchRebaseReq(AgentPatchRebaseReq),
        #[prost(message, tag = "95")]
        AgentPatchRebaseResp(AgentPatchRebaseResp),
        #[prost(message, tag = "96")]
        AgentSteerReq(AgentSteerReq),
        #[prost(message, tag = "97")]
        AgentSteerResp(AgentSteerResp),
        #[prost(message, tag = "98")]
        AgentQuestionAnswerReq(AgentQuestionAnswerReq),
        #[prost(message, tag = "99")]
        AgentQuestionAnswerResp(AgentQuestionAnswerResp),
        #[prost(message, tag = "100")]
        AgentBgProcStopReq(AgentBgProcStopReq),
        #[prost(message, tag = "101")]
        AgentBgProcStopResp(AgentBgProcStopResp),
        #[prost(message, tag = "102")]
        AgentGitDraftReq(AgentGitDraftReq),
        #[prost(message, tag = "103")]
        AgentGitDraftResp(AgentGitDraftResp),
        #[prost(message, tag = "104")]
        AgentInlineEditReq(AgentInlineEditReq),
        #[prost(message, tag = "105")]
        AgentInlineEditResp(AgentInlineEditResp),
        #[prost(message, tag = "106")]
        AgentMcpResourceReadReq(AgentMcpResourceReadReq),
        #[prost(message, tag = "107")]
        AgentMcpResourceReadResp(AgentMcpResourceReadResp),
        #[prost(message, tag = "108")]
        AgentMcpPromptGetReq(AgentMcpPromptGetReq),
        #[prost(message, tag = "109")]
        AgentMcpPromptGetResp(AgentMcpPromptGetResp),
        #[prost(message, tag = "110")]
        PluginCatalogReq(PluginCatalogReq),
        #[prost(message, tag = "111")]
        PluginCatalogResp(PluginCatalogResp),
        #[prost(message, tag = "112")]
        PluginPreviewReq(PluginPreviewReq),
        #[prost(message, tag = "113")]
        PluginPreviewResp(PluginPreviewResp),
        #[prost(message, tag = "114")]
        PluginApplyReq(PluginApplyReq),
        #[prost(message, tag = "115")]
        PluginApplyResp(PluginApplyResp),
        #[prost(message, tag = "116")]
        PluginInvokeReq(PluginInvokeReq),
        #[prost(message, tag = "117")]
        PluginInvokeResp(PluginInvokeResp),
        #[prost(message, tag = "118")]
        PluginRequestStatusReq(PluginRequestStatusReq),
        #[prost(message, tag = "119")]
        PluginRequestStatusResp(PluginRequestStatusResp),
        #[prost(message, tag = "120")]
        PluginManageReq(super::PluginManageReq),
        #[prost(message, tag = "121")]
        PluginManageResp(super::PluginManageResp),
        #[prost(message, tag = "122")]
        PluginUiSnapshotReq(super::PluginUiSnapshotReq),
        #[prost(message, tag = "123")]
        PluginUiSnapshotResp(super::PluginUiSnapshotResp),
        #[prost(message, tag = "124")]
        PluginUiActionReq(super::PluginUiActionReq),
        #[prost(message, tag = "125")]
        PluginUiActionResp(super::PluginUiActionResp),
    }
}

/// 在客户端与服务端版本区间内选取双方共同支持的最高版本。
pub fn negotiate_version(
    client_min: u32,
    client_max: u32,
    server_min: u32,
    server_max: u32,
) -> Option<u32> {
    if client_min > client_max || server_min > server_max {
        return None;
    }
    let low = client_min.max(server_min);
    let high = client_max.min(server_max);
    if low <= high { Some(high) } else { None }
}

/// 常量时间字节串比较，用于校验本地握手令牌。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len_diff = a.len() ^ b.len();
    let min_len = a.len().min(b.len());
    let mut diff = len_diff;
    for i in 0..min_len {
        diff |= usize::from(a[i] ^ b[i]);
    }
    diff == 0
}

/// 在已鉴权连接上订阅控制权、申请交接或登记本机写入。客户端不指定自己的身份。
#[derive(Clone, PartialEq, Message)]
pub struct WorkspaceRequest {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub action: String,
    #[prost(uint64, tag = "3")]
    pub ticket: u64,
    #[prost(string, repeated, tag = "4")]
    pub paths: Vec<String>,
    #[prost(bool, tag = "5")]
    pub watch_plugins: bool,
}

/// 订阅时立即返回完整状态。控制权或磁盘内容变化时再次推送。
#[derive(Clone, PartialEq, Message)]
pub struct WorkspaceAccess {
    #[prost(uint64, tag = "1")]
    pub client_id: u64,
    #[prost(uint64, tag = "2")]
    pub writer_id: u64,
    #[prost(uint64, tag = "3")]
    pub requester_id: u64,
    #[prost(uint64, tag = "4")]
    pub ticket: u64,
    #[prost(string, tag = "5")]
    pub requested_root: String,
    #[prost(string, tag = "6")]
    pub canonical_root: String,
    #[prost(string, repeated, tag = "7")]
    pub blocked_paths: Vec<String>,
    #[prost(uint64, tag = "8")]
    pub revision: u64,
    #[prost(string, tag = "9")]
    pub error: String,
    #[prost(message, optional, tag = "10")]
    pub plugin_catalog_changed: Option<PluginCatalogChanged>,
    #[prost(message, optional, tag = "11")]
    pub plugin_ui_changed: Option<PluginUiChanged>,
}
#[cfg(test)]
mod v2_tests {
    use super::*;

    #[test]
    fn protocol_v2_messages_roundtrip() {
        assert_eq!(PROTOCOL_VERSION_MIN, 2);
        assert_eq!(PROTOCOL_VERSION_MAX, 2);
        let req = AgentProviderConfigReq {
            connection_save: true,
            connection_delete: true,
            connection_id: "deepseek-1".into(),
            connection_kind: "deepseek".into(),
            connection_display_name: "DeepSeek A".into(),
            ..Default::default()
        };
        let raw = req.encode_to_vec();
        let back = AgentProviderConfigReq::decode(raw.as_slice()).unwrap();
        assert!(back.connection_save && back.connection_delete);
        assert_eq!(back.connection_id, "deepseek-1");
        assert_eq!(back.connection_kind, "deepseek");
        assert_eq!(back.connection_display_name, "DeepSeek A");

        let conn = AgentProviderConnectionProto {
            id: "deepseek-1".into(),
            kind: "deepseek".into(),
            display_name: "DeepSeek A".into(),
            base_url: "https://api.deepseek.com".into(),
            default_base_url: "https://api.deepseek.com".into(),
            api_key_env: "DEEPSEEK_API_KEY".into(),
            is_local: false,
            has_credential: true,
            credential_source: "credentials".into(),
            fetched_models: vec!["deepseek-chat".into()],
            models_fetched_live: true,
            fetch_error: String::new(),
        };
        let resp = AgentProviderConfigResp {
            connections: vec![conn],
            config_notices: vec!["迁移提示".into()],
            config_error: "凭据文件不可读".into(),
            config_warnings: vec!["agent.foo: 未知配置键".into()],
            config_errors: vec!["agent.egress_mode: 未知值".into()],
            ..Default::default()
        };
        let back = AgentProviderConfigResp::decode(resp.encode_to_vec().as_slice()).unwrap();
        assert_eq!(back.connections[0].id, "deepseek-1");
        assert_eq!(back.config_notices, vec!["迁移提示"]);
        assert_eq!(back.config_error, "凭据文件不可读");
        assert_eq!(back.config_warnings, vec!["agent.foo: 未知配置键"]);
        assert_eq!(back.config_errors, vec!["agent.egress_mode: 未知值"]);

        let model = AgentAvailableModelProto {
            provider: "deepseek-1".into(),
            provider_kind: "deepseek".into(),
            supports_reasoning_effort: false,
            ..Default::default()
        };
        let back = AgentAvailableModelProto::decode(model.encode_to_vec().as_slice()).unwrap();
        assert_eq!(back.provider_kind, "deepseek");
        assert!(!back.supports_reasoning_effort);

        let check = ProviderCheckReq {
            saved_connection_id: "deepseek-1".into(),
            provider_kind: "deepseek".into(),
            ..Default::default()
        };
        let back = ProviderCheckReq::decode(check.encode_to_vec().as_slice()).unwrap();
        assert_eq!(back.saved_connection_id, "deepseek-1");
        assert_eq!(back.provider_kind, "deepseek");
        assert!(negotiate_version(1, 1, 2, 2).is_none());
        assert_eq!(negotiate_version(2, 2, 2, 2), Some(2));
    }

    #[test]
    fn hello_v2_compat() {
        #[derive(Clone, PartialEq, Message)]
        struct LegacyHelloReq {
            #[prost(uint32, tag = "1")]
            min_version: u32,
            #[prost(uint32, tag = "2")]
            max_version: u32,
            #[prost(string, tag = "3")]
            client_id: String,
            #[prost(string, tag = "4")]
            client_version: String,
            #[prost(string, tag = "5")]
            token: String,
        }
        #[derive(Clone, PartialEq, Message)]
        struct LegacyResp {
            #[prost(bool, tag = "1")]
            accepted: bool,
            #[prost(uint32, tag = "2")]
            chosen_version: u32,
            #[prost(string, tag = "3")]
            server_version: String,
            #[prost(uint32, tag = "4")]
            server_pid: u32,
            #[prost(string, tag = "5")]
            error_message: String,
        }
        let legacy = LegacyHelloReq {
            min_version: 2,
            max_version: 2,
            client_id: "old".into(),
            client_version: "0.3.2".into(),
            token: "tok".into(),
        }
        .encode_to_vec();
        assert!(
            HelloReq::decode(legacy.as_slice())
                .unwrap()
                .features
                .is_empty()
        );
        let first = HelloResp {
            accepted: true,
            chosen_version: 2,
            server_version: "0.3.2".into(),
            server_pid: 42,
            error_message: String::new(),
            features: vec!["plugin_catalog_v1".into()],
        };
        assert_eq!(first.chosen_version, 2);
        assert!(negotiate_plugins(&first.features, false).is_empty());
        assert_eq!(
            negotiate_plugins(&first.features, true),
            vec!["plugin_catalog_v1".to_string()]
        );
        assert!(
            LegacyResp::decode(first.encode_to_vec().as_slice())
                .unwrap()
                .accepted
        );
    }

    #[test]
    fn plugin_frames_roundtrip() {
        let inst = PluginInstance {
            workspace: "/ws/a".into(),
            plugin_id: "acme.review".into(),
            instance_id: "inst-1".into(),
            generation: 2,
        };
        let target = PluginTarget {
            full_name: "acme.review:check".into(),
            instance: Some(inst.clone()),
        };
        let payloads = vec![
            control_envelope::Payload::PluginCatalogReq(PluginCatalogReq {
                workspace_root: "/ws/a".into(),
                known_revision: Some(1),
            }),
            control_envelope::Payload::PluginCatalogResp(PluginCatalogResp {
                revision: 2,
                unchanged: false,
                entries: vec![PluginCatalogEntryProto {
                    full_name: "acme.review:check".into(),
                    kind: "command".into(),
                    local_name: "check".into(),
                    title: "变更评审".into(),
                    source_label: "local".into(),
                    instance: Some(inst.clone()),
                    execution_side: "server".into(),
                    description: "检查改动".into(),
                    default_key: "Ctrl+N".into(),
                    theme_overlay: Some(PluginThemeOverlayProto {
                        has_accent: true,
                        accent_r: 10,
                        accent_g: 20,
                        accent_b: 30,
                        accent_a: 255,
                    }),
                    highlight_query: Some(PluginHighlightQueryProto {
                        language: "rust".into(),
                        query_source: "(identifier) @function".into(),
                    }),
                }],
                packages: vec![PluginPackageStatusProto {
                    plugin_id: "acme.review".into(),
                    name: "评审助手".into(),
                    version: "1.0.0".into(),
                    content_sha256: "a".repeat(64),
                    source_label: "local".into(),
                    installed: true,
                    enabled: true,
                    state: "Loaded".into(),
                    error_message: String::new(),
                    instance: Some(inst.clone()),
                }],
                keybindings: vec![PluginKeybindingProto {
                    command: "acme.review:check".into(),
                    chord: "Ctrl+N".into(),
                    instance: Some(inst.clone()),
                    source_label: "local".into(),
                }],
            }),
            control_envelope::Payload::PluginPreviewReq(PluginPreviewReq {
                workspace_root: "/ws/a".into(),
                source_dir: "/tmp/acme.review".into(),
                local_proof: "proof-1".into(),
            }),
            control_envelope::Payload::PluginPreviewResp(PluginPreviewResp {
                ticket: "tkt-1".into(),
                source: "local".into(),
                version: "1.0.0".into(),
                digest: "b".repeat(64),
                contributions: vec![PluginPreviewContributionProto {
                    kind: "command".into(),
                    local_name: "check".into(),
                    title: "check".into(),
                }],
                expires_ms: 1798270300000,
                plugin_id: "acme.review".into(),
                name: "评审助手".into(),
                capabilities: vec![PluginPreviewCapabilityProto {
                    resource: "fs".into(),
                    action: "read".into(),
                    scope: vec!["workspace/**".into()],
                }],
                runs_external_code: false,
            }),
            control_envelope::Payload::PluginApplyReq(PluginApplyReq {
                workspace_root: "/ws/a".into(),
                action: "install_enable".into(),
                ticket: "tkt-1".into(),
                package: Some(PluginPackageIdentityProto {
                    plugin_id: "acme.review".into(),
                    source: "local".into(),
                    version: "1.0.0".into(),
                    content_sha256: "b".repeat(64),
                }),
                expected_revision: Some(0),
                request_id: "req-1".into(),
                local_proof: "proof-1".into(),
            }),
            control_envelope::Payload::PluginApplyResp(PluginApplyResp {
                installed: true,
                enabled: true,
                revision: 1,
                error_message: String::new(),
                plugin_id: "acme.review".into(),
            }),
            control_envelope::Payload::PluginInvokeReq(PluginInvokeReq {
                workspace_root: "/ws/a".into(),
                command: Some(target.clone()),
                args: "src/lib.rs".into(),
                role: Some(target),
                request_id: "req-2".into(),
                turn: Some(Box::new(AgentSessionTurnReq {
                    workspace_root: "/ws/a".into(),
                    ..Default::default()
                })),
            }),
            control_envelope::Payload::PluginInvokeResp(PluginInvokeResp {
                command_output: None,
                turn: Some(AgentSessionTurnResp {
                    session_id: "sess-1".into(),
                    task_id: "task-1".into(),
                    ..Default::default()
                }),
            }),
            control_envelope::Payload::PluginRequestStatusReq(PluginRequestStatusReq {
                workspace_root: "/ws/a".into(),
                request_id: "req-2".into(),
            }),
            control_envelope::Payload::PluginRequestStatusResp(PluginRequestStatusResp {
                state: "completed".into(),
                apply: None,
                invoke: Some(PluginInvokeResp {
                    command_output: None,
                    turn: Some(AgentSessionTurnResp {
                        session_id: "sess-1".into(),
                        task_id: "task-1".into(),
                        ..Default::default()
                    }),
                }),
                error_code: String::new(),
                error_message: String::new(),
            }),
            control_envelope::Payload::PluginUiSnapshotReq(PluginUiSnapshotReq {
                workspace_root: "/ws/a".into(),
                plugin_id: "builtin.ui_demo".into(),
                view_id: "drawer_inspector".into(),
                known_revision: Some(2),
            }),
            control_envelope::Payload::PluginUiSnapshotResp(PluginUiSnapshotResp {
                revision: 3,
                snapshots_json: vec!["{}".into()],
            }),
            control_envelope::Payload::PluginUiActionReq(PluginUiActionReq {
                workspace_root: "/ws/a".into(),
                request_id: "ui-req-1".into(),
                action_json: "{}".into(),
            }),
            control_envelope::Payload::PluginUiActionResp(PluginUiActionResp {
                accepted: true,
                snapshot_json: "{}".into(),
                patch_json: String::new(),
                private_modal_json: String::new(),
                private_toast_json: String::new(),
                client_effect_json: String::new(),
            }),
        ];

        for (idx, payload) in payloads.into_iter().enumerate() {
            let original = ControlEnvelope {
                id: idx as u64 + 1,
                payload: Some(payload),
            };
            let decoded = ControlEnvelope::decode(original.encode_to_vec().as_slice()).unwrap();
            assert_eq!(decoded, original);
        }

        let wreq = WorkspaceRequest {
            workspace_root: "/ws/a".into(),
            action: "watch".into(),
            ticket: 0,
            paths: vec![],
            watch_plugins: true,
        };
        assert_eq!(
            WorkspaceRequest::decode(wreq.encode_to_vec().as_slice()).unwrap(),
            wreq
        );

        let wacc = WorkspaceAccess {
            client_id: 1,
            writer_id: 1,
            canonical_root: "/ws/a".into(),
            revision: 3,
            plugin_catalog_changed: Some(PluginCatalogChanged {
                workspace_root: "/ws/a".into(),
                revision: 7,
            }),
            plugin_ui_changed: Some(PluginUiChanged {
                workspace_root: "/ws/a".into(),
                revision: 12,
            }),
            ..Default::default()
        };
        assert_eq!(
            WorkspaceAccess::decode(wacc.encode_to_vec().as_slice()).unwrap(),
            wacc
        );
    }
}
