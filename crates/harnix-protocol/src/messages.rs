//! Harnix 协议 v1 protobuf 消息定义与版本协商辅助函数。

use prost::Message;

/// 当前协议支持的最小主版本号。
pub const PROTOCOL_VERSION_MIN: u32 = 1;
/// 当前协议支持的最大主版本号。
pub const PROTOCOL_VERSION_MAX: u32 = 1;

/// `yamux` 逻辑流类型，由每条流首帧 `StreamHeader.kind` 标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum StreamKind {
    Control = 1,
    Pty = 2,
    FileTransfer = 3,
    AgentEvents = 4,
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
            other => Err(other),
        }
    }
}

/// 每条新建 `yamux` 流的头帧，声明通道类别和关联会话编号。
#[derive(Clone, PartialEq, Message)]
pub struct StreamHeader {
    #[prost(uint32, tag = "1")]
    pub kind: u32,
    #[prost(uint64, tag = "2")]
    pub session_id: u64,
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

/// LSP 查询请求（definition / references / hover / rename / code_action / workspace_symbol / diagnostics）。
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

/// 控制流统一信封：`id` 对应请求/响应匹配编号。
#[derive(Clone, PartialEq, Message)]
pub struct ControlEnvelope {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(
        oneof = "control_envelope::Payload",
        tags = "10, 11, 12, 13, 14, 15, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39"
    )]
    pub payload: Option<control_envelope::Payload>,
}

pub mod control_envelope {
    use super::{
        CancelReq, ConfigInspectReq, ConfigInspectResp, ErrorResp, GitActionReq, GitActionResp,
        GitDiffReq, GitDiffResp, GitStatusReq, GitStatusResp, LspDocSyncReq, LspDocSyncResp,
        LspEnsureReq, LspEnsureResp, LspQueryReq, LspQueryResp, PingReq, PongResp, PtyKillReq,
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
