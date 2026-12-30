//! 原生编辑器、轻量模式和 Agent 工作台。

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harnix_core::TextPosition;
use harnix_editor::{
    CursorSet, DocumentBackend, EditorDocument, ExternalChangeState, HighlightKind, LanguageId,
    LocalDiskBackend, MarkdownBlock, MarkdownDocument, OpenPayload, SaveError, SyntaxHighlighter,
    ViewportCache, parse_markdown,
};
use harnix_protocol::{
    AgentAuditExportReq, AgentAuditVerifyResp, AgentAvailableModelProto, AgentCancelReq,
    AgentGrantDecisionReq, AgentMcpServerInfo, AgentMcpTrustReq, AgentMcpUpsertReq,
    AgentPatchBatchDecisionReq, AgentPatchBatchItem, AgentPatchDecisionReq, AgentPatchRebaseReq,
    AgentProvenanceReq, AgentProvenanceSummary, AgentProviderConfigReq,
    AgentProviderConnectionProto, AgentProviderPresetProto, AgentRoleBindingProto,
    AgentRoleBindingUpdateProto, AgentRollbackReq, AgentSessionBranchReq,
    AgentSessionSearchHitProto, AgentSessionSummaryProto, AgentSessionTurnReq, AgentStatusResp,
    ConfigInspectReq, ConfigInspectResp, FsEntry, FsListReq, FsReadReq, FsWriteReq, GitActionReq,
    GitCommitSummary, GitDiffResp, GitStatusResp, LspDiagnostic, LspDocSyncReq, LspEnsureResp,
    LspQueryReq, LspSymbol, PortForwardReq, PortForwardSpec, PtyOpenReq, PtySessionInfo,
    SearchMatch, SearchReq, SessionEvent,
};
use harnix_theme::{Rgba, ThemeKind, ThemeTokens};
use harnix_workspace::{
    CommandRegistry, KeyChord, KeyCode, Keymap, Locale, Modifiers, ModuleHost, TextKey,
    WorkspaceTree, t,
};
use rune::text::advance;
use rune::{
    Align, App, AppSpec, ChromeInsets, Color, Cursor, Cx, Drag, El, GrowthSpec, Ime, Key, KeyEvent,
    Phase, PresentedOutcome, ScrollSpec, Span, TextEdit, TextHighlight, TextStyle, Titlebar, Tx,
    col, el, memo, rich, row, text, text_input,
};

use crate::client::{ClientEvent, ConnectionSnapshot, DaemonClientHandle};
use crate::ime::{HarnixImeEvent, PreeditState};
use crate::launch::AppMode;
use crate::remote::RemoteTarget;

mod access;
mod assist;
mod conversation;
mod editor_bar;
mod editor_input;
mod files;
mod hosts;
mod icons;
mod lsp;
mod rename;
use lsp::build_drawer_lsp;
mod model_settings;
mod palette;
mod plugin_edits;
mod plugin_settings;
mod plugin_views;
mod plugins;
mod popover;
mod provider_check;
mod recovery;
mod review;
pub use recovery::{last_location, state_directory};
mod terminal;
mod transfer;
mod turn;
mod workbench;
mod workspaces;
use workbench::*;

const VISIBLE_COLS: usize = 160;

/// 单个打开的标签页与对应文档状态。
pub struct TabDoc {
    scroll: Rc<Cell<[f32; 2]>>,
    restore_scroll: Option<[f32; 2]>,
    conflicted: bool,
    id: u64,
    saving: Option<u64>,
    disk_stamp: Option<(std::time::SystemTime, u64)>,
    pub path: PathBuf,
    pub remote_rel_path: Option<String>,
    remote_origin: Option<RemoteTarget>,
    pub remote_modified_ms: u64,
    pub title: String,
    pub doc: EditorDocument,
    pub cursors: CursorSet,
    pub highlighter: SyntaxHighlighter,
    pub viewport: ViewportCache,
    pub markdown_preview: bool,
    pub cached_markdown: Option<MarkdownDocument>,
    pub scroll_col: usize,
}

impl TabDoc {
    fn from_loaded(path: PathBuf, doc: EditorDocument) -> Self {
        let lang = LanguageId::from_path(&path);
        let mut highlighter = SyntaxHighlighter::new(lang);
        highlighter.sync_document(&doc);
        let is_md = lang == LanguageId::Markdown;
        let cached_markdown = if is_md && doc.byte_len() <= 2 * 1024 * 1024 {
            Some(parse_markdown(&doc.export_string()))
        } else {
            None
        };
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("untitled")
            .to_string();
        Self {
            scroll: Default::default(),
            restore_scroll: None,
            conflicted: false,
            id: files::next_id(),
            saving: None,
            disk_stamp: files::stamp(&path),
            path,
            remote_rel_path: None,
            remote_origin: None,
            remote_modified_ms: 0,
            title,
            doc,
            cursors: CursorSet::single(0),
            highlighter,
            viewport: ViewportCache::default(),
            markdown_preview: is_md,
            cached_markdown,
            scroll_col: 0,
        }
    }

    fn from_remote(
        rel_path: String,
        modified_ms: u64,
        doc: EditorDocument,
        origin: RemoteTarget,
    ) -> Self {
        let mut tab = Self::from_loaded(PathBuf::from(&rel_path), doc);
        tab.remote_rel_path = Some(rel_path);
        tab.remote_origin = Some(origin);
        tab.remote_modified_ms = modified_ms;
        tab
    }

    fn sync_derived(&mut self) {
        self.highlighter.sync_document(&self.doc);
        if self.highlighter.language() == LanguageId::Markdown
            && self.doc.byte_len() <= 2 * 1024 * 1024
        {
            self.cached_markdown = Some(parse_markdown(&self.doc.export_string()));
        }
    }

    fn caret_pos(&self) -> TextPosition {
        self.doc.byte_to_pos(self.cursors.primary())
    }

    fn sync_horizontal_window(&mut self) {
        let pos = self.caret_pos();
        let line = pos.line as usize;
        let line_start = self.doc.line_start_byte(line);
        let (sample, _) = self.doc.line_window_chars(line, 0, 4096);
        let rel = self
            .cursors
            .primary()
            .saturating_sub(line_start)
            .min(sample.len());
        let approx_col = sample
            .get(..rel)
            .map_or(pos.column_utf16 as usize, |s| s.chars().count());
        let cur = self.scroll_col;
        if approx_col < cur {
            self.scroll_col = approx_col.saturating_sub(8);
            self.viewport.set_scroll_col(self.scroll_col);
        } else if approx_col >= cur + VISIBLE_COLS.saturating_sub(16) {
            self.scroll_col = approx_col.saturating_sub(VISIBLE_COLS / 2);
            self.viewport.set_scroll_col(self.scroll_col);
        }
    }

    fn ensure_caret_visible(&mut self, line_height: f32, tx: Option<&mut Tx>) {
        self.sync_horizontal_window();
        if let Some(tx) = tx {
            let pos = self.caret_pos();
            let target_y = (pos.line as f32 * line_height - 160.0).max(0.0);
            tx.scroll_to_y("editor-viewport", target_y);
        }
    }
}

/// 磁盘外部并发冲突弹窗信息（FR-A18）。
#[derive(Debug, Clone)]
pub struct ConflictPrompt {
    preview: Option<(u64, String)>,
    pub tab_idx: usize,
    pub path: PathBuf,
}

/// 桌面窗口整体状态。
/// 主视口工作模式：M4a 起完整工作台中央区域为主 Agent 舞台，单文件轻量模式直接展示编辑器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CenterMode {
    #[default]
    Agent,
    Editor,
}

/// 设置抽屉里的分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SettingsSection {
    #[default]
    Preferences,
    Appearance,
    Shortcuts,
    Providers,
    Models,
    Extensions,
    Plugins,
    Security,
    Server,
    About,
}

impl SettingsSection {
    #[cfg(test)]
    const ALL: &'static [Self] = &[
        Self::Preferences,
        Self::Appearance,
        Self::Shortcuts,
        Self::Models,
        Self::Extensions,
        Self::Security,
        Self::Server,
        Self::About,
    ];

    const fn title(self) -> &'static str {
        match self {
            Self::Preferences => "偏好设置",
            Self::Appearance => "外观",
            Self::Shortcuts => "快捷键",
            Self::Providers => "模型",
            Self::Models => "模型",
            Self::Plugins => "插件",
            Self::Extensions => "扩展与 MCP",
            Self::Security => "安全与信任",
            Self::Server => "连接与远程",
            Self::About => "关于 Harnix",
        }
    }

    const fn subtitle(self) -> &'static str {
        match self {
            Self::Preferences => "设置智能助手默认行为与工作台偏好",
            Self::Appearance => "选择界面语言、深浅主题与面板布局",
            Self::Shortcuts => "查看常用快捷键与对话快捷命令",
            Self::Providers => "管理模型供应商、角色分工与数据发送策略",
            Self::Models => "管理模型供应商、角色分工与数据发送策略",
            Self::Plugins => "管理此工作区的插件版本与授权",
            Self::Extensions => "管理外部工具扩展（MCP）；工具默认离线运行，首次启用前需确认来源",
            Self::Security => "管理项目信任范围、代码修改保护与操作记录校验",
            Self::Server => "查看后台服务连接状态并管理远程 SSH 主机",
            Self::About => "查看软件版本与安全保护特性",
        }
    }
}

/// Agent 任务计划单步（与服务端 `PlanStep` 对齐）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPlanStep {
    pub id: String,
    pub title: String,
    pub status: String,
    pub note: String,
}

/// Agent 时间线内可折叠工具调用摘要卡。
#[derive(Debug, Clone)]
pub struct AgentToolCard {
    pub title: String,
    pub detail: String,
    pub expanded: bool,
}

/// 当前轮次运行中/刚完成的子代理（Subagent）实时状态卡片。
#[derive(Debug, Clone, Default)]
pub struct ActiveSubagentUi {
    pub subagent_id: String,
    pub kind: String,
    pub goal: String,
    pub scope: String,
    pub model: String,
    pub status: String,
    pub step: u32,
    pub tool_calls: usize,
    pub active_tool: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub elapsed_ms: u64,
    pub staged_patches: usize,
    pub summary: String,
    pub recent_steps: Vec<String>,
}

/// Agent 会话时间线单条消息卡片。
#[derive(Debug, Clone, Default)]
pub struct AgentTimelineEntry {
    pub role_tag: String,
    pub body: String,
    pub parsed_md: Option<Arc<MarkdownDocument>>,
    pub reasoning: String,
    pub meta: String,
    pub tool_cards: Vec<AgentToolCard>,
    pub message_index: Option<usize>,
    pub checkpoint_snapshot_id: Option<String>,
    pub modified_files: Vec<String>,
    pub verification_status: String,
    pub last_verification_command: String,
}

/// 右侧工作抽屉的功能标签页（按 UI 原型组织，保留全部 M2/M3/M4a 能力）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum DrawerTab {
    /// 旧版右侧抽屉标签，仅用于读取旧恢复快照；现在由 `open_launcher` 打开独立弹窗。
    Launcher,
    #[default]
    Files,
    Review,
    Subagents,
    Remote,
    Transfer,
    /// 旧版右侧抽屉标签，仅用于读取旧恢复快照；现在由 `open_global_search` 打开独立弹窗。
    Search,
    Git,
    Terminal,
    Lsp,
    Settings,
}

/// 桌面工作台核心 UI 状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedImage {
    pub display_name: String,
    pub workspace_rel_path: Option<String>,
    pub inline_mime: Option<String>,
    pub inline_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueuedPrompt {
    plugin: plugins::Selection,
    pub prompt: String,
    pub image_paths: Vec<String>,
    pub inline_images: Vec<harnix_protocol::AgentInlineImageProto>,
}

pub struct PendingQuestionUi {
    pub question_id: String,
    pub task_id: String,
    pub question: String,
    pub options: Vec<String>,
    pub allow_multiple: bool,
    pub selected: Vec<String>,
    pub free_text_input: TextEdit,
}

/// 编辑器内联 AI 改写浮层状态（仅修改缓冲区并支持单次撤销，绝不自动写盘）。
pub struct InlineEditState {
    pub tab_id: u64,
    pub file_path: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub original_text: String,
    pub prefix_context: String,
    pub suffix_context: String,
    pub loading: bool,
    pub replacement: Option<String>,
    pub unified_diff: String,
    pub error: String,
    pub provider: String,
    pub model: String,
}

/// 角色菜单展示用的名称、标题和说明。
pub(super) struct AgentRoleOption {
    pub name: String,
    pub title: String,
    pub description: String,
}

/// 顶部自定义菜单栏分类（文件 / 编辑 / 视图 / 帮助）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TopMenuKind {
    File,
    Edit,
    View,
    Help,
}

/// 当前打开的点击类浮层。同一时刻最多一个。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PickerMenu {
    None,
    TopMenu(TopMenuKind),
    QuickActions,
    Workspace,
    WorkspaceAccess(&'static str),
    Mode,
    Role,
    Model,
    InlineEditModel,
    SettingsRoleModel(String),
    SettingsExecMode,
    SettingsDefaultRole,
    SettingsLocale,
    ConnectionKind,
}

/// 设置页里正在编辑的供应商连接；None 表示当前没有展开编辑表单。
#[derive(Clone, Debug)]
pub(super) struct ConnectionEditor {
    pub connection_id: Option<String>,
    pub kind: String,
    pub kind_locked: bool,
    pub name: TextEdit,
    pub base_url: TextEdit,
    pub api_key: TextEdit,
    pub clear_key_confirm: bool,
    pub delete_confirm: bool,
    pub error: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConfigAction {
    SaveConnection,
    ClearKey,
    DeleteConnection,
    SaveRoles,
    RefreshModels,
}
#[derive(Debug, Clone, Default)]
pub struct SvnPanelState {
    pub detected: bool,
    pub last_refresh: Option<Instant>,
    pub refresh_count: u64,
    pub summary: String,
    pub auto_refreshed_instance: Option<(String, u64)>,
}

pub struct DesktopState {
    access: access::Access,
    assist: assist::Assist,
    rename: rename::Rename,
    pub inline_edit: Option<InlineEditState>,
    pub inline_edit_input: TextEdit,
    files: files::FileState,
    recovery: Option<recovery::Recovery>,
    last_view: Option<(u64, bool, bool)>,
    pub theme_kind: ThemeKind,
    pub locale: Locale,
    pub mode: AppMode,
    pub workspace_root: PathBuf,
    // 最近一次本地项目根目录；无项目或远程状态借它在切回本机时找回原目录。
    local_root_hint: PathBuf,
    no_project: bool,
    new_project: Option<workspaces::NewProjectDialog>,
    pub workspace_start: Option<(PathBuf, Option<PathBuf>)>,
    // 键盘事件没有窗口尺寸，沿用最近一帧的布局。
    last_layout: Cell<WorkbenchLayout>,
    dialog: Option<conversation::Dialog>,
    pub left_rail_open: bool,
    pub drawer_open: bool,
    pub drawer_wide: bool,
    pub drawer_tab: DrawerTab,
    pub embedded_tree_open: bool,
    pub tree_filter_input: TextEdit,
    pub left_rail_width: f32,
    pub drawer_width: f32,
    drawer_manual: bool,
    drawer_tabs: Vec<DrawerTab>,
    overlay_open: bool,
    mobile_panel: bool,
    tree_width: f32,
    tree_mobile_open: bool,
    outline_open: bool,
    split_preview: bool,
    ssh_details: bool,
    terminal_max: bool,
    session_patch_ids: HashSet<String>,
    turn_files: std::collections::BTreeMap<usize, Vec<String>>,
    unchecked_patches: HashSet<String>,
    unchecked_hunks: HashMap<String, HashSet<usize>>,
    collapsed_patches: HashSet<String>,
    diff_wrap: bool,
    diff_split: bool,
    expanded_steps: HashSet<usize>,
    expanded_explore_groups: HashSet<(Option<usize>, usize)>,
    expanded_modified_files: HashSet<usize>,
    agent_plan_collapsed: Option<bool>,
    streaming_early_tools_expanded: bool,
    streaming_activity_collapsed: bool,
    timeline_visible_limit: usize,
    subagent_dock_open: bool,
    corner_float_sections: HashSet<&'static str>,
    selected_subagent_id: Option<String>,
    context_tokens: u64,
    picker_menu: PickerMenu,
    pub model_search_input: TextEdit,
    pub workspace_tree: Option<WorkspaceTree>,
    pub tabs: Vec<TabDoc>,
    pub active_tab: usize,
    pub preedit: PreeditState,
    pub command_palette_open: bool,
    palette_index: usize,
    pub palette_input: TextEdit,
    pub find_open: bool,
    pub find_input: TextEdit,
    pub replace_input: TextEdit,
    pub last_find_matches: usize,
    pub commands: CommandRegistry,
    pub keymap: Keymap,
    plugins: plugins::PluginUi,
    pub module_host: ModuleHost,
    pub last_module_output: String,
    pub status_notice: String,
    pub conflict_prompt: Option<ConflictPrompt>,
    pub snapshot: ConnectionSnapshot,
    pub pending_ping: bool,
    pub initial_sync_sent: bool,
    pub search_input: TextEdit,
    pub search_regex: bool,
    pub search_case: bool,
    respect_gitignore: bool,
    pub search_results: Vec<SearchMatch>,
    pub search_elapsed_ms: u64,
    pub search_truncated: bool,
    pub git_status: Option<GitStatusResp>,
    pub git_diff: Option<GitDiffResp>,
    pub git_commit_input: TextEdit,
    pub git_pr_title: String,
    pub git_pr_body: String,
    pub git_draft_loading: bool,
    pub git_message: String,
    pub git_signoff: bool,
    pub git_commits: Vec<GitCommitSummary>,
    pub git_show_log: bool,
    pub svn_panel: SvnPanelState,
    pub pty_session_id: Option<u64>,
    pub pty_pid: u32,
    pub pty_attached: bool,
    pub pty_allow_osc52: bool,
    terminal: terminal::TerminalView,
    pub pty_cmd_input: TextEdit,
    pub pty_sessions: Vec<PtySessionInfo>,
    pub lsp_status: Option<LspEnsureResp>,
    pub lsp_hover: String,
    pub lsp_diagnostics: Vec<LspDiagnostic>,
    pub lsp_symbols: Vec<LspSymbol>,
    lsp_matches: lsp::Matches,
    lsp_indexing: Option<bool>,
    pub lsp_last_ms: u64,
    pub lsp_doc_version: i32,
    pub lsp_synced_tabs: HashSet<PathBuf>,
    pub config_inspect: Option<ConfigInspectResp>,
    hosts: hosts::Manager,
    remote: Option<RemoteTarget>,
    pub remote_sftp_mode: bool,
    pub remote_entries: Vec<FsEntry>,
    pub remote_cur_dir: String,
    transfer: transfer::TransferView,
    pub transfer_local_input: TextEdit,
    pub transfer_remote_input: TextEdit,
    pub transfer_exclude_input: TextEdit,
    pub transfer_history: Vec<String>,
    pub pf_direction: String,
    pub pf_bind_input: TextEdit,
    pub pf_target_input: TextEdit,
    pub port_forwards: Vec<PortForwardSpec>,
    pub polled_events: Vec<SessionEvent>,
    pub center_mode: CenterMode,
    pub settings_open: bool,
    pub settings_section: SettingsSection,
    pub settings_search_input: TextEdit,
    pub launcher_open: bool,
    pub global_search_open: bool,
    pub agent_role: String,
    pub selected_connection_id: String,
    pub selected_model: String,
    pub agent_exec_mode: String,
    pub agent_egress_mode: String,
    pub agent_presets: Vec<AgentProviderPresetProto>,
    pub agent_connections: Vec<AgentProviderConnectionProto>,
    pub agent_config_notices: Vec<String>,
    pub agent_config_warnings: Vec<String>,
    pub agent_config_errors: Vec<String>,
    pub agent_config_error: String,
    pub dismissed_config_notices: HashSet<String>,
    pub dismissed_config_warnings: HashSet<String>,
    pub(super) connection_editor: Option<ConnectionEditor>,
    pending_config_action: Option<ConfigAction>,
    pub agent_available_models: Vec<AgentAvailableModelProto>,
    pub agent_auto_resolved_label: String,
    pub agent_roles: Vec<AgentRoleBindingProto>,
    pub expanded_role_fallbacks: HashSet<String>,
    pub agent_role_binding_inputs: HashMap<String, TextEdit>,
    pub agent_role_fallback_inputs: HashMap<String, TextEdit>,
    pub agent_role_empty_input: TextEdit,
    pub agent_ignore_same_model_warning: bool,
    pub agent_require_verification_before_finish: bool,
    pub agent_enable_project_hooks: bool,
    pub agent_max_budget_cents: u32,
    pub agent_web_search_provider: String,
    pub agent_estimated_cost_usd: f64,
    pub selected_reasoning_effort: String,
    pub agent_sessions: Vec<AgentSessionSummaryProto>,
    pub session_search_input: TextEdit,
    pub session_search_hits: Vec<AgentSessionSearchHitProto>,
    // 切换会话后丢弃旧请求的迟到回复。
    session_generation: u64,
    turn: turn::Turn,
    pub agent_active_session_id: String,
    pub agent_prompt_input: TextEdit,
    pub agent_attached_images: Vec<AttachedImage>,
    pub agent_queued_prompts: Vec<QueuedPrompt>,
    pub agent_pending_question: Option<PendingQuestionUi>,
    pub model_menu_effort_row: Option<String>,
    pub model_menu_index: usize,
    provider_check: provider_check::Check,
    pub agent_running: bool,
    pub agent_active_task_id: String,
    pub agent_timeline: Vec<AgentTimelineEntry>,
    pub agent_pending_tool_cards: Vec<AgentToolCard>,
    pub agent_active_subagents: Vec<ActiveSubagentUi>,
    pub agent_streaming_text: String,
    pub agent_streaming_reasoning: String,
    pub agent_plan: Vec<AgentPlanStep>,
    pub agent_active_tool_label: String,
    pub agent_active_tool_output: String,
    pub agent_actual_provider: String,
    pub agent_actual_model: String,
    pub agent_actual_source_layer: String,
    pub agent_turn_input_tokens: u64,
    pub agent_turn_output_tokens: u64,
    pub agent_current_step: u32,
    pub agent_active_context_tokens: u64,
    pub agent_context_window_tokens: u64,
    pub agent_status: Option<AgentStatusResp>,
    pub active_tasks: Vec<harnix_protocol::AgentActiveTaskProto>,
    pub agent_audit_report: Option<AgentAuditVerifyResp>,
    pub agent_provenance: Vec<AgentProvenanceSummary>,
    pub agent_last_warnings: Vec<String>,
    pub expanded_review_patches: HashSet<String>,
    pub mcp_servers: Vec<AgentMcpServerInfo>,
    mcp_form_open: bool,
    pub mcp_draft_name: TextEdit,
    pub mcp_draft_transport: String,
    pub mcp_draft_command: TextEdit,
    pub mcp_draft_args: TextEdit,
    pub mcp_draft_url: TextEdit,
    pub mcp_draft_scope: String,
    pub mcp_draft_capabilities: TextEdit,
    pub client: Option<DaemonClientHandle>,
    pub measure_startup: bool,
    startup_armed: bool,
    pub startup_exit_code: Rc<Cell<i32>>,
    pub proc_start: Instant,
}

pub(super) fn effort_label(effort: &str) -> &'static str {
    match effort.trim().to_ascii_lowercase().as_str() {
        "low" => "轻量",
        "medium" | "med" => "均衡",
        "high" => "深度",
        _ => "默认",
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ModelMenuChoice {
    Auto,
    Model(String, String),
    RoleFollow,
}

fn model_query(s: &DesktopState) -> String {
    s.model_search_input.text.trim().to_ascii_lowercase()
}

fn auto_query_matches(query: &str) -> bool {
    query.is_empty() || "自动".contains(query) || query.contains("自动") || "auto".contains(query)
}

/// 当前搜索词下可见的菜单项顺序，和 popover 里的渲染顺序保持一致。
pub(super) fn model_menu_choices(s: &DesktopState) -> Vec<ModelMenuChoice> {
    let query = model_query(s);
    let mut out = Vec::new();
    let model_picker = s.picker_menu == PickerMenu::Model;
    if model_picker && auto_query_matches(&query) {
        out.push(ModelMenuChoice::Auto);
    }
    if !model_picker {
        let follow = query.is_empty()
            || "跟随".contains(&query)
            || query.contains("跟随")
            || "自动".contains(&query)
            || query.contains("自动")
            || "follow".contains(&query)
            || "auto".contains(&query);
        if follow {
            out.push(ModelMenuChoice::RoleFollow);
        }
    }
    let catalog = s.catalog_models();
    for conn in &s.agent_connections {
        let kind_label = s
            .agent_presets
            .iter()
            .find(|p| p.id == conn.kind)
            .map(|p| p.display_name.to_ascii_lowercase())
            .unwrap_or_else(|| conn.kind.to_ascii_lowercase());
        let mut seen = HashSet::new();
        for m in &catalog {
            if m.provider != conn.id || !seen.insert(m.id.clone()) {
                continue;
            }
            let matched = query.is_empty()
                || m.id.to_ascii_lowercase().contains(&query)
                || m.display_name.to_ascii_lowercase().contains(&query)
                || conn.display_name.to_ascii_lowercase().contains(&query)
                || conn.id.to_ascii_lowercase().contains(&query)
                || conn.kind.to_ascii_lowercase().contains(&query)
                || kind_label.contains(&query);
            if matched {
                out.push(ModelMenuChoice::Model(conn.id.clone(), m.id.clone()));
            }
        }
    }
    out
}

fn confirm_model_menu_choice(s: &mut DesktopState, tx: Option<&mut Tx>) {
    let choices = model_menu_choices(s);
    if choices.is_empty() {
        return;
    }
    let idx = s.model_menu_index.min(choices.len() - 1);
    match choices[idx].clone() {
        ModelMenuChoice::Auto => s.select_active_model("auto", "auto"),
        ModelMenuChoice::Model(conn, model) => s.select_active_model(&conn, &model),
        ModelMenuChoice::RoleFollow => {
            if let PickerMenu::SettingsRoleModel(role) = &s.picker_menu {
                s.agent_role_binding_inputs
                    .insert(role.clone(), TextEdit::new(""));
            }
        }
    }
    s.close_picker(tx);
}
/// 与 harnix-agent 的推理等级能力规则保持一致，供无实时目录时的本地回退使用。
pub(super) fn model_supports_reasoning_effort(kind: &str, model: &str) -> bool {
    match kind.trim().to_ascii_lowercase().as_str() {
        "anthropic" => true,
        "deepseek" | "ollama" => false,
        "openai" | "custom" => true,
        _ => {
            let m = model.to_ascii_lowercase();
            m.starts_with("o1")
                || m.starts_with("o3")
                || m.starts_with("o4")
                || m.starts_with("gpt-5")
                || m.contains("codex")
        }
    }
}

impl DesktopState {
    /// 构造带工作区文件树与已打开标签的桌面状态。
    pub fn new(
        mode: AppMode,
        workspace_tree: Option<WorkspaceTree>,
        client: Option<DaemonClientHandle>,
        measure_startup: bool,
        proc_start: Instant,
    ) -> Self {
        let theme = ThemeTokens::dark();
        let module_host = ModuleHost::with_builtin_modules();
        let mut commands = CommandRegistry::with_core_defaults();
        module_host.register_all(&mut commands);

        let left_rail_open = mode == AppMode::FullWorkspace;
        let drawer_open = false;
        let workspace_root = workspace_tree
            .as_ref()
            .map(|t| t.root().to_path_buf())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        let snapshot = if mode == AppMode::LiteSingleFile {
            ConnectionSnapshot {
                connecting: false,
                connected: false,
                status_label: t(Locale::ZhCn, TextKey::ModeLite).to_string(),
                endpoint_label: "local · direct".to_string(),
                ..ConnectionSnapshot::default()
            }
        } else {
            ConnectionSnapshot::default()
        };

        Self {
            theme_kind: ThemeKind::Dark,
            locale: Locale::ZhCn,
            mode,
            workspace_root: workspace_root.clone(),
            local_root_hint: workspace_root,
            no_project: false,
            new_project: None,
            workspace_start: None,
            last_layout: Cell::default(),
            dialog: None,
            left_rail_open,
            drawer_open,
            drawer_wide: false,
            drawer_tab: DrawerTab::Files,
            embedded_tree_open: true,
            tree_filter_input: TextEdit::new(""),
            left_rail_width: theme.layout.left_rail_default,
            drawer_width: theme.layout.drawer_default,
            drawer_manual: false,
            drawer_tabs: vec![DrawerTab::Files, DrawerTab::Review, DrawerTab::Remote],
            overlay_open: false,
            mobile_panel: false,
            tree_width: 210.,
            tree_mobile_open: false,
            outline_open: true,
            split_preview: false,
            ssh_details: false,
            terminal_max: false,
            session_patch_ids: HashSet::new(),
            turn_files: Default::default(),
            unchecked_patches: HashSet::new(),
            unchecked_hunks: HashMap::new(),
            collapsed_patches: HashSet::new(),
            diff_wrap: true,
            diff_split: true,
            expanded_steps: HashSet::new(),
            expanded_explore_groups: HashSet::new(),
            expanded_modified_files: HashSet::new(),
            agent_plan_collapsed: None,
            streaming_early_tools_expanded: false,
            streaming_activity_collapsed: false,
            timeline_visible_limit: 16,
            subagent_dock_open: false,
            corner_float_sections: HashSet::from(["subagents"]),
            selected_subagent_id: None,
            context_tokens: 0,
            picker_menu: PickerMenu::None,
            model_search_input: TextEdit::new(""),
            workspace_tree,
            tabs: Vec::new(),
            active_tab: 0,
            preedit: PreeditState::default(),
            command_palette_open: false,
            palette_index: 0,
            palette_input: TextEdit::new(""),
            find_open: false,
            find_input: TextEdit::new(""),
            replace_input: TextEdit::new(""),
            last_find_matches: 0,
            commands,
            keymap: Keymap::default_platform(),
            plugins: Default::default(),
            module_host,
            last_module_output: String::new(),
            status_notice: String::new(),
            files: Default::default(),
            recovery: None,
            last_view: None,
            conflict_prompt: None,
            snapshot,
            pending_ping: false,
            initial_sync_sent: false,
            search_input: TextEdit::new(""),
            search_regex: false,
            search_case: false,
            respect_gitignore: true,
            search_results: Vec::new(),
            search_elapsed_ms: 0,
            search_truncated: false,
            git_status: None,
            git_diff: None,
            git_commit_input: TextEdit::new(""),
            git_pr_title: String::new(),
            git_pr_body: String::new(),
            git_draft_loading: false,
            git_message: String::new(),
            git_signoff: true,
            git_commits: Vec::new(),
            git_show_log: false,
            svn_panel: SvnPanelState::default(),
            pty_session_id: None,
            pty_pid: 0,
            pty_attached: false,
            pty_allow_osc52: false,
            terminal: terminal::TerminalView::default(),
            pty_cmd_input: TextEdit::new(""),
            pty_sessions: Vec::new(),
            lsp_status: None,
            lsp_hover: String::new(),
            lsp_diagnostics: Vec::new(),
            lsp_symbols: Vec::new(),
            lsp_matches: lsp::Matches::default(),
            assist: assist::Assist::default(),
            rename: rename::Rename::default(),
            inline_edit: None,
            inline_edit_input: TextEdit::new(""),
            lsp_indexing: None,
            lsp_last_ms: 0,
            lsp_doc_version: 0,
            lsp_synced_tabs: HashSet::new(),
            config_inspect: None,
            hosts: hosts::Manager::default(),
            remote: None,
            remote_sftp_mode: false,
            remote_entries: Vec::new(),
            remote_cur_dir: String::new(),
            transfer: transfer::TransferView::default(),
            transfer_local_input: TextEdit::new(""),
            transfer_remote_input: TextEdit::new(""),
            transfer_exclude_input: TextEdit::new("target, .git, node_modules"),
            transfer_history: Vec::new(),
            pf_direction: "local".to_string(),
            pf_bind_input: TextEdit::new("18080"),
            pf_target_input: TextEdit::new("127.0.0.1:8080"),
            port_forwards: Vec::new(),
            polled_events: Vec::new(),
            center_mode: if mode == AppMode::FullWorkspace {
                CenterMode::Agent
            } else {
                CenterMode::Editor
            },
            settings_open: false,
            settings_section: SettingsSection::Extensions,
            settings_search_input: TextEdit::new(""),
            launcher_open: false,
            global_search_open: false,
            agent_role: "implementer".to_string(),
            selected_connection_id: "auto".to_string(),
            selected_model: "auto".to_string(),
            agent_exec_mode: "execute".to_string(),
            agent_egress_mode: "cloud_direct".to_string(),
            agent_presets: Vec::new(),
            agent_connections: Vec::new(),
            agent_config_notices: Vec::new(),
            agent_config_warnings: Vec::new(),
            agent_config_errors: Vec::new(),
            agent_config_error: String::new(),
            dismissed_config_notices: HashSet::new(),
            dismissed_config_warnings: HashSet::new(),
            connection_editor: None,
            pending_config_action: None,
            agent_available_models: Vec::new(),
            agent_auto_resolved_label: String::new(),
            agent_roles: Vec::new(),
            expanded_role_fallbacks: HashSet::new(),
            agent_role_binding_inputs: HashMap::new(),
            agent_role_fallback_inputs: HashMap::new(),
            agent_role_empty_input: TextEdit::new(""),
            agent_ignore_same_model_warning: false,
            agent_require_verification_before_finish: false,
            agent_enable_project_hooks: false,
            agent_max_budget_cents: 0,
            agent_web_search_provider: "auto".to_string(),
            agent_estimated_cost_usd: 0.0,
            selected_reasoning_effort: "auto".to_string(),
            agent_sessions: Vec::new(),
            session_search_input: TextEdit::new(""),
            session_search_hits: Vec::new(),
            session_generation: 0,
            turn: turn::Turn::default(),
            agent_active_session_id: String::new(),
            agent_prompt_input: TextEdit::new(""),
            agent_attached_images: Vec::new(),
            agent_queued_prompts: Vec::new(),
            agent_pending_question: None,
            model_menu_effort_row: None,
            model_menu_index: 0,
            provider_check: provider_check::Check::default(),
            agent_running: false,
            agent_active_task_id: String::new(),
            agent_timeline: Vec::new(),
            agent_pending_tool_cards: Vec::new(),
            agent_active_subagents: Vec::new(),
            agent_streaming_text: String::new(),
            agent_streaming_reasoning: String::new(),
            agent_plan: Vec::new(),
            agent_active_tool_label: String::new(),
            agent_active_tool_output: String::new(),
            agent_actual_provider: String::new(),
            agent_actual_model: String::new(),
            agent_actual_source_layer: String::new(),
            agent_turn_input_tokens: 0,
            agent_turn_output_tokens: 0,
            agent_current_step: 0,
            agent_active_context_tokens: 0,
            agent_context_window_tokens: 0,
            agent_status: None,
            active_tasks: Vec::new(),
            agent_audit_report: None,
            agent_provenance: Vec::new(),
            agent_last_warnings: Vec::new(),
            expanded_review_patches: HashSet::new(),
            mcp_servers: Vec::new(),
            mcp_form_open: false,
            mcp_draft_name: TextEdit::new(""),
            mcp_draft_transport: "stdio".to_string(),
            mcp_draft_command: TextEdit::new(""),
            mcp_draft_args: TextEdit::new(""),
            mcp_draft_url: TextEdit::new(""),
            mcp_draft_scope: "project".to_string(),
            mcp_draft_capabilities: TextEdit::new("tools.read,resources.read,prompts.read"),
            access: access::Access::new(client.is_some()),
            client,
            measure_startup,
            startup_armed: false,
            startup_exit_code: Rc::new(Cell::new(0)),
            proc_start,
        }
    }

    pub fn active_tab_ref(&self) -> Option<&TabDoc> {
        self.tabs.get(self.active_tab)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut TabDoc> {
        self.tabs.get_mut(self.active_tab)
    }

    fn editor_visible(&self) -> bool {
        !self.settings_open
            && !self.launcher_open
            && !self.global_search_open
            && (self.mode == AppMode::LiteSingleFile
                || (self.drawer_open
                    && self.drawer_tab == DrawerTab::Files
                    && (!self.last_layout.get().mobile || self.mobile_panel)))
    }

    pub(super) fn picker_is(&self, menu: &PickerMenu) -> bool {
        &self.picker_menu == menu
    }

    pub(super) fn close_picker(&mut self, tx: Option<&mut Tx>) {
        let had_model = matches!(
            self.picker_menu,
            PickerMenu::Model | PickerMenu::SettingsRoleModel(_)
        );
        self.picker_menu = PickerMenu::None;
        self.model_search_input = TextEdit::new("");
        self.model_search_input.focused = false;
        self.model_menu_effort_row = None;
        self.model_menu_index = 0;
        if had_model && let Some(tx) = tx {
            tx.blur();
        }
    }

    pub(super) fn open_picker(&mut self, menu: PickerMenu, mut tx: Option<&mut Tx>) {
        if self.picker_menu == menu {
            return;
        }
        if matches!(
            self.picker_menu,
            PickerMenu::Model | PickerMenu::SettingsRoleModel(_)
        ) {
            self.close_picker(tx.as_deref_mut());
        }
        let wants_search = matches!(menu, PickerMenu::Model | PickerMenu::SettingsRoleModel(_));
        self.picker_menu = menu;
        self.model_search_input = TextEdit::new("");
        self.model_search_input.focused = false;
        self.model_menu_effort_row = None;
        self.model_menu_index = 0;
        if wants_search {
            self.model_search_input.focused = true;
            if let Some(tx) = tx {
                tx.focus("model-picker-search", true);
            }
        }
        if self.picker_menu == PickerMenu::Model
            && !self
                .agent_available_models
                .iter()
                .any(|m| m.source == "live")
        {
            self.trigger_agent_models_refresh();
        }
    }
    pub(super) fn toggle_picker(&mut self, menu: PickerMenu, tx: &mut Tx) {
        if self.picker_menu == menu {
            self.close_picker(Some(tx));
        } else {
            self.open_picker(menu, Some(tx));
        }
    }

    pub(super) fn agent_role_options(&self) -> Vec<AgentRoleOption> {
        let mut options = self.base_role_options();
        for e in &self.plugins.catalog.entries {
            if e.kind == "role" && !options.iter().any(|o| o.name == e.full_name) {
                options.push(AgentRoleOption {
                    name: e.full_name.clone(),
                    title: format!("{} · {}", e.title, e.source_label),
                    description: e.description.clone(),
                });
            }
        }
        options
    }
    fn base_role_options(&self) -> Vec<AgentRoleOption> {
        if !self.agent_roles.is_empty() {
            return self
                .agent_roles
                .iter()
                .map(|r| AgentRoleOption {
                    name: r.name.clone(),
                    title: if r.title.is_empty() {
                        r.name.clone()
                    } else {
                        r.title.clone()
                    },
                    description: r.description.clone(),
                })
                .collect();
        }
        [
            (
                "designer",
                self.tr("架构设计 (designer)", "Architecture (designer)"),
                self.tr(
                    "分析需求与技术方案，给出清晰接口边界与实施计划。",
                    "Analyze requirements and propose interfaces and an implementation plan.",
                ),
            ),
            (
                "implementer",
                self.tr("代码实现 (implementer)", "Implementation (implementer)"),
                self.tr(
                    "在工作区中检索上下文、构造验证命令并生成待审代码补丁。",
                    "Search context, run checks, and produce reviewable code patches.",
                ),
            ),
            (
                "diagnoser",
                self.tr("故障诊断 (diagnoser)", "Diagnosis (diagnoser)"),
                self.tr(
                    "根据错误日志与现象定位根因，列出可复现的验证证据。",
                    "Trace failures to root causes with reproducible evidence.",
                ),
            ),
            (
                "fixer",
                self.tr("缺陷修复 (fixer)", "Bug Fix (fixer)"),
                self.tr(
                    "围绕已定位的缺陷做最小范围修复与回归验证补丁。",
                    "Apply minimal fixes and regression checks for confirmed bugs.",
                ),
            ),
            (
                "reviewer",
                self.tr("代码审查 (reviewer)", "Code Review (reviewer)"),
                self.tr(
                    "独立审校变更、安全性、边界条件与文档一致性。",
                    "Review changes for safety, edge cases, and documentation consistency.",
                ),
            ),
        ]
        .into_iter()
        .map(|(name, title, description)| AgentRoleOption {
            name: name.to_string(),
            title: title.to_string(),
            description: description.to_string(),
        })
        .collect()
    }

    #[cfg(test)]
    pub(super) fn agent_role_names(&self) -> Vec<String> {
        self.agent_role_options()
            .into_iter()
            .map(|r| r.name)
            .collect()
    }

    pub fn text_inputs_focused(&self) -> bool {
        self.palette_input.focused
            || self.rename.input.focused
            || self.inline_edit_input.focused
            || self.find_input.focused
            || self.replace_input.focused
            || self.search_input.focused
            || self.git_commit_input.focused
            || self.pty_cmd_input.focused
            || self.terminal.input.focused
            || self.transfer.filters.iter().any(|e| e.focused)
            || self.transfer_local_input.focused
            || self.transfer_remote_input.focused
            || self.transfer_exclude_input.focused
            || self.pf_bind_input.focused
            || self.pf_target_input.focused
            || self.agent_prompt_input.focused
            || self.editor_text_focused()
            || self.tree_filter_input.focused
            || self.settings_search_input.focused
            || self.session_search_input.focused
            || self.model_search_input.focused
            || self.mcp_draft_name.focused
            || self.mcp_draft_command.focused
            || self.mcp_draft_args.focused
            || self.mcp_draft_url.focused
            || self.mcp_draft_capabilities.focused
            || self.agent_role_binding_inputs.values().any(|t| t.focused)
            || self.agent_role_fallback_inputs.values().any(|t| t.focused)
            || self.plugins.management.source_input.focused
            || self.plugins.management.subdir_input.focused
            || self.plugins.management.config_input.focused
    }

    fn blur_text_inputs(&mut self, tx: Option<&mut Tx>) {
        self.palette_input.focused = false;
        self.rename.input.focused = false;
        self.inline_edit_input.focused = false;
        self.find_input.focused = false;
        self.replace_input.focused = false;
        self.search_input.focused = false;
        self.git_commit_input.focused = false;
        self.pty_cmd_input.focused = false;
        self.terminal.input.focused = false;
        self.transfer_local_input.focused = false;
        for e in &mut self.transfer.filters {
            e.focused = false;
        }
        self.transfer_remote_input.focused = false;
        self.transfer_exclude_input.focused = false;
        self.pf_bind_input.focused = false;
        self.pf_target_input.focused = false;
        self.agent_prompt_input.focused = false;
        self.blur_connection_editor();
        self.tree_filter_input.focused = false;
        self.settings_search_input.focused = false;
        self.session_search_input.focused = false;
        self.model_search_input.focused = false;
        self.mcp_draft_name.focused = false;
        self.mcp_draft_command.focused = false;
        self.mcp_draft_args.focused = false;
        self.mcp_draft_url.focused = false;
        self.mcp_draft_capabilities.focused = false;
        for te in self.agent_role_binding_inputs.values_mut() {
            te.focused = false;
        }
        for te in self.agent_role_fallback_inputs.values_mut() {
            te.focused = false;
        }
        self.plugins.management.source_input.focused = false;
        self.plugins.management.subdir_input.focused = false;
        self.plugins.management.config_input.focused = false;
        self.preedit.clear();
        if let Some(tx) = tx {
            tx.blur();
        }
    }

    /// 按工作区相对路径打开文件：本机工作区直接读盘，远端工作区自动走远端文件读取。
    pub(super) fn open_workspace_rel(&mut self, rel: &str) {
        let rel = rel.trim().trim_start_matches("./");
        if rel.is_empty() {
            return;
        }
        if self.no_project {
            self.status_notice = self
                .tr(
                    "无项目状态下不打开工作区文件，请先打开或新建项目。",
                    "No project open. Open or create a project first.",
                )
                .into();
            return;
        }
        if self.remote.is_some() {
            if let Some(idx) = self
                .tabs
                .iter()
                .position(|tab| tab.remote_rel_path.as_deref() == Some(rel))
            {
                self.active_tab = idx;
                self.show_tab(DrawerTab::Files);
                self.sync_active_tab_to_lsp("open");
                return;
            }
            if let Some(client) = &self.client {
                client.request_fs_read(FsReadReq {
                    workspace_root: self.workspace_root_str(),
                    rel_path: rel.to_string(),
                    max_bytes: 0,
                });
            }
            return;
        }
        let target = self.workspace_root.join(rel);
        self.open_file(&target);
    }

    /// 打开或切换到指定磁盘文件。
    pub fn open_file(&mut self, path: &Path) {
        if self.no_project {
            self.status_notice = self
                .tr(
                    "无项目状态下不打开工作区文件，请先打开或新建项目。",
                    "No project open. Open or create a project first.",
                )
                .into();
            return;
        }
        if self.remote.is_some() {
            self.status_notice = self
                .tr(
                    "请切回本机打开本地文件",
                    "Switch to local to open this file",
                )
                .into();
            return;
        }
        self.files.directory = None;
        let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if self.mode == AppMode::LiteSingleFile && self.tabs.is_empty() && self.recovery.is_none() {
            self.files.lite_target = Some(canon.clone());
        }
        if let Some(idx) = self.tabs.iter().position(|tab| tab.path == canon) {
            self.active_tab = idx;
            self.show_tab(DrawerTab::Files);
            self.sync_active_tab_to_lsp("open");
            return;
        }

        let backend = LocalDiskBackend;
        match backend.open_document(path) {
            Ok(OpenPayload::InMemory { text, meta }) => {
                let doc = EditorDocument::from_loaded_text(&text, meta);
                self.push_tab(canon, doc);
            }
            Ok(OpenPayload::StreamingUtf8 {
                resolved_path,
                meta,
            }) => match EditorDocument::open_streaming_utf8(&resolved_path, meta) {
                Ok(doc) => self.push_tab(canon, doc),
                Err(err) => self.status_notice = format!("打开失败: {err}"),
            },
            Err(err) => {
                self.status_notice = err.to_string();
            }
        }
    }

    fn push_tab(&mut self, path: PathBuf, doc: EditorDocument) {
        self.split_preview = false;
        let mut tab = TabDoc::from_loaded(path, doc);
        self.plugins.prepare_tab(&mut tab);
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        if self.mode == AppMode::FullWorkspace {
            self.center_mode = CenterMode::Agent;
            self.show_tab(DrawerTab::Files);
        } else {
            self.center_mode = CenterMode::Editor;
        }
        self.status_notice.clear();
        self.sync_active_tab_to_lsp("open");
    }

    /// 原子保存当前标签页，并在遇到磁盘外部并发修改时弹出冲突解决条（FR-A18）。
    pub fn save_active(&mut self, force_overwrite: bool) {
        if !self.can_edit() {
            self.readonly_notice();
            return;
        }
        let idx = self.active_tab;
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        if tab.saving.is_some() {
            self.status_notice = "正在等待远端确认保存".into();
            return;
        }
        if let Some(e) = tab.doc.stream_error() {
            self.status_notice = format!("文件读取失败，无法保存。{e}");
            return;
        }
        if !tab.doc.is_stream_done() {
            self.status_notice = "大文件仍在后台加载中，暂不允许保存".to_string();
            return;
        }
        if let Some(rel) = tab.remote_rel_path.clone() {
            if !self.snapshot.connected
                || !self.snapshot.is_remote
                || tab.remote_origin.is_none()
                || tab.remote_origin != self.remote
            {
                self.status_notice = "请先连接打开此文件的远端工作区".into();
                return;
            }
            let expected_ms = tab.remote_modified_ms;
            let text = tab.doc.export_string();
            if let Some(client) = &self.client {
                client.request_fs_write(FsWriteReq {
                    workspace_root: self.workspace_root_str(),
                    rel_path: rel.clone(),
                    content: text.into_bytes(),
                    expected_modified_ms: expected_ms,
                    force: force_overwrite,
                });
                self.tabs[idx].saving = Some(tab.doc.revision());
                self.status_notice = format!("正在远端保存 {rel}…");
            }
            return;
        }
        let _permit = match self.local_write(&[&tab.path]) {
            Ok(permit) => permit,
            Err(e) => {
                self.status_notice = e;
                return;
            }
        };
        // 打开时已记录真实路径。之后出现的新链接不能改变保存目的地。
        if tab.path.is_symlink() || tab.path.canonicalize().is_ok_and(|p| p != tab.path) {
            self.status_notice = "保存路径已被替换，请检查文件或另存为".into();
            return;
        }
        let backend = LocalDiskBackend;
        let text = tab.doc.export_string();
        let expected = tab.doc.disk_sha256().to_string();
        match backend.save_atomic(
            &tab.path,
            &text,
            tab.doc.encoding(),
            tab.doc.line_ending(),
            Some(&expected),
            force_overwrite,
        ) {
            Ok(new_sha) => {
                self.tabs[idx].doc.mark_saved(new_sha);
                self.tabs[idx].disk_stamp = files::stamp(&self.tabs[idx].path);
                if self
                    .conflict_prompt
                    .as_ref()
                    .is_some_and(|c| c.tab_idx == idx)
                {
                    self.conflict_prompt = None;
                }
                self.status_notice = format!("已保存 {}", self.tabs[idx].title);
                self.sync_active_tab_to_lsp("save");
                self.checkpoint(false);
            }
            Err(SaveError::ExternalConflict { .. }) => {
                self.conflict_prompt = Some(ConflictPrompt {
                    preview: None,
                    tab_idx: idx,
                    path: tab.path.clone(),
                });
                self.status_notice = t(self.locale, TextKey::ConflictBannerTitle).to_string();
            }
            Err(err) => {
                self.status_notice = format!("保存失败: {err}");
            }
        }
    }

    pub fn reload_conflict_tab(&mut self) {
        let Some(prompt) = self.conflict_prompt.take() else {
            return;
        };
        if let Err(err) = self.reload_from_disk(prompt.tab_idx) {
            self.conflict_prompt = Some(prompt);
            self.status_notice = format!("重载失败。{err}");
        } else {
            self.checkpoint(false);
        }
    }
    fn reload_from_disk(&mut self, idx: usize) -> Result<(), String> {
        let tab = &self.tabs[idx];
        let doc = match LocalDiskBackend
            .open_document(&tab.path)
            .map_err(|e| e.to_string())?
        {
            OpenPayload::InMemory { text, meta } => EditorDocument::from_loaded_text(&text, meta),
            OpenPayload::StreamingUtf8 {
                resolved_path,
                meta,
            } => EditorDocument::open_streaming_utf8(&resolved_path, meta)
                .map_err(|e| e.to_string())?,
        };
        let mut new = TabDoc::from_loaded(tab.path.clone(), doc);
        new.markdown_preview = tab.markdown_preview;
        new.scroll = tab.scroll.clone();
        new.cursors
            .set_single(new.doc.clamp_char_boundary(tab.cursors.primary()));
        self.status_notice = format!("已重载 {}", tab.title);
        self.tabs[idx] = new;
        if self.active_tab == idx {
            self.sync_active_tab_to_lsp("change");
        }
        Ok(())
    }

    /// 有未保存的编辑时只提示冲突，用户确认后才替换缓冲区。
    pub fn poll_external_clean_reload(&mut self) {
        let idx = self.active_tab;
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        if tab.remote_rel_path.is_some()
            || tab.doc.disk_sha256().is_empty()
            || !tab.doc.is_stream_done()
        {
            return;
        }
        tab.disk_stamp = files::stamp(&tab.path);
        if tab.disk_stamp.is_none() {
            self.status_notice = format!("磁盘上找不到 {}，可另存为保留内容", tab.title);
        } else {
            match LocalDiskBackend.check_external_change(&tab.path, tab.doc.disk_sha256(), true) {
                Ok(ExternalChangeState::Unchanged) => return,
                Err(e) => {
                    self.status_notice = e.to_string();
                    return;
                }
                _ if !tab.doc.is_dirty() => {
                    if let Err(e) = self.reload_from_disk(idx) {
                        self.status_notice = e;
                    }
                    return;
                }
                _ => {}
            }
        }
        self.conflict_prompt = Some(ConflictPrompt {
            tab_idx: idx,
            path: tab.path.clone(),
            preview: None,
        });
    }

    /// 补丁落盘、回滚或任务结束后，自动重载未修改且无冲突的本机已打开标签，绝不覆盖脏缓冲区。
    pub(super) fn reload_clean_open_tabs(&mut self) {
        let saved_active = self.active_tab;
        let len = self.tabs.len();
        let mut reloaded_any = false;
        for idx in 0..len {
            let candidate = {
                let tab = &self.tabs[idx];
                if tab.remote_rel_path.is_some()
                    || tab.doc.is_dirty()
                    || tab.conflicted
                    || tab.saving.is_some()
                    || tab.doc.disk_sha256().is_empty()
                    || !tab.doc.is_stream_done()
                {
                    None
                } else {
                    Some((tab.path.clone(), tab.doc.disk_sha256().to_string()))
                }
            };
            let Some((path, old_sha)) = candidate else {
                continue;
            };
            if let Ok(state) = LocalDiskBackend.check_external_change(&path, &old_sha, true)
                && state != ExternalChangeState::Unchanged
                && self.reload_from_disk(idx).is_ok()
            {
                reloaded_any = true;
                if idx != saved_active {
                    self.sync_tab_to_lsp(idx, "change");
                }
            }
        }
        if reloaded_any {
            self.active_tab = saved_active.min(self.tabs.len().saturating_sub(1));
        }
    }

    /// 执行统一命令 ID（核心命令 + L1 模块命令）。
    pub fn execute_command(&mut self, cmd_id: &str, mut tx: Option<&mut Tx>) {
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        if !self.can_edit() && matches!(cmd_id, "editor.undo" | "editor.redo" | "file.save_as") {
            self.readonly_notice();
            return;
        }
        match cmd_id {
            "file.open" | "file.open_folder" | "file.menu" | "file.new" | "file.new_dir"
            | "file.move" | "file.delete" => {
                if let Some(tx) = tx {
                    files::command(self, cmd_id, tx);
                }
            }
            "file.save" => self.save_active(false),
            "file.save_all" => {
                self.save_all();
            }
            "file.save_as" => {
                if let Some(tx) = tx {
                    self.save_as(tx)
                }
            }
            "file.close_tab" => self.close_active_tab(),
            "workbench.command_palette" => {
                self.close_picker(None);
                if self.command_palette_open {
                    self.command_palette_open = false;
                    self.blur_text_inputs(tx.as_deref_mut());
                } else {
                    self.launcher_open = false;
                    self.global_search_open = false;
                    self.command_palette_open = true;
                    self.blur_text_inputs(tx.as_deref_mut());
                    self.palette_input = TextEdit::new("");
                    self.palette_index = 0;
                    if let Some(tx) = tx {
                        tx.focus("palette-input", true);
                    }
                }
            }
            "editor.find" => {
                self.find_open = !self.find_open || !self.editor_visible();
                self.blur_text_inputs(tx.as_deref_mut());
                if self.find_open {
                    self.show_tab(DrawerTab::Files);
                    if let Some(tx) = tx {
                        tx.focus("find-input", true);
                    }
                }
            }
            "editor.undo" | "editor.redo" => {
                let Some(tab) = self.active_tab_mut() else {
                    return;
                };
                let changed = if cmd_id == "editor.undo" {
                    tab.doc.undo(&mut tab.cursors)
                } else {
                    tab.doc.redo(&mut tab.cursors)
                };
                if changed {
                    tab.sync_derived();
                    tab.ensure_caret_visible(lh, tx);
                    self.assist.close();
                    self.sync_active_tab_to_lsp("change");
                }
            }
            "editor.add_cursor_below" => {
                if let Some(tab) = self.active_tab_mut() {
                    let doc_ref = &tab.doc;
                    tab.cursors.add_cursor_below(doc_ref);
                    tab.ensure_caret_visible(lh, tx);
                    self.status_notice = format!("多光标数量: {}", tab.cursors.all().len());
                }
            }
            "markdown.toggle_view" => {
                self.split_preview = false;
                if let Some(tab) = self.active_tab_mut()
                    && tab.highlighter.language() == LanguageId::Markdown
                {
                    tab.markdown_preview = !tab.markdown_preview;
                    tab.sync_derived();
                }
            }
            "view.toggle_left_rail" if self.mode == AppMode::LiteSingleFile => {
                self.outline_open = !self.outline_open
            }
            "view.toggle_left_rail" if self.last_layout.get().overlay => {
                self.overlay_open = !self.overlay_open
            }
            "view.toggle_left_rail" => self.left_rail_open = !self.left_rail_open,
            "view.toggle_drawer" if self.mode == AppMode::LiteSingleFile => {
                self.outline_open = !self.outline_open
            }
            "view.toggle_drawer" => {
                self.blur_text_inputs(tx);
                self.drawer_open =
                    !(self.drawer_open && (!self.last_layout.get().mobile || self.mobile_panel));
                self.mobile_panel = self.drawer_open;
                self.terminal_max = false;
            }
            "view.files" => {
                self.activate_tab(DrawerTab::Files);
            }
            "view.ssh" => {
                self.activate_tab(DrawerTab::Remote);
            }
            "view.toggle_theme" => self.theme_kind = self.theme_kind.toggle(),
            "view.toggle_locale" => {
                self.locale = self.locale.toggle();
                if self.mode == AppMode::LiteSingleFile {
                    self.snapshot.status_label = t(self.locale, TextKey::ModeLite).to_string();
                }
            }
            "search.global" => {
                self.open_global_search_with_focus(tx, true);
            }
            "search.workspace_symbol" => {
                if self.show_tab(DrawerTab::Lsp) {
                    let query = self.search_input.text.clone();
                    self.trigger_lsp_query("workspace_symbol", query);
                }
            }
            "lsp.rename" => self.open_rename(tx),
            "agent.inline_edit" => self.open_inline_edit(tx),
            "agent.switch_model" => {
                self.center_mode = CenterMode::Agent;
                self.mobile_panel = false;
                self.open_picker(PickerMenu::Model, tx.as_deref_mut());
                if self.picker_menu == PickerMenu::Model {
                    self.model_search_input = TextEdit::new("");
                    self.model_search_input.focused = true;
                    if let Some(tx) = tx {
                        tx.focus("model-picker-search", true);
                    }
                }
            }
            "agent.refresh_models" => self.trigger_agent_models_refresh(),
            "lsp.completion" | "lsp.signature" | "lsp.format" | "lsp.quick_fix" => {
                self.blur_text_inputs(tx);
                if self.show_tab(DrawerTab::Files) {
                    let kind = match cmd_id {
                        "lsp.completion" => "completion",
                        "lsp.signature" => "signature",
                        "lsp.quick_fix" => "code_action",
                        _ => "formatting",
                    };
                    self.start_assist(kind, false);
                }
            }
            "lsp.goto_definition" => {
                self.trigger_lsp_query("definition", String::new());
            }
            "lsp.hover" => {
                if self.show_tab(DrawerTab::Lsp) {
                    self.trigger_lsp_query("hover", String::new());
                }
            }
            "lsp.references" => {
                if self.show_tab(DrawerTab::Lsp) {
                    self.trigger_lsp_query("references", String::new());
                }
            }
            "lsp.diagnostics" => {
                if self.show_tab(DrawerTab::Lsp) {
                    self.trigger_lsp_query("diagnostics", String::new());
                }
            }
            "git.panel" => {
                if self.show_tab(DrawerTab::Git) {
                    self.trigger_git_status();
                }
            }
            "terminal.toggle" => {
                if self.show_tab(DrawerTab::Terminal) && !self.pty_attached {
                    self.trigger_pty_open_or_reattach(self.pty_session_id.unwrap_or(0));
                }
            }
            "config.inspect" => {
                self.show_tab(DrawerTab::Launcher);
                self.trigger_config_inspect(None);
            }
            "remote.connect" if self.mode == AppMode::FullWorkspace => {
                self.show_tab(DrawerTab::Remote);
                self.open_hosts(tx);
            }
            "remote.disconnect" => self.disconnect_remote(),
            "remote.transfer" => {
                self.activate_tab(DrawerTab::Transfer);
            }
            "remote.port_forward" => {
                if self.show_tab(DrawerTab::Remote) {
                    self.ssh_details = true;
                    self.trigger_port_forward_list();
                }
            }
            "agent.toggle_view" => {
                if self.mode == AppMode::FullWorkspace {
                    self.leave_settings();
                    self.center_mode = CenterMode::Agent;
                    self.trigger_agent_refresh();
                }
            }
            "workbench.settings" => {
                self.open_settings(self.settings_section);
            }
            "agent.new_task" => {
                if self.mode == AppMode::FullWorkspace {
                    self.start_new_session();
                }
            }
            "agent.review_drawer" => {
                self.show_tab(DrawerTab::Review);
                self.trigger_agent_refresh();
            }
            "agent.audit_verify" => {
                self.show_tab(DrawerTab::Review);
                if let Some(client) = &self.client {
                    client.request_agent_audit_verify(self.workspace_root_str());
                }
            }
            other => {
                let active_doc = self.tabs.get(self.active_tab).map(|t| &t.doc);
                if let Some(out) = self.module_host.dispatch(other, active_doc, self.locale) {
                    self.last_module_output = out.clone();
                    self.status_notice = out;
                    self.drawer_open = true;
                }
            }
        }
    }

    pub fn find_next_in_active(&mut self, tx: Option<&mut Tx>) {
        let query = self.find_input.text.clone();
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        let mut match_count = 0usize;
        let mut found_notice = None;
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            let matches = tab.doc.find_all(&query, true);
            match_count = matches.len();
            if matches.is_empty() {
                found_notice = Some(format!("未找到: {query}"));
            } else {
                let cur = tab.cursors.primary();
                let next = matches
                    .iter()
                    .find(|r| r.start > cur)
                    .or_else(|| matches.first())
                    .cloned();
                if let Some(r) = next {
                    tab.cursors.set_single(r.start);
                    tab.markdown_preview = false;
                    tab.ensure_caret_visible(lh, tx);
                    found_notice = Some(format!("匹配 {match_count} 处"));
                }
            }
        }
        self.last_find_matches = match_count;
        if let Some(notice) = found_notice {
            self.status_notice = notice;
        }
    }

    pub fn replace_all_in_active(&mut self) {
        if !self.can_edit() {
            self.readonly_notice();
            return;
        }
        let query = self.find_input.text.clone();
        let repl = self.replace_input.text.clone();
        if let Some(tab) = self.active_tab_mut() {
            let count = tab.doc.replace_all(&query, &repl, true, &mut tab.cursors);
            tab.sync_derived();
            self.last_find_matches = count;
            self.status_notice = format!("已替换 {count} 处");
        }
    }

    pub fn jump_to_heading_line(&mut self, line: usize, tx: Option<&mut Tx>) {
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        if let Some(tab) = self.active_tab_mut() {
            let byte = tab.doc.line_start_byte(line);
            tab.cursors.set_single(byte);
            tab.markdown_preview = false;
            tab.ensure_caret_visible(lh, tx);
        }
    }

    /// 关闭指定下标标签页，同步通知 LSP 并安全更新 `active_tab`。
    pub fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        if self.tabs[idx].doc.is_dirty() {
            self.files.pending = Some(files::Pending::Tab(idx));
            return;
        }
        self.remove_tab(idx);
    }

    fn close_lsp_path(&mut self, path: &Path) {
        if self.lsp_synced_tabs.remove(path)
            && self.mode == AppMode::FullWorkspace
            && self.snapshot.connected
            && let (Some(client), Some(lang)) = (&self.client, Self::lsp_language_for_path(path))
        {
            self.lsp_doc_version += 1;
            client.request_lsp_doc_sync(LspDocSyncReq {
                workspace_root: self.workspace_root_str(),
                language: lang.to_string(),
                file_path: path.to_string_lossy().into_owned(),
                action: "close".to_string(),
                version: self.lsp_doc_version,
                text: String::new(),
            });
        }
    }

    fn remove_tab(&mut self, idx: usize) {
        let removed = self.tabs.remove(idx);
        self.files.directory = None;
        self.close_lsp_path(&removed.path);
        if let Some(prompt) = &mut self.conflict_prompt {
            if prompt.tab_idx == idx {
                self.conflict_prompt = None;
            } else if prompt.tab_idx > idx {
                prompt.tab_idx -= 1;
            }
        }
        if self.tabs.is_empty() {
            self.active_tab = 0;
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if idx < self.active_tab {
            self.active_tab = self.active_tab.saturating_sub(1);
        }
        self.checkpoint(false);
    }

    pub fn close_active_tab(&mut self) {
        let idx = self.active_tab;
        self.close_tab(idx);
    }

    fn workspace_root_str(&self) -> String {
        self.remote.as_ref().map_or_else(
            || self.workspace_root.to_string_lossy().into_owned(),
            |t| t.remote_workspace.clone(),
        )
    }

    fn lsp_language_for_path(path: &Path) -> Option<&'static str> {
        match LanguageId::from_path(path) {
            LanguageId::Rust => return Some("rust"),
            LanguageId::Go => return Some("go"),
            _ => {}
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Some("typescript"),
            "py" | "pyi" => Some("python"),
            _ => None,
        }
    }

    fn sync_active_tab_to_lsp(&mut self, action: &str) {
        self.sync_tab_to_lsp(self.active_tab, action);
    }

    fn sync_tab_to_lsp(&mut self, index: usize, action: &str) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if !self.can_edit_path(&tab.path)
            || self.mode != AppMode::FullWorkspace
            || !self.snapshot.connected
        {
            return;
        }
        let Some(client) = &self.client else { return };
        let Some(lang) = Self::lsp_language_for_path(&tab.path) else {
            return;
        };
        let action = if self.lsp_synced_tabs.insert(tab.path.clone()) {
            "open"
        } else {
            action
        };
        self.lsp_doc_version += 1;
        client.request_lsp_doc_sync(LspDocSyncReq {
            workspace_root: self.workspace_root_str(),
            language: lang.to_string(),
            file_path: tab.path.to_string_lossy().into_owned(),
            action: action.to_string(),
            version: self.lsp_doc_version,
            text: if tab.doc.byte_len() <= 2 * 1024 * 1024 {
                tab.doc.export_string()
            } else {
                String::new()
            },
        });
    }

    pub fn jump_to_file_location(
        &mut self,
        file: &str,
        line: u32,
        col_utf16: u32,
        tx: Option<&mut Tx>,
    ) {
        let p = Path::new(file);
        let pos = TextPosition::new(line, col_utf16);
        if let Some(target) = &self.remote {
            let path = if p.is_absolute() {
                let Ok(path) = p.strip_prefix(&target.remote_workspace) else {
                    self.status_notice = self
                        .tr("文件不在远端工作区内", "Outside the remote workspace")
                        .into();
                    return;
                };
                path
            } else {
                p
            };
            let rel = path.to_string_lossy().into_owned();
            if let Some(idx) = self
                .tabs
                .iter()
                .position(|tab| tab.remote_rel_path.as_ref() == Some(&rel))
            {
                self.active_tab = idx;
                self.show_tab(DrawerTab::Files);
                self.move_to_location(pos, tx);
            } else if self.snapshot.connected
                && let Some(client) = &self.client
            {
                self.files.remote_jump = Some((rel.clone(), pos));
                client.request_fs_read(FsReadReq {
                    workspace_root: target.remote_workspace.clone(),
                    rel_path: rel,
                    max_bytes: 0,
                });
            }
            return;
        }
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.workspace_root.join(p)
        };
        self.open_file(&resolved);
        let expected = resolved.canonicalize().unwrap_or(resolved);
        if self
            .active_tab_ref()
            .is_some_and(|tab| tab.path == expected)
        {
            self.move_to_location(pos, tx);
        }
    }
    fn move_to_location(&mut self, pos: TextPosition, tx: Option<&mut Tx>) {
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        if let Some(tab) = self.active_tab_mut() {
            let byte = tab
                .doc
                .pos_to_byte(pos)
                .unwrap_or_else(|| tab.doc.line_start_byte(pos.line as usize));
            tab.cursors.set_single(byte);
            tab.markdown_preview = false;
            tab.ensure_caret_visible(lh, tx);
        }
    }

    fn trigger_search(&self) {
        if let Some(client) = &self.client {
            client.request_search(SearchReq {
                workspace_root: self.workspace_root_str(),
                query: self.search_input.text.clone(),
                regex: self.search_regex,
                case_sensitive: self.search_case,
                respect_gitignore: self.respect_gitignore,
                file_glob: String::new(),
                max_results: 300,
            });
        }
    }

    fn trigger_git_status(&mut self) {
        if self.no_project {
            return;
        }
        self.refresh_svn_status();
        if let Some(client) = &self.client {
            let root = self.workspace_root_str();
            client.request_git_status(root.clone());
            client.request_git_diff(root, String::new(), false);
        }
    }

    pub(crate) fn svn_plugin_view(&self) -> Option<&harnix_plugin::ui::UiViewSnapshot> {
        self.plugins
            .views
            .shared
            .get(&("harnix.svn".to_owned(), "svn.panel".to_owned()))
    }

    pub(crate) fn svn_branch_label(&self) -> Option<&str> {
        let snap = self
            .plugins
            .views
            .shared
            .get(&("harnix.svn".to_owned(), "svn.branch".to_owned()))?;
        match &snap.root.primitive {
            harnix_plugin::ui::UiPrimitive::Badge { label, .. } => Some(label.as_str()),
            harnix_plugin::ui::UiPrimitive::Text { value, .. } => Some(value.as_str()),
            _ => None,
        }
    }

    pub(crate) fn svn_plugin_active(&self) -> bool {
        self.svn_plugin_view().is_some()
            || self.plugins.catalog.entries.iter().any(|e| {
                e.instance
                    .as_ref()
                    .is_some_and(|i| i.plugin_id == "harnix.svn")
            })
    }

    pub(crate) fn trigger_svn_plugin_action(&mut self, action_id: &str) -> bool {
        if !self.snapshot.connected {
            self.status_notice = self
                .tr("请先连接工作区服务", "Connect to a workspace first")
                .into();
            return false;
        }
        if !self.can_edit() {
            self.readonly_notice();
            return false;
        }
        let Some(identity) = self.svn_plugin_view().map(|v| v.identity.clone()) else {
            if self.svn_panel.detected {
                self.status_notice = self
                    .tr(
                        "检测到 SVN 工作副本，请先在设置中启用 SVN 插件",
                        "SVN working copy detected; enable the SVN plugin in Settings",
                    )
                    .into();
            }
            return false;
        };
        let mut form_values = std::collections::BTreeMap::new();
        if !matches!(action_id, "refresh" | "cancel") {
            for ((pid, vid, name), field) in &self.plugins.views.inputs {
                if pid == &identity.plugin_id && vid == &identity.view_id {
                    form_values.insert(name.clone(), field.edit.text.clone());
                }
            }
        }
        self.send_plugin_ui_action(identity, action_id.to_owned(), form_values, Vec::new());
        true
    }

    pub(crate) fn refresh_svn_status(&mut self) {
        if self.no_project {
            self.svn_panel.detected = false;
            self.svn_panel.summary.clear();
            self.svn_panel.last_refresh = Some(Instant::now());
            return;
        }
        if self.remote.is_some() {
            // 远程工作区不探测本机同名 .svn 目录，但远端已启用插件时仍可刷新远端视图。
            self.svn_panel.detected = false;
            self.svn_panel.last_refresh = Some(Instant::now());
            if self.svn_plugin_active() {
                self.svn_panel.refresh_count = self.svn_panel.refresh_count.saturating_add(1);
                self.svn_panel.summary = self
                    .svn_branch_label()
                    .map(str::to_owned)
                    .unwrap_or_else(|| self.tr("SVN 插件已就绪", "SVN plugin ready").into());
                if self.snapshot.connected && self.can_edit() && self.svn_plugin_view().is_some() {
                    self.trigger_svn_plugin_action("refresh");
                }
            } else {
                self.svn_panel.summary.clear();
            }
            return;
        }
        let detected = self.workspace_root.join(".svn").is_dir();
        self.svn_panel.detected = detected;
        self.svn_panel.last_refresh = Some(Instant::now());
        if detected || self.svn_plugin_active() {
            self.svn_panel.refresh_count = self.svn_panel.refresh_count.saturating_add(1);
            if self.svn_plugin_active() {
                self.svn_panel.summary = self
                    .svn_branch_label()
                    .map(str::to_owned)
                    .unwrap_or_else(|| self.tr("SVN 插件已就绪", "SVN plugin ready").into());
                if self.snapshot.connected && self.can_edit() && self.svn_plugin_view().is_some() {
                    self.trigger_svn_plugin_action("refresh");
                }
            } else {
                self.svn_panel.summary = self
                    .tr(
                        "检测到 SVN 工作副本 · 未启用插件",
                        "SVN working copy detected · plugin disabled",
                    )
                    .into();
            }
        } else {
            self.svn_panel.summary.clear();
        }
    }

    pub(crate) fn maybe_refresh_svn_background(&mut self, now: Instant) -> bool {
        if self.no_project || self.remote.is_some() {
            let changed = self.svn_panel.detected;
            self.svn_panel.detected = false;
            self.svn_panel.summary.clear();
            self.svn_panel.last_refresh = Some(now);
            return changed;
        }
        if self
            .svn_panel
            .last_refresh
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(30))
        {
            return false;
        }
        let was_detected = self.svn_panel.detected;
        self.refresh_svn_status();
        self.svn_panel.last_refresh = Some(now);
        was_detected != self.svn_panel.detected
    }

    fn trigger_git_diff(&self, path: String, staged: bool) {
        if let Some(client) = &self.client {
            client.request_git_diff(self.workspace_root_str(), path, staged);
        }
    }

    pub fn open_inline_edit(&mut self, tx: Option<&mut Tx>) {
        if self.mode != AppMode::FullWorkspace
            || !self.snapshot.connected
            || self.snapshot.sftp_only
        {
            self.status_notice = self
                .tr(
                    "请先连接工作区服务后再使用内联改写",
                    "Connect to a workspace first before inline edit",
                )
                .into();
            return;
        }
        if !self.can_edit() {
            self.readonly_notice();
            return;
        }
        let Some(tab) = self.active_tab_ref() else {
            self.status_notice = self
                .tr("请先打开要改写的代码文件", "Open a code file first")
                .into();
            return;
        };
        if tab.markdown_preview {
            self.status_notice = self
                .tr(
                    "请切换到源码视图后再使用内联改写",
                    "Switch to source view before inline edit",
                )
                .into();
            return;
        }
        let (start_byte, end_byte) = if let Some(range) = tab.cursors.selection() {
            (range.start, range.end)
        } else {
            let line = tab.caret_pos().line as usize;
            (
                tab.doc.line_start_byte(line),
                tab.doc.line_content_end_byte(line),
            )
        };
        let original_text = tab.doc.slice_string(start_byte..end_byte);
        let prefix_start = start_byte.saturating_sub(4 * 1024);
        let suffix_end = (end_byte + 4 * 1024).min(tab.doc.byte_len());
        let prefix_full = tab.doc.slice_string(prefix_start..start_byte);
        let suffix_full = tab.doc.slice_string(end_byte..suffix_end);
        let mut p_start = prefix_full.len().saturating_sub(4 * 1024);
        while p_start < prefix_full.len() && !prefix_full.is_char_boundary(p_start) {
            p_start += 1;
        }
        let mut s_end = suffix_full.len().min(4 * 1024);
        while s_end > 0 && !suffix_full.is_char_boundary(s_end) {
            s_end -= 1;
        }
        let state = InlineEditState {
            tab_id: tab.id,
            file_path: tab.path.to_string_lossy().into_owned(),
            start_byte,
            end_byte,
            original_text,
            prefix_context: prefix_full[p_start..].to_string(),
            suffix_context: suffix_full[..s_end].to_string(),
            loading: false,
            replacement: None,
            unified_diff: String::new(),
            error: String::new(),
            provider: if self.is_auto_model() {
                "auto".into()
            } else {
                self.selected_connection_id.clone()
            },
            model: if self.is_auto_model() {
                "auto".into()
            } else {
                self.selected_model.clone()
            },
        };
        self.close_picker(None);
        self.assist.close();
        self.blur_text_inputs(None);
        self.show_tab(DrawerTab::Files);
        self.inline_edit = Some(state);
        self.inline_edit_input = TextEdit::new("");
        self.inline_edit_input.focused = true;
        if let Some(tx) = tx {
            tx.focus("inline-edit-input", true);
        }
    }

    pub fn submit_inline_edit(&mut self) {
        let instruction = self.inline_edit_input.text.trim().to_string();
        if instruction.is_empty() {
            let msg = self
                .tr("请输入改写要求", "Enter an edit instruction")
                .to_string();
            if let Some(ie) = self.inline_edit.as_mut() {
                ie.error = msg;
            }
            return;
        }
        if self.client.is_none() {
            let msg = self
                .tr("尚未连接到工作区服务", "Not connected to daemon")
                .to_string();
            if let Some(ie) = self.inline_edit.as_mut() {
                ie.error = msg;
            }
            return;
        }
        let workspace_root = self.workspace_root_str();
        let (ie_provider, ie_model) = match self.inline_edit.as_ref() {
            Some(ie) => (ie.provider.clone(), ie.model.clone()),
            None => return,
        };
        let (provider_override, model_override) =
            if ie_provider == "auto" || ie_model == "auto" || ie_model.trim().is_empty() {
                ("auto".to_string(), "auto".to_string())
            } else {
                (ie_provider, ie_model)
            };
        let Some(ie) = self.inline_edit.as_mut() else {
            return;
        };
        ie.loading = true;
        ie.error.clear();
        ie.replacement = None;
        ie.unified_diff.clear();
        let req = harnix_protocol::AgentInlineEditReq {
            workspace_root,
            file_path: ie.file_path.clone(),
            selected_text: ie.original_text.clone(),
            prefix_context: ie.prefix_context.clone(),
            suffix_context: ie.suffix_context.clone(),
            instruction,
            provider_override,
            model_override,
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode_override: self.agent_egress_mode.clone(),
        };
        if let Some(client) = &self.client {
            client.request_agent_inline_edit(req);
        }
    }

    pub fn accept_inline_edit(&mut self, tx: Option<&mut Tx>) {
        let Some(ie) = self.inline_edit.as_ref() else {
            return;
        };
        let Some(replacement) = ie.replacement.clone() else {
            return;
        };
        let tab_id = ie.tab_id;
        let start_byte = ie.start_byte;
        let end_byte = ie.end_byte;
        let original = ie.original_text.clone();
        let conflict_msg = self
            .tr(
                "目标文本已变化，请取消后重新发起内联改写",
                "Target text changed; cancel and reopen inline edit",
            )
            .to_string();
        let Some(tab) = self.active_tab_mut() else {
            self.inline_edit = None;
            return;
        };
        if tab.id != tab_id
            || end_byte > tab.doc.byte_len()
            || tab.doc.slice_string(start_byte..end_byte) != original
        {
            if let Some(st) = self.inline_edit.as_mut() {
                st.error = conflict_msg;
            }
            return;
        }
        if let Err(err) = tab
            .doc
            .apply_edits(&mut tab.cursors, vec![(start_byte..end_byte, replacement)])
        {
            if let Some(st) = self.inline_edit.as_mut() {
                st.error = err.to_string();
            }
            return;
        }
        tab.sync_derived();
        tab.sync_horizontal_window();
        self.status_notice = self
            .tr(
                "已应用内联改写（未保存，可按 Undo 一次撤销）",
                "Applied inline edit (unsaved; single Undo reverts)",
            )
            .into();
        self.close_picker(None);
        self.inline_edit = None;
        self.inline_edit_input.focused = false;
        if let Some(tx) = tx {
            tx.blur();
        }
    }

    pub fn cancel_inline_edit(&mut self, tx: Option<&mut Tx>) {
        self.close_picker(None);
        self.inline_edit = None;
        self.inline_edit_input.focused = false;
        if let Some(tx) = tx {
            tx.blur();
        }
    }

    pub fn trigger_git_draft(&mut self) {
        if self.no_project {
            return;
        }
        if !self.snapshot.connected || self.snapshot.sftp_only {
            self.status_notice = "请先连接工作区再生成提交草稿".to_string();
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        self.git_draft_loading = true;
        self.status_notice = "正在根据改动生成提交说明与 PR 草案…".to_string();
        let (provider_override, model_override) = self.request_model_overrides();
        client.request_agent_git_draft(harnix_protocol::AgentGitDraftReq {
            workspace_root: self.workspace_root_str(),
            provider_override,
            model_override,
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode_override: self.agent_egress_mode.clone(),
        });
    }

    fn trigger_git_action(&self, action: &str, paths: Vec<String>, arg: String) {
        if !self.whole_workspace() && !matches!(action, "log" | "branches") {
            return;
        }
        if let Some(client) = &self.client {
            client.request_git_action(GitActionReq {
                workspace_root: self.workspace_root_str(),
                action: action.to_string(),
                paths,
                arg,
            });
        }
    }

    fn trigger_lsp_query(&mut self, kind: &str, query: String) {
        if self.no_project {
            self.status_notice = self
                .tr(
                    "无项目状态下不可用，请先打开或新建项目。",
                    "Unavailable without a project. Open or create one first.",
                )
                .into();
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        let (lang, file_path, line, col_utf16) = if let Some(tab) = self.active_tab_ref() {
            let lang = Self::lsp_language_for_path(&tab.path).unwrap_or("rust");
            let pos = tab.caret_pos();
            (
                lang.to_string(),
                tab.path.to_string_lossy().into_owned(),
                pos.line,
                pos.column_utf16,
            )
        } else {
            ("rust".to_string(), String::new(), 0, 0)
        };
        client.request_lsp_ensure(self.workspace_root_str(), lang.clone());
        client.request_lsp_query(LspQueryReq {
            workspace_root: self.workspace_root_str(),
            language: lang,
            kind: kind.to_string(),
            file_path,
            line,
            col_utf16,
            query,
        });
    }

    fn trigger_config_inspect(&self, set_trust: Option<(bool, bool, bool)>) {
        if set_trust.is_some() && !self.whole_workspace() {
            return;
        }
        if let Some(client) = &self.client {
            let (set, trusted, bs, pm) = match set_trust {
                Some((t, b, p)) => (true, t, b, p),
                None => (false, false, false, false),
            };
            client.request_config_inspect(ConfigInspectReq {
                workspace_root: self.workspace_root_str(),
                set_trust: set,
                trusted,
                allow_build_scripts: bs,
                allow_proc_macros: pm,
            });
        }
    }

    fn trigger_pty_open_or_reattach(&self, session_id: u64) {
        if self.no_project {
            return;
        }
        if !self.whole_workspace() && session_id == 0 {
            if let Some(client) = &self.client {
                client.pty_list(self.workspace_root_str());
            }
            return;
        }
        if self.snapshot.connected
            && !self.snapshot.sftp_only
            && let Some(client) = &self.client
        {
            let (cols, rows) = self.terminal.grids[0].dimensions();
            client.pty_open(PtyOpenReq {
                session_id,
                workspace_root: self.workspace_root_str(),
                cols: cols.into(),
                rows: rows.into(),
                shell: String::new(),
            });
        }
    }

    fn trigger_remote_fs_list(&self, rel_path: String) {
        let Some(client) = &self.client else { return };
        if self.remote_sftp_mode {
            let Some(tgt) = self.remote.clone() else {
                return;
            };
            let dir = if rel_path.trim().is_empty() {
                tgt.remote_workspace.clone()
            } else {
                rel_path
            };
            client.request_sftp_list(tgt, dir);
        } else {
            client.request_fs_list(FsListReq {
                workspace_root: self.workspace_root_str(),
                rel_path,
                show_hidden: false,
            });
        }
    }

    fn trigger_port_forward_list(&self) {
        if self.no_project {
            return;
        }
        if let Some(client) = &self.client {
            client.request_port_forward(PortForwardReq {
                action: "list".to_string(),
                direction: String::new(),
                bind_host: String::new(),
                bind_port: 0,
                target_host: String::new(),
                target_port: 0,
                id: String::new(),
            });
        }
    }

    fn dirty_tab_paths(&self) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| t.doc.is_dirty())
            .map(|t| t.path.to_string_lossy().into_owned())
            .collect()
    }

    fn trigger_agent_refresh(&self) {
        if let Some(client) = &self.client {
            let root = self.workspace_root_str();
            client.request_agent_status(root.clone());
            client.request_agent_audit_verify(root.clone());
            client.request_agent_provenance(AgentProvenanceReq {
                workspace_root: root.clone(),
                task_id: String::new(),
            });
            client.request_agent_session_list(root.clone());
            if self.mcp_servers.is_empty() && self.snapshot.connected && !self.snapshot.sftp_only {
                client.request_agent_mcp_list(root);
            }
        }
    }

    fn start_new_session(&mut self) {
        self.turn = turn::Turn::default();
        self.dialog = None;
        self.settings_open = false;
        self.launcher_open = false;
        self.global_search_open = false;
        self.command_palette_open = false;
        self.session_generation += 1;
        self.center_mode = CenterMode::Agent;
        self.agent_active_session_id.clear();
        self.agent_active_task_id.clear();
        self.session_patch_ids.clear();
        self.turn_files.clear();
        self.unchecked_hunks.clear();
        self.context_tokens = 0;
        self.expanded_steps.clear();
        self.expanded_explore_groups.clear();
        self.expanded_modified_files.clear();
        self.agent_plan_collapsed = None;
        self.streaming_early_tools_expanded = false;
        self.streaming_activity_collapsed = false;
        self.timeline_visible_limit = 16;
        self.selected_subagent_id = None;
        self.overlay_open = false;
        self.mobile_panel = false;
        self.agent_timeline.clear();
        self.agent_streaming_text.clear();
        self.agent_streaming_reasoning.clear();
        self.agent_pending_tool_cards.clear();
        self.agent_active_subagents.clear();
        self.agent_plan.clear();
        self.agent_active_tool_label.clear();
        self.agent_active_tool_output.clear();
        self.agent_actual_provider.clear();
        self.agent_actual_model.clear();
        self.agent_actual_source_layer.clear();
        self.agent_turn_input_tokens = 0;
        self.agent_turn_output_tokens = 0;
        self.agent_current_step = 0;
        self.agent_active_context_tokens = 0;
        self.agent_context_window_tokens = 0;
        self.agent_estimated_cost_usd = 0.0;
        self.agent_last_warnings.clear();
        self.agent_prompt_input = TextEdit::new("");
        self.agent_attached_images.clear();
        self.agent_queued_prompts.clear();
        self.agent_pending_question = None;
        self.agent_running = false;
        self.status_notice = "已开启新会话".to_string();
    }

    pub fn set_exec_mode(&mut self, mode: &str) {
        match mode.trim().to_ascii_lowercase().as_str() {
            "plan" => {
                self.agent_exec_mode = "plan".to_string();
                self.status_notice = "已切换为规划模式（只读调研并输出方案）".to_string();
            }
            "full" | "turbo" => {
                self.agent_exec_mode = "full".to_string();
                self.status_notice =
                    "已切换为完全放行：命令与改动自动放行，仅保留快照与灾难性硬拒绝".to_string();
            }
            "execute" | "exec" | "auto" => {
                self.agent_exec_mode = "execute".to_string();
                self.status_notice =
                    "已切换为自动判断：常规操作自动放行，高风险或越界命令暂停确认".to_string();
            }
            _ => {
                self.agent_exec_mode = "advisor".to_string();
                self.status_notice = "已切换为询问审核：文件写入与敏感命令前先询问确认".to_string();
            }
        }
    }

    pub fn approve_plan_and_run(&mut self, target_mode: &str) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        self.set_exec_mode(target_mode);
        if self.agent_running
            || !self.snapshot.connected
            || self.snapshot.sftp_only
            || self.client.is_none()
        {
            return;
        }
        let prompt = "请按已确认的方案开始执行，并在完成后运行针对性验证。".to_string();
        let attached = std::mem::take(&mut self.agent_attached_images);
        let (image_paths, inline_images, labels) = split_attached_images(attached);
        self.submit_agent_prompt_with_images(prompt, image_paths, inline_images, labels);
    }

    pub fn set_reasoning_effort(&mut self, value: &str) {
        let normalized = match value.trim().to_ascii_lowercase().as_str() {
            "low" => "low",
            "medium" | "med" => "medium",
            "high" => "high",
            _ => "auto",
        };
        self.selected_reasoning_effort = normalized.to_string();
        self.status_notice = format!("已切换推理等级：{}", effort_label(normalized));
    }

    pub fn cycle_reasoning_effort(&mut self) {
        let next = match self.selected_reasoning_effort.as_str() {
            "auto" => "low",
            "low" => "medium",
            "medium" => "high",
            _ => "auto",
        };
        self.set_reasoning_effort(next);
    }

    fn editor_text_focused(&self) -> bool {
        self.connection_editor
            .as_ref()
            .is_some_and(|ed| ed.name.focused || ed.base_url.focused || ed.api_key.focused)
    }

    fn blur_connection_editor(&mut self) {
        if let Some(ed) = self.connection_editor.as_mut() {
            ed.name.focused = false;
            ed.base_url.focused = false;
            ed.api_key.focused = false;
        }
    }

    fn toggle_exec_mode(&mut self) {
        if self.agent_exec_mode == "execute" {
            self.set_exec_mode("advisor");
        } else {
            self.set_exec_mode("execute");
        }
    }

    pub(super) fn is_auto_model(&self) -> bool {
        self.selected_connection_id.trim().is_empty()
            || self.selected_connection_id == "auto"
            || self.selected_model.trim().is_empty()
            || self.selected_model == "auto"
    }

    pub(super) fn has_connections(&self) -> bool {
        !self.agent_connections.is_empty()
    }

    pub(super) fn connection_by_id(&self, id: &str) -> Option<&AgentProviderConnectionProto> {
        self.agent_connections.iter().find(|c| c.id == id)
    }

    fn preset_for_kind(&self, kind: &str) -> Option<&AgentProviderPresetProto> {
        self.agent_presets.iter().find(|p| p.id == kind)
    }

    /// 只从连接和实时/回退目录合成模型，不再把预设模板当成已配置供应商。
    pub(super) fn catalog_models(&self) -> Vec<AgentAvailableModelProto> {
        if !self.agent_available_models.is_empty() {
            return self.agent_available_models.clone();
        }
        let mut out = Vec::new();
        for conn in &self.agent_connections {
            let effective = if conn.base_url.trim().is_empty() {
                conn.default_base_url.as_str()
            } else {
                conn.base_url.as_str()
            };
            let effective_norm = model_settings::normalized_url(effective);
            let differs_from_default = !effective_norm.is_empty()
                && effective_norm != model_settings::normalized_url(&conn.default_base_url);
            let include = conn.has_credential || conn.is_local || differs_from_default;
            if !include {
                continue;
            }
            let preset = self.preset_for_kind(&conn.kind);
            let ids: Vec<String> = if !conn.fetched_models.is_empty() {
                conn.fetched_models.clone()
            } else if let Some(pr) = preset {
                if !pr.suggested_models.is_empty() {
                    pr.suggested_models.clone()
                } else if !pr.default_model.trim().is_empty() {
                    vec![pr.default_model.clone()]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            for id in ids {
                let lower = id.to_ascii_lowercase();
                let vision = lower.contains("flash")
                    || lower.contains("vision")
                    || lower.contains("gpt-4o")
                    || lower.contains("gpt-4.1")
                    || lower.contains("claude-3")
                    || lower.contains("claude-4")
                    || lower.contains("sonnet")
                    || lower.contains("opus");
                let reasoning = lower.contains("reasoner")
                    || lower.contains("r1")
                    || lower.starts_with("o1")
                    || lower.starts_with("o3")
                    || lower.starts_with("o4")
                    || lower.contains("opus-4")
                    || lower.contains("sonnet-4")
                    || lower.contains("qwq")
                    || lower.contains("thinking");
                let supports_effort = model_supports_reasoning_effort(&conn.kind, &id);
                out.push(AgentAvailableModelProto {
                    provider: conn.id.clone(),
                    provider_name: conn.display_name.clone(),
                    provider_kind: conn.kind.clone(),
                    supports_reasoning_effort: supports_effort,
                    id: id.clone(),
                    display_name: id.clone(),
                    supports_vision: vision,
                    supports_reasoning: reasoning,
                    context_window: 128_000,
                    source: if conn.models_fetched_live {
                        "live".to_string()
                    } else {
                        "preset".to_string()
                    },
                });
            }
        }
        out
    }

    fn request_model_overrides(&self) -> (String, String) {
        if self.is_auto_model() {
            ("auto".to_string(), "auto".to_string())
        } else {
            (
                self.selected_connection_id.clone(),
                self.selected_model.clone(),
            )
        }
    }

    pub(super) fn session_model_button_label(&self) -> String {
        if self.agent_connections.is_empty() {
            return self.tr("配置模型", "Configure model").to_string();
        }
        let effort = effort_label(&self.selected_reasoning_effort);
        if self.is_auto_model() {
            return format!("{} · {effort}", self.tr("自动选型", "Auto"));
        }
        let supports = self
            .catalog_models()
            .into_iter()
            .find(|m| m.provider == self.selected_connection_id && m.id == self.selected_model)
            .map(|m| m.supports_reasoning_effort)
            .unwrap_or_else(|| {
                let kind = self
                    .connection_by_id(&self.selected_connection_id)
                    .map(|c| c.kind.as_str())
                    .unwrap_or("");
                model_supports_reasoning_effort(kind, &self.selected_model)
            });
        if supports {
            format!("{} · {effort}", self.selected_model)
        } else {
            format!("{} · {}", self.selected_model, self.tr("默认", "Default"))
        }
    }

    fn select_active_model(&mut self, connection_id: &str, model: &str) {
        self.agent_actual_provider.clear();
        self.agent_actual_model.clear();
        if connection_id == "auto" || model == "auto" {
            self.selected_connection_id = "auto".to_string();
            self.selected_model = "auto".to_string();
            self.status_notice = "已切换为自动选型模式".to_string();
        } else if self.connection_by_id(connection_id).is_some() {
            self.selected_connection_id = connection_id.to_string();
            self.selected_model = model.to_string();
            self.status_notice = format!("已切换模型为 {} / {model}", connection_id);
        } else {
            self.selected_connection_id = "auto".to_string();
            self.selected_model = "auto".to_string();
            self.status_notice = "原连接已不存在，已回退自动选型".to_string();
        }
    }

    pub(super) fn begin_new_connection(&mut self) {
        self.provider_check.reset();
        let kind = self
            .agent_presets
            .first()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| "openai".to_string());
        self.connection_editor = Some(ConnectionEditor {
            connection_id: None,
            kind,
            kind_locked: false,
            name: TextEdit::new(""),
            base_url: TextEdit::new(""),
            api_key: TextEdit::new("").secure(),
            clear_key_confirm: false,
            delete_confirm: false,
            error: String::new(),
        });
    }

    pub(super) fn begin_edit_connection(&mut self, id: &str) {
        let Some(conn) = self.connection_by_id(id).cloned() else {
            return;
        };
        self.provider_check.reset();
        self.connection_editor = Some(ConnectionEditor {
            connection_id: Some(conn.id.clone()),
            kind: conn.kind.clone(),
            kind_locked: true,
            name: TextEdit::new(&conn.display_name),
            base_url: TextEdit::new(&conn.base_url),
            api_key: TextEdit::new("").secure(),
            clear_key_confirm: false,
            delete_confirm: false,
            error: String::new(),
        });
    }

    fn send_provider_config(&mut self, req: AgentProviderConfigReq, action: ConfigAction) -> bool {
        let Some(client) = &self.client else {
            return false;
        };
        self.pending_config_action = Some(action);
        client.request_agent_provider_config(req);
        true
    }

    fn base_config_req(&self, workspace_root: String) -> AgentProviderConfigReq {
        AgentProviderConfigReq {
            workspace_root,
            save: false,
            default_provider: String::new(),
            default_model: String::new(),
            base_url: String::new(),
            egress_mode: String::new(),
            api_key: String::new(),
            save_roles: false,
            role_updates: Vec::new(),
            ignore_same_model_review_warning: self.agent_ignore_same_model_warning,
            require_verification_before_finish: self.agent_require_verification_before_finish,
            enable_project_hooks: self.agent_enable_project_hooks,
            reasoning_effort: String::new(),
            save_provider_only: false,
            clear_api_key: false,
            refresh_models: false,
            connection_save: false,
            connection_delete: false,
            connection_id: String::new(),
            connection_kind: String::new(),
            connection_display_name: String::new(),
            max_budget_cents: self.agent_max_budget_cents,
            web_search_provider: self.agent_web_search_provider.clone(),
        }
    }

    pub(super) fn save_connection_from_editor(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if !self.agent_config_error.is_empty() {
            if let Some(ed) = self.connection_editor.as_mut() {
                ed.error = self.agent_config_error.clone();
            }
            return;
        }
        let Some((id, kind, name, base_url, api_key)) = self.connection_editor.as_ref().map(|ed| {
            (
                ed.connection_id.clone().unwrap_or_default(),
                ed.kind.trim().to_string(),
                ed.name.text.trim().to_string(),
                ed.base_url.text.trim().to_string(),
                ed.api_key.text.trim().to_string(),
            )
        }) else {
            return;
        };
        let mut req = self.base_config_req(self.workspace_root_str());
        req.connection_save = true;
        req.connection_id = id;
        req.connection_kind = kind;
        req.connection_display_name = name;
        req.base_url = base_url;
        req.api_key = api_key;
        let ok = self.send_provider_config(req, ConfigAction::SaveConnection);
        if !ok && let Some(ed) = self.connection_editor.as_mut() {
            ed.error = "服务端已断开，请重新连接".to_string();
        }
    }
    pub(super) fn clear_connection_key(&mut self, id: &str) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if !self.agent_config_error.is_empty() {
            return;
        }
        let mut req = self.base_config_req(self.workspace_root_str());
        req.connection_id = id.to_string();
        req.clear_api_key = true;
        req.refresh_models = true;
        self.send_provider_config(req, ConfigAction::ClearKey);
    }

    pub(super) fn delete_connection(&mut self, id: &str) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        let mut req = self.base_config_req(self.workspace_root_str());
        req.connection_delete = true;
        req.connection_id = id.to_string();
        req.refresh_models = true;
        self.send_provider_config(req, ConfigAction::DeleteConnection);
    }

    pub(super) fn save_model_roles(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if !self.agent_config_error.is_empty() {
            return;
        }
        let mut updates = Vec::with_capacity(self.agent_roles.len());
        for role in &self.agent_roles {
            let binding = self
                .agent_role_binding_inputs
                .get(&role.name)
                .map(|t| t.text.trim().to_string())
                .unwrap_or_else(|| role.configured_binding.clone());
            let fb_raw = self
                .agent_role_fallback_inputs
                .get(&role.name)
                .map(|t| t.text.as_str())
                .unwrap_or("");
            let fallbacks: Vec<String> = fb_raw
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            updates.push(AgentRoleBindingUpdateProto {
                role: role.name.clone(),
                binding,
                fallbacks,
            });
        }
        let mut req = self.base_config_req(self.workspace_root_str());
        req.save_roles = true;
        req.role_updates = updates;
        req.egress_mode = self.agent_egress_mode.clone();
        self.send_provider_config(req, ConfigAction::SaveRoles);
    }

    pub(super) fn request_models_refresh(&mut self) {
        let mut req = self.base_config_req(self.workspace_root_str());
        req.refresh_models = true;
        if self.send_provider_config(req, ConfigAction::RefreshModels) {
            self.status_notice = "正在刷新所有已配置供应商的可用模型列表…".to_string();
        }
    }

    fn trigger_agent_models_refresh(&mut self) {
        self.request_models_refresh();
    }

    fn trigger_agent_provider_config_ex(&mut self, _save: bool, refresh_models: bool) {
        let mut req = self.base_config_req(self.workspace_root_str());
        req.refresh_models = refresh_models;
        if self.client.is_some() {
            self.pending_config_action = Some(ConfigAction::RefreshModels);
            if let Some(client) = &self.client {
                client.request_agent_provider_config(req);
            }
        }
    }

    fn open_settings(&mut self, section: SettingsSection) {
        self.settings_section = match section {
            SettingsSection::Providers => SettingsSection::Models,
            other => other,
        };
        if section == SettingsSection::Plugins {
            self.list_management();
            self.refresh_plugin_edits();
        }
        self.settings_open = true;
        self.launcher_open = false;
        self.global_search_open = false;
        self.overlay_open = false;
        self.command_palette_open = false;
        self.close_picker(None);
        self.trigger_agent_provider_config_ex(false, true);
        self.trigger_config_inspect(None);
        self.trigger_agent_mcp_list();
    }
    fn trigger_agent_mcp_list(&self) {
        if let Some(client) = &self.client {
            client.request_agent_mcp_list(self.workspace_root_str());
        }
    }

    fn trigger_agent_mcp_upsert(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        let name = self.mcp_draft_name.text.trim().to_string();
        let transport = if self.mcp_draft_transport == "http" {
            "http".to_string()
        } else {
            "stdio".to_string()
        };
        let command = self.mcp_draft_command.text.trim().to_string();
        let url = self.mcp_draft_url.text.trim().to_string();
        if name.is_empty() {
            self.status_notice = "请填写服务名称".to_string();
            return;
        }
        if transport == "http" {
            if url.is_empty() {
                self.status_notice = "请填写远程服务地址".to_string();
                return;
            }
        } else if command.is_empty() {
            self.status_notice = "请填写启动命令".to_string();
            return;
        }
        let args = self
            .mcp_draft_args
            .text
            .split_whitespace()
            .map(ToOwned::to_owned)
            .collect();
        let capabilities = self
            .mcp_draft_capabilities
            .text
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(client) = &self.client {
            client.request_agent_mcp_upsert(AgentMcpUpsertReq {
                workspace_root: self.workspace_root_str(),
                name,
                scope: self.mcp_draft_scope.clone(),
                transport: transport.clone(),
                command,
                args,
                env_pairs: Vec::new(),
                url,
                header_pairs: Vec::new(),
                capabilities,
                allow_network: transport == "http",
                enabled: true,
                timeout_ms: 15_000,
            });
        }
    }

    fn toggle_drawer_width(&mut self) {
        self.drawer_wide = !self.drawer_wide;
        self.drawer_manual = false;
        self.overlay_open = false;
    }

    fn select_session(&mut self, session_id: String) {
        self.overlay_open = false;
        self.mobile_panel = false;
        self.leave_settings();
        if self.agent_active_session_id == session_id {
            return;
        }
        self.start_new_session();
        if let Some(client) = &self.client {
            self.status_notice = self.tr("正在打开会话…", "Loading session…").into();
            client.request_agent_session_get(
                self.session_generation,
                self.workspace_root_str(),
                session_id,
            );
        }
    }

    fn delete_session(&mut self, session_id: String) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if self.agent_active_session_id == session_id {
            self.start_new_session();
        }
        if let Some(client) = &self.client {
            client.request_agent_session_delete(self.workspace_root_str(), session_id);
        }
    }

    fn toggle_tool_card(&mut self, entry_idx: usize, card_idx: usize) {
        if let Some(entry) = self.agent_timeline.get_mut(entry_idx)
            && let Some(card) = entry.tool_cards.get_mut(card_idx)
        {
            card.expanded = !card.expanded;
        }
    }

    fn toggle_pending_tool_card(&mut self, card_idx: usize) {
        if let Some(card) = self.agent_pending_tool_cards.get_mut(card_idx) {
            card.expanded = !card.expanded;
        }
    }

    pub fn trigger_cancel_specific_task(&mut self, task_id: String) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if task_id.is_empty() {
            return;
        }
        if let Some(client) = &self.client {
            client.request_agent_cancel(AgentCancelReq {
                workspace_root: self.workspace_root_str(),
                task_id: task_id.clone(),
                pause_after_step: false,
            });
        }
        if self.agent_active_task_id == task_id {
            self.turn.stop_requested = true;
        }
        self.status_notice = "已请求停止该并行任务…".to_string();
    }

    pub fn start_parallel_task(&mut self) {
        self.start_new_session();
        self.status_notice = "已新建空白会话，可立即并行启动新任务".to_string();
    }

    fn trigger_agent_cancel(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if !self.agent_running {
            return;
        }
        if self.agent_active_task_id.is_empty() {
            self.turn.stop_requested = true;
            self.status_notice = "已请求停止，正在等待任务编号".into();
            return;
        }
        if let Some(client) = &self.client {
            client.request_agent_cancel(AgentCancelReq {
                workspace_root: self.workspace_root_str(),
                task_id: self.agent_active_task_id.clone(),
                pause_after_step: false,
            });
        }
        self.status_notice = "正在中止当前任务…".to_string();
    }

    pub fn trigger_agent_pause(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if !self.agent_running {
            return;
        }
        if self.agent_active_task_id.is_empty() {
            self.status_notice = "正在等待任务编号，稍后可暂停".into();
            return;
        }
        if let Some(client) = &self.client {
            client.request_agent_cancel(AgentCancelReq {
                workspace_root: self.workspace_root_str(),
                task_id: self.agent_active_task_id.clone(),
                pause_after_step: true,
            });
        }
        self.status_notice = "已请求安全暂停，当前步骤完成后停下…".to_string();
    }

    fn trigger_session_search(&mut self) {
        let q = self.session_search_input.text.trim().to_string();
        if q.is_empty() {
            self.session_search_hits.clear();
            return;
        }
        if let Some(client) = &self.client {
            client.request_agent_session_search(self.workspace_root_str(), q);
        }
    }

    fn trigger_session_compact(&mut self, focus_hint: &str) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if self.agent_active_session_id.trim().is_empty() {
            self.status_notice = "请先开始或选中一个会话再压缩上下文".to_string();
            return;
        }
        if let Some(client) = &self.client {
            client.request_agent_session_compact(
                self.workspace_root_str(),
                self.agent_active_session_id.clone(),
                focus_hint.trim().to_string(),
            );
        }
        self.status_notice = "正在结构化压缩历史对话…".to_string();
    }

    fn trigger_session_branch(&mut self, target_message_index: usize, action: &str) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if self.agent_active_session_id.trim().is_empty() {
            return;
        }
        if let Some(client) = &self.client {
            client.request_agent_session_branch(AgentSessionBranchReq {
                workspace_root: self.workspace_root_str(),
                session_id: self.agent_active_session_id.clone(),
                target_message_index: target_message_index as u32,
                action: action.to_string(),
                is_trusted_input: true,
                dirty_files: self.dirty_tab_paths(),
            });
        }
    }

    fn apply_loaded_session_json(&mut self, session_json: &str) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(session_json) else {
            return;
        };
        let new_sid = val["session_id"].as_str().unwrap_or_default().to_string();
        let same_session = !new_sid.is_empty() && new_sid == self.agent_active_session_id;
        self.agent_active_session_id = new_sid;
        self.agent_active_task_id.clear();
        self.agent_current_step = 0;
        self.agent_active_context_tokens = 0;
        self.agent_context_window_tokens = 0;
        self.agent_estimated_cost_usd = val["estimated_cost_usd"].as_f64().unwrap_or(0.0);
        self.expanded_steps.clear();
        self.expanded_explore_groups.clear();
        self.expanded_modified_files.clear();
        self.agent_plan_collapsed = None;
        self.streaming_early_tools_expanded = false;
        self.streaming_activity_collapsed = false;
        if !same_session {
            self.timeline_visible_limit = 16;
            self.selected_subagent_id = None;
        }
        self.unchecked_hunks.clear();
        self.session_patch_ids = val["patch_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
        self.context_tokens = val["total_input_tokens"]
            .as_u64()
            .unwrap_or_default()
            .saturating_add(val["total_output_tokens"].as_u64().unwrap_or_default());
        if let Some(m) = val["mode"].as_str() {
            self.agent_exec_mode = m.to_string();
        }
        let saved_conn = val["selected_provider"].as_str().unwrap_or("");
        let saved_model = val["selected_model"].as_str().unwrap_or("");
        let saved_effort = val["reasoning_effort"].as_str().unwrap_or("auto");
        self.selected_reasoning_effort = match saved_effort.trim().to_ascii_lowercase().as_str() {
            "low" => "low",
            "medium" | "med" => "medium",
            "high" => "high",
            _ => "auto",
        }
        .to_string();
        self.provider_check.reset();
        let has_new_selection = !saved_conn.trim().is_empty() || !saved_model.trim().is_empty();
        let (candidate_conn, candidate_model) = if has_new_selection {
            (
                saved_conn.trim().to_string(),
                saved_model.trim().to_string(),
            )
        } else {
            (
                val["provider"].as_str().unwrap_or("").trim().to_string(),
                val["model"].as_str().unwrap_or("").trim().to_string(),
            )
        };
        if candidate_conn.is_empty()
            || candidate_conn == "auto"
            || candidate_model.is_empty()
            || candidate_model == "auto"
        {
            self.selected_connection_id = "auto".to_string();
            self.selected_model = "auto".to_string();
        } else if self.connection_by_id(&candidate_conn).is_some() && !candidate_model.is_empty() {
            self.selected_connection_id = candidate_conn;
            self.selected_model = candidate_model;
        } else {
            self.selected_connection_id = "auto".to_string();
            self.selected_model = "auto".to_string();
            self.status_notice = "原会话选择的连接已不存在，已回退自动选型".to_string();
        }
        let mut cp_map: HashMap<usize, Option<String>> = HashMap::new();
        self.turn_files.clear();
        if let Some(cps) = val["turn_checkpoints"].as_array() {
            for cp in cps {
                if let Some(msg_idx) = cp["message_index"].as_u64() {
                    let snap = cp["pre_edit_snapshot_id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let files = cp["written_files"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| p.as_str().map(str::to_owned))
                        .collect();
                    self.turn_files.insert(msg_idx as usize, files);
                    cp_map.insert(msg_idx as usize, snap);
                }
            }
        }

        let compaction_info = val.get("compaction").and_then(|c| {
            let anchor = c.get("anchor_message_index")?.as_u64()? as usize;
            let summary = c.get("summary")?.as_str().unwrap_or("").trim().to_string();
            let mode = c.get("mode")?.as_str().unwrap_or("llm").to_string();
            (!summary.is_empty()).then_some((anchor, mode, summary))
        });

        let mut rebuilt = Vec::new();
        let mut compaction_inserted = false;
        let mut pending_cards: Vec<AgentToolCard> = Vec::new();
        let mut records: HashMap<&str, std::collections::VecDeque<&serde_json::Value>> =
            HashMap::new();
        for record in val["tool_records"].as_array().into_iter().flatten() {
            if let Some(id) = record["call_id"].as_str() {
                records.entry(id).or_default().push_back(record);
            }
        }
        // 停止或失败时可能没有模型的最后一句话，保留这一轮已经返回的工具记录。
        let flush_tools = |cards: &mut Vec<AgentToolCard>,
                           entries: &mut Vec<AgentTimelineEntry>| {
            if !cards.is_empty() {
                if let Some(last) = entries
                    .last_mut()
                    .filter(|e| e.role_tag != "user" && e.role_tag != "system")
                {
                    last.tool_cards.append(cards);
                } else {
                    entries.push(AgentTimelineEntry {
                        role_tag: self.agent_role.clone(),
                        body: self.tr("本轮工具记录", "Tool results").into(),
                        reasoning: String::new(),
                        meta: self.agent_exec_mode.clone(),
                        tool_cards: std::mem::take(cards),
                        message_index: None,
                        checkpoint_snapshot_id: None,
                        ..Default::default()
                    });
                }
            }
        };
        if let Some(msgs) = val["messages"].as_array() {
            for (raw_idx, m) in msgs.iter().enumerate() {
                if !compaction_inserted
                    && let Some((anchor, ref c_mode, ref c_summary)) = compaction_info
                    && raw_idx >= anchor
                    && anchor > 1
                {
                    compaction_inserted = true;
                    rebuilt.push(AgentTimelineEntry {
                        role_tag: "system".to_string(),
                        body: format!("**已结构化压缩早先对话**（方式：{c_mode}）\n\n{c_summary}"),
                        reasoning: String::new(),
                        meta: "历史压缩摘要（磁盘保留完整原文）".to_string(),
                        tool_cards: Vec::new(),
                        message_index: None,
                        checkpoint_snapshot_id: None,
                        ..Default::default()
                    });
                }
                let role = m["role"].as_str().unwrap_or("");
                if role == "system" {
                    continue;
                }
                let mut text_parts = Vec::new();
                let mut reason_parts = Vec::new();
                if let Some(blocks) = m["content"].as_array() {
                    for b in blocks {
                        match b["type"].as_str().unwrap_or("") {
                            "text" => {
                                if let Some(t) = b["text"].as_str()
                                    && !t.is_empty()
                                {
                                    text_parts.push(t.to_string());
                                }
                            }
                            "reasoning" => {
                                if let Some(t) = b["text"].as_str()
                                    && !t.is_empty()
                                {
                                    reason_parts.push(t.to_string());
                                }
                            }
                            "tool_result" => {
                                let content = b["content"].as_str().unwrap_or_default();
                                let err_tag = if b["is_error"].as_bool().unwrap_or(false) {
                                    " [err]"
                                } else {
                                    ""
                                };
                                let record = b["tool_call_id"]
                                    .as_str()
                                    .and_then(|id| records.get_mut(id))
                                    .and_then(|queue| queue.pop_front())
                                    .unwrap_or(&serde_json::Value::Null);
                                pending_cards.push(AgentToolCard::from_record(
                                    record,
                                    &format!("工具输出{err_tag}"),
                                    content,
                                ));
                            }
                            _ => {}
                        }
                    }
                }
                if role == "user" && !text_parts.is_empty() {
                    flush_tools(&mut pending_cards, &mut rebuilt);
                    let display_user = strip_ide_live_context_display(&text_parts.join("\n"));
                    rebuilt.push(AgentTimelineEntry {
                        role_tag: "user".to_string(),
                        body: display_user,
                        reasoning: String::new(),
                        meta: format!("{}/{}", self.selected_connection_id, self.selected_model),
                        tool_cards: Vec::new(),
                        message_index: (cp_map.is_empty() || cp_map.contains_key(&raw_idx))
                            .then_some(raw_idx),
                        checkpoint_snapshot_id: cp_map.get(&raw_idx).cloned().flatten(),
                        ..Default::default()
                    });
                } else if role == "assistant"
                    && (!text_parts.is_empty()
                        || !reason_parts.is_empty()
                        || !pending_cards.is_empty())
                {
                    let mut cards = std::mem::take(&mut pending_cards);
                    let body_chunk = text_parts.join("\n");
                    let reason_chunk = reason_parts.join("\n");
                    if let Some(last) = rebuilt
                        .last_mut()
                        .filter(|e| e.role_tag != "user" && e.role_tag != "system")
                    {
                        last.tool_cards.append(&mut cards);
                        if !reason_chunk.is_empty() {
                            if !last.reasoning.is_empty() {
                                last.reasoning.push_str("\n\n");
                            }
                            last.reasoning.push_str(&reason_chunk);
                        }
                        if !body_chunk.is_empty() {
                            if !last.body.is_empty() {
                                last.body.push_str("\n\n");
                            }
                            last.body.push_str(&body_chunk);
                        }
                    } else {
                        rebuilt.push(AgentTimelineEntry {
                            role_tag: self.agent_role.clone(),
                            body: body_chunk,
                            reasoning: reason_chunk,
                            meta: format!(
                                "{} · {}/{}",
                                self.agent_exec_mode,
                                self.selected_connection_id,
                                self.selected_model
                            ),
                            tool_cards: cards,
                            message_index: None,
                            checkpoint_snapshot_id: None,
                            ..Default::default()
                        });
                    }
                }
            }
        }
        flush_tools(&mut pending_cards, &mut rebuilt);
        // 仅对初始可见窗口内的最后 N 条预解析 Markdown，更早历史按需懒解析，消除切会话卡顿。
        let parse_from = rebuilt
            .len()
            .saturating_sub(self.timeline_visible_limit.max(1));
        for entry in rebuilt.iter_mut().skip(parse_from) {
            if entry.role_tag != "user" && !entry.body.is_empty() {
                entry.parsed_md = Some(Arc::new(parse_markdown(&entry.body)));
            }
        }
        self.agent_timeline = rebuilt;
        self.agent_plan = val["task_plan"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                Some(AgentPlanStep {
                    id: item["id"].as_str().unwrap_or_default().to_string(),
                    title: item["title"].as_str()?.to_string(),
                    status: item["status"].as_str().unwrap_or("pending").to_string(),
                    note: item["note"].as_str().unwrap_or_default().to_string(),
                })
            })
            .collect();
        self.agent_actual_provider = val["provider"].as_str().unwrap_or_default().to_string();
        self.agent_actual_model = val["model"].as_str().unwrap_or_default().to_string();
        self.agent_active_tool_label.clear();
        self.agent_active_tool_output.clear();
        self.agent_streaming_text.clear();
        self.agent_streaming_reasoning.clear();
        self.agent_pending_tool_cards.clear();
        if !same_session {
            self.agent_active_subagents.clear();
        }
        if let Some(active) = self
            .active_tasks
            .iter()
            .find(|t| t.session_id == self.agent_active_session_id)
            .cloned()
        {
            self.agent_running = true;
            self.agent_active_task_id = active.task_id;
            self.agent_current_step = active.current_step;
            self.agent_active_tool_label = active.active_tool;
        } else if val["status"].as_str() == Some("interrupted") && !self.agent_running {
            let reason = val["error"].as_str().unwrap_or_default();
            self.turn.finish("interrupted", reason);
        }
    }

    fn try_handle_slash_command(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if !trimmed.starts_with('/') {
            return false;
        }
        let mut parts = trimmed.split_whitespace();
        let cmd = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("").trim();

        match cmd {
            "/clear" | "/new" => {
                self.start_new_session();
                self.status_notice = "已新建空白会话".to_string();
            }
            "/mode" => {
                if arg.eq_ignore_ascii_case("plan") {
                    self.set_exec_mode("plan");
                } else if arg.eq_ignore_ascii_case("advisor") || arg.eq_ignore_ascii_case("ask") {
                    self.set_exec_mode("advisor");
                } else if arg.eq_ignore_ascii_case("execute")
                    || arg.eq_ignore_ascii_case("exec")
                    || arg.eq_ignore_ascii_case("auto")
                {
                    self.set_exec_mode("execute");
                } else if arg.eq_ignore_ascii_case("full") || arg.eq_ignore_ascii_case("turbo") {
                    self.set_exec_mode("full");
                } else {
                    self.toggle_exec_mode();
                }
            }
            "/plan" => {
                let rest = trimmed.strip_prefix("/plan").unwrap_or("").trim();
                self.set_exec_mode("plan");
                if !rest.is_empty() {
                    if self.agent_running
                        || !self.snapshot.connected
                        || self.snapshot.sftp_only
                        || self.client.is_none()
                    {
                        self.agent_prompt_input = TextEdit::new(rest);
                        self.status_notice = self
                            .tr("当前无法发送，已保留草稿", "Unable to send. Draft saved.")
                            .into();
                    } else {
                        let attached = std::mem::take(&mut self.agent_attached_images);
                        let (image_paths, inline_images, labels) = split_attached_images(attached);
                        self.submit_agent_prompt_with_images(
                            rest.to_string(),
                            image_paths,
                            inline_images,
                            labels,
                        );
                    }
                }
            }
            "/effort" => {
                if arg.is_empty() {
                    self.cycle_reasoning_effort();
                } else {
                    self.set_reasoning_effort(arg);
                }
            }
            "/role" => {
                const ROLES: &[&str] =
                    &["implementer", "designer", "diagnoser", "fixer", "reviewer"];
                if ROLES.contains(&arg) || self.plugins.target("role", arg).is_some() {
                    self.select_agent_role(arg.to_string());
                    self.status_notice = format!("已切换 Agent 角色：{arg}");
                } else {
                    self.status_notice =
                        "可用角色：implementer / designer / diagnoser / fixer / reviewer"
                            .to_string();
                }
            }
            "/commit" => {
                if self.show_tab(DrawerTab::Git) {
                    self.trigger_git_draft();
                }
            }
            "/diff" => {
                if self.show_tab(DrawerTab::Review) {
                    self.status_notice = "已打开待审补丁与 Diff 视图".to_string();
                }
            }
            "/undo" => {
                if let Some(snapshot) = self
                    .agent_status
                    .as_ref()
                    .and_then(|st| st.snapshots.iter().max_by_key(|snap| snap.created_ms))
                {
                    self.dialog = Some(conversation::Dialog::Rollback(snapshot.id.clone()));
                    self.blur_text_inputs(None);
                } else {
                    self.status_notice = "当前暂无可回滚的外部快照".into();
                }
            }
            "/mcp" => {
                self.open_settings(SettingsSection::Extensions);
            }
            "/compact" => {
                let hint = trimmed.strip_prefix("/compact").unwrap_or("").trim();
                self.trigger_session_compact(hint);
            }
            "/memory" => {
                let has_mem = self
                    .agent_status
                    .as_ref()
                    .is_some_and(|st| !st.memory_summary.trim().is_empty());
                if has_mem {
                    self.blur_text_inputs(None);
                    self.dialog = Some(conversation::Dialog::Memory);
                } else {
                    self.status_notice = "当前项目和个人暂未保存长期记忆".to_string();
                }
            }
            "/help" => {
                self.blur_text_inputs(None);
                self.dialog = Some(conversation::Dialog::Help);
            }
            other => {
                if let Some(rest) = other.strip_prefix("/mcp:")
                    && rest.contains(':')
                {
                    if self.agent_running
                        || !self.snapshot.connected
                        || self.snapshot.sftp_only
                        || self.client.is_none()
                    {
                        self.agent_prompt_input = TextEdit::new(trimmed);
                        self.status_notice = self
                            .tr("当前无法发送，已保留草稿", "Unable to send. Draft saved.")
                            .into();
                    } else {
                        let attached = std::mem::take(&mut self.agent_attached_images);
                        let (image_paths, inline_images, labels) = split_attached_images(attached);
                        self.submit_agent_prompt_with_images(
                            trimmed.to_string(),
                            image_paths,
                            inline_images,
                            labels,
                        );
                    }
                    return true;
                }
                let target_name = other.trim_start_matches('/');
                let custom = self.agent_status.as_ref().and_then(|st| {
                    st.custom_commands
                        .iter()
                        .find(|c| c.name.eq_ignore_ascii_case(target_name))
                        .cloned()
                });
                if let Some(cc) = custom {
                    let rest = trimmed.strip_prefix(cmd).unwrap_or("").trim();
                    let rendered = render_custom_command_template(&cc.template, rest);
                    if self.agent_running
                        || !self.snapshot.connected
                        || self.snapshot.sftp_only
                        || self.client.is_none()
                    {
                        self.agent_prompt_input = TextEdit::new(trimmed);
                        self.status_notice = self
                            .tr("当前无法发送，已保留草稿", "Unable to send. Draft saved.")
                            .into();
                    } else {
                        let attached = std::mem::take(&mut self.agent_attached_images);
                        let (image_paths, inline_images, labels) = split_attached_images(attached);
                        self.submit_agent_prompt_with_images(
                            rendered,
                            image_paths,
                            inline_images,
                            labels,
                        );
                    }
                } else {
                    self.status_notice = format!("未知命令 `{other}`，输入 /help 查看可用命令");
                }
            }
        }
        true
    }

    fn trigger_agent_run(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        let prompt = self.agent_prompt_input.text.trim().to_string();
        if prompt.is_empty() {
            self.status_notice = "请先输入给 Agent 的指令".to_string();
            return;
        }
        let selection = self.plugin_selection(&prompt);
        if prompt.starts_with('/') && selection.command.is_none() {
            self.agent_prompt_input = TextEdit::new("");
            self.try_handle_slash_command(&prompt);
            return;
        }
        if self.agent_running
            || !self.snapshot.connected
            || self.snapshot.sftp_only
            || self.client.is_none()
            || (selection != plugins::Selection::default() && !self.snapshot.plugins)
        {
            self.status_notice = self
                .tr("当前无法发送，已保留草稿", "Unable to send. Draft saved.")
                .into();
            return;
        }
        self.agent_prompt_input = TextEdit::new("");
        let attached_images = std::mem::take(&mut self.agent_attached_images);
        let original =
            (selection != plugins::Selection::default()).then(|| attached_images.clone());
        let (image_paths, inline_images, labels) = split_attached_images(attached_images);
        self.submit_with_selection(
            prompt,
            image_paths,
            inline_images,
            labels,
            selection,
            original,
        );
    }

    pub fn submit_agent_prompt(&mut self, prompt: String, attached_images: Vec<String>) {
        let labels = attached_images.clone();
        self.submit_agent_prompt_with_images(prompt, attached_images, Vec::new(), labels);
    }

    fn build_session_turn_request(
        &self,
        prompt: String,
        active_file: String,
        image_paths: Vec<String>,
        inline_images: Vec<harnix_protocol::AgentInlineImageProto>,
    ) -> AgentSessionTurnReq {
        let (provider_override, model_override) = if self.is_auto_model() {
            (String::new(), String::new())
        } else {
            (
                self.selected_connection_id.clone(),
                self.selected_model.clone(),
            )
        };
        AgentSessionTurnReq {
            workspace_root: self.workspace_root_str(),
            session_id: self.agent_active_session_id.clone(),
            prompt,
            mode: self.agent_exec_mode.clone(),
            role: self.agent_role.clone(),
            active_file,
            provider_override,
            model_override,
            base_url_override: String::new(),
            api_key_override: String::new(),
            egress_mode_override: self.agent_egress_mode.clone(),
            dirty_files: self.dirty_tab_paths(),
            enable_package_proxy: true,
            proxy_offline_only: true,
            image_paths,
            inline_images,
            reasoning_effort: self.selected_reasoning_effort.clone(),
            ide_context: self.collect_ide_live_context(),
        }
    }

    /// 采集桌面 IDE 当前实时上下文（活动文件光标与选区、未保存脏缓冲片段、当前诊断与终端尾部输出），
    /// 自动附带到本轮用户请求中，免去手工复制报错与选中代码；无相关状态时返回空串不占 Token。
    pub(super) fn collect_ide_live_context(&self) -> String {
        if self.no_project || self.mode == AppMode::LiteSingleFile {
            return String::new();
        }
        let mut sections = Vec::new();
        let ws_root = self.workspace_root_str();
        let rel_of = |p: &Path| -> String {
            p.strip_prefix(&self.workspace_root)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| p.to_string_lossy().replace('\\', "/"))
        };

        // 1. 当前活动编辑器标签的光标位置、选区原文，以及未保存脏缓冲局部上下文
        if let Some(tab) = self.active_tab_ref() {
            let rel = tab
                .remote_rel_path
                .clone()
                .unwrap_or_else(|| rel_of(&tab.path));
            let pos = tab.caret_pos();
            let mut active_sec = format!(
                "当前编辑文件：`{rel}`（光标 L{}:{}，{}）",
                pos.line + 1,
                pos.column_utf16 + 1,
                if tab.doc.is_dirty() {
                    "有未保存修改"
                } else {
                    "与磁盘一致"
                }
            );
            if let Some(sel) = tab.cursors.selection() {
                let raw = tab.doc.slice_string(sel.start..sel.end);
                if !raw.trim().is_empty() {
                    let truncated = raw.chars().count() > 2_400;
                    let mut clipped: String = raw.chars().take(2_400).collect();
                    if truncated {
                        clipped.push_str("\n...[已按 2400 字符截断]");
                    }
                    let start_l = tab.doc.byte_to_pos(sel.start).line + 1;
                    let end_l = tab.doc.byte_to_pos(sel.end).line + 1;
                    active_sec.push_str(&format!(
                        "\n当前选中代码（L{start_l}-L{end_l}）：\n```\n{clipped}\n```"
                    ));
                }
            } else if tab.doc.is_dirty() {
                let center_line = pos.line as usize;
                let from_line = center_line.saturating_sub(15);
                let to_line = (center_line + 16).min(tab.doc.line_count());
                let mut excerpt = String::new();
                for ln in from_line..to_line {
                    let s_b = tab.doc.line_start_byte(ln);
                    let e_b = tab.doc.line_content_end_byte(ln);
                    excerpt.push_str(&format!(
                        "{:>4} | {}\n",
                        ln + 1,
                        tab.doc.slice_string(s_b..e_b)
                    ));
                    if excerpt.len() > 1_500 {
                        break;
                    }
                }
                if !excerpt.trim().is_empty() {
                    active_sec.push_str(&format!(
                        "\n未保存缓冲光标附近内容（尚未落盘）：\n```\n{excerpt}```"
                    ));
                }
            }
            sections.push(active_sec);
        }

        // 2. 其他未保存标签列表
        let dirty_rels: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.doc.is_dirty())
            .map(|t| t.remote_rel_path.clone().unwrap_or_else(|| rel_of(&t.path)))
            .collect();
        if !dirty_rels.is_empty() {
            sections.push(format!("未保存文件列表：{}", dirty_rels.join(", ")));
        }

        // 3. 当前工作区 LSP 错误与警告（最多 12 条）
        let ws_norm = ws_root.replace('\\', "/");
        let ws_prefix = ws_norm.trim_end_matches('/');
        let diag_lines: Vec<String> = self
            .lsp_diagnostics
            .iter()
            .filter(|d| {
                let sev = d.severity.trim().to_ascii_lowercase();
                matches!(sev.as_str(), "error" | "warning" | "warn" | "1" | "2")
            })
            .take(12)
            .map(|d| {
                let sev = d.severity.trim();
                let norm_path = d.file_path.replace('\\', "/");
                let path_str = norm_path
                    .strip_prefix(ws_prefix)
                    .unwrap_or(&norm_path)
                    .trim_start_matches('/')
                    .to_string();
                let msg: String = d.message.replace('\n', " ").chars().take(160).collect();
                format!("- {}:L{} [{sev}] {msg}", path_str, d.line + 1)
            })
            .collect();
        if !diag_lines.is_empty() {
            sections.push(format!("当前语言服务诊断：\n{}", diag_lines.join("\n")));
        }

        // 4. 交互式终端最近输出尾部（优先采集当前聚焦的分屏终端，最多 20 行 / 1.4 KiB）
        let active_pane = usize::from(self.selected_pane());
        let term_screen = self.terminal.grids[active_pane]
            .screen()
            .or_else(|| self.terminal.grids[0].screen());
        if let Some(screen) = term_screen {
            let contents = screen.contents();
            let non_empty: Vec<&str> = contents
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.trim().is_empty())
                .collect();
            if !non_empty.is_empty() {
                let tail_lines: Vec<&str> = non_empty
                    .iter()
                    .rev()
                    .take(20)
                    .copied()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let tail = tail_lines.join("\n");
                let clipped: String = tail
                    .chars()
                    .rev()
                    .take(1_400)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                sections.push(format!("交互终端近期输出：\n```\n{clipped}\n```"));
            }
        }

        sections.join("\n\n")
    }
}

/// 剥离历史会话用户消息里自动注入的完整 `<ide_live_context note="...">...</ide_live_context>`，
/// 保持界面只显示用户真实发言，不误伤用户在正文里提及的未闭合 `<ide_live_context>` 标签名。
fn strip_ide_live_context_display(text: &str) -> String {
    const OPEN: &str = "<ide_live_context note=";
    const CLOSE: &str = "</ide_live_context>";
    let Some(mut search_from) = text.find(OPEN) else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    loop {
        if let Some(rel_end) = text[search_from..].find(CLOSE) {
            out.push_str(&text[cursor..search_from]);
            cursor = search_from + rel_end + CLOSE.len();
        } else {
            out.push_str(&text[cursor..]);
            break;
        }
        if let Some(next_rel) = text[cursor..].find(OPEN) {
            search_from = cursor + next_rel;
        } else {
            out.push_str(&text[cursor..]);
            break;
        }
    }
    out.trim().to_string()
}

impl DesktopState {
    fn composer_input_visible(&self) -> bool {
        self.mode != AppMode::LiteSingleFile
            && !(self.last_layout.get().mobile && self.mobile_panel)
            && !self.settings_open
            && !self.launcher_open
            && !self.global_search_open
            && !self.command_palette_open
            && self.dialog.is_none()
            && self.new_project.is_none()
            && self.files.pending.is_none()
    }

    pub fn submit_agent_prompt_with_images(
        &mut self,
        prompt: String,
        image_paths: Vec<String>,
        inline_images: Vec<harnix_protocol::AgentInlineImageProto>,
        labels: Vec<String>,
    ) {
        // 模板展开后的正文只沿用角色，不再把开头的斜杠解析成命令。
        self.submit_with_selection(
            prompt,
            image_paths,
            inline_images,
            labels,
            self.plugin_selection(""),
            None,
        );
    }

    fn submit_with_selection(
        &mut self,
        prompt: String,
        image_paths: Vec<String>,
        inline_images: Vec<harnix_protocol::AgentInlineImageProto>,
        labels: Vec<String>,
        selection: plugins::Selection,
        original: Option<Vec<AttachedImage>>,
    ) {
        if self.agent_connections.is_empty() {
            self.status_notice = "请先添加模型供应商".to_string();
            if self.composer_input_visible() {
                self.open_picker(PickerMenu::Model, None);
            } else {
                self.open_settings(SettingsSection::Models);
                if self.connection_editor.is_none() {
                    self.begin_new_connection();
                }
            }
            return;
        }
        self.turn = turn::Turn::submitted(&prompt);
        let timeline_body = if labels.is_empty() {
            prompt.clone()
        } else {
            format!("{prompt}\n[附件图片: {}]", labels.join(", "))
        };
        let selection_meta = if self.is_auto_model() {
            "自动选型".to_string()
        } else {
            format!("{}/{}", self.selected_connection_id, self.selected_model)
        };
        self.agent_timeline.push(AgentTimelineEntry {
            role_tag: "user".to_string(),
            body: timeline_body,
            reasoning: String::new(),
            meta: format!(
                "{} · {} · {}",
                self.agent_exec_mode, self.agent_role, selection_meta
            ),
            tool_cards: Vec::new(),
            message_index: None,
            checkpoint_snapshot_id: None,
            ..Default::default()
        });
        self.agent_streaming_text.clear();
        self.agent_streaming_reasoning.clear();
        self.agent_pending_tool_cards.clear();
        self.agent_active_subagents.clear();
        self.streaming_activity_collapsed = false;
        self.streaming_early_tools_expanded = false;
        self.agent_active_task_id.clear();
        self.agent_running = true;

        let active_file = self
            .active_tab_ref()
            .map(|t| t.path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let req = self.build_session_turn_request(prompt, active_file, image_paths, inline_images);
        if let Some(client) = &self.client {
            self.session_generation += 1;
            if selection != plugins::Selection::default() {
                self.send_plugin_turn(selection, req, original);
            } else {
                client.request_agent_session_turn(self.session_generation, req);
            }
        }
    }
    pub fn trigger_agent_steer(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        let msg = self.agent_prompt_input.text.trim().to_string();
        if msg.is_empty() {
            self.status_notice = "请先输入插话纠偏指令".to_string();
            return;
        }
        if !self.agent_running || self.agent_active_task_id.is_empty() {
            self.queue_agent_prompt();
            return;
        }
        if !self.agent_attached_images.is_empty() {
            self.queue_agent_prompt();
            self.status_notice = "含图片附件的消息已加入下一轮待发队列".to_string();
            return;
        }
        let Some(client) = &self.client else {
            self.status_notice = "当前未连接服务端，已保留草稿".to_string();
            return;
        };
        client.request_agent_steer(harnix_protocol::AgentSteerReq {
            workspace_root: self.workspace_root_str(),
            task_id: self.agent_active_task_id.clone(),
            message: msg.clone(),
        });
        self.agent_prompt_input = TextEdit::new("");
        self.agent_timeline.push(AgentTimelineEntry {
            role_tag: "user".to_string(),
            body: msg,
            reasoning: String::new(),
            meta: "运行中插话".to_string(),
            tool_cards: Vec::new(),
            message_index: None,
            checkpoint_snapshot_id: None,
            ..Default::default()
        });
        self.status_notice = "已发送运行中插话指令".to_string();
    }

    pub fn queue_agent_prompt(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        let prompt = self.agent_prompt_input.text.trim().to_string();
        if prompt.is_empty() {
            self.status_notice = "请先输入要排队的指令".to_string();
            return;
        }
        if self.agent_queued_prompts.len() >= 8 {
            self.status_notice = "待发队列已满（最多 8 条）".to_string();
            return;
        }
        let (image_paths, inline_images, _) =
            split_attached_images(std::mem::take(&mut self.agent_attached_images));
        self.agent_prompt_input = TextEdit::new("");
        self.agent_queued_prompts.push(QueuedPrompt {
            plugin: self.plugin_selection(&prompt),
            prompt,
            image_paths,
            inline_images,
        });
        self.status_notice = format!(
            "已加入下一轮待发队列（当前 {} 条）",
            self.agent_queued_prompts.len()
        );
    }

    pub fn remove_queued_prompt(&mut self, idx: usize) {
        if idx < self.agent_queued_prompts.len() {
            self.agent_queued_prompts.remove(idx);
        }
    }

    pub fn promote_queued_prompt_to_steer(&mut self, idx: usize) {
        if idx >= self.agent_queued_prompts.len() {
            return;
        }
        if !self.agent_running || self.agent_active_task_id.is_empty() {
            self.status_notice = "当前任务未在运行，请等待启动或直接发送".to_string();
            return;
        }
        if self.agent_queued_prompts[idx].plugin != plugins::Selection::default() {
            self.status_notice = self
                .tr(
                    "插件请求只能在下一轮执行",
                    "Plugin requests require a new turn",
                )
                .into();
            return;
        }
        if !self.agent_queued_prompts[idx].image_paths.is_empty()
            || !self.agent_queued_prompts[idx].inline_images.is_empty()
        {
            self.status_notice = "含图片附件的消息暂不支持插话，将在本轮完成后发送".to_string();
            return;
        }
        let Some(client) = &self.client else {
            self.status_notice = "当前未连接服务端".to_string();
            return;
        };
        let item = self.agent_queued_prompts.remove(idx);
        client.request_agent_steer(harnix_protocol::AgentSteerReq {
            workspace_root: self.workspace_root_str(),
            task_id: self.agent_active_task_id.clone(),
            message: item.prompt.clone(),
        });
        self.agent_timeline.push(AgentTimelineEntry {
            role_tag: "user".to_string(),
            body: item.prompt,
            reasoning: String::new(),
            meta: "运行中插话".to_string(),
            tool_cards: Vec::new(),
            message_index: None,
            checkpoint_snapshot_id: None,
            ..Default::default()
        });
        self.status_notice = "已将排队消息提升为运行中插话".to_string();
    }

    pub fn toggle_question_option(&mut self, option: String) {
        let Some(q) = &mut self.agent_pending_question else {
            return;
        };
        if q.allow_multiple {
            if let Some(pos) = q.selected.iter().position(|x| x == &option) {
                q.selected.remove(pos);
            } else {
                q.selected.push(option);
            }
        } else {
            q.selected = vec![option];
        }
    }

    pub fn submit_question_answer(&mut self, skipped: bool) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        let Some(q) = self.agent_pending_question.take() else {
            return;
        };
        let free_text = q.free_text_input.text.trim().to_string();
        let selected_options = if skipped {
            Vec::new()
        } else {
            q.selected.clone()
        };
        if let Some(client) = &self.client {
            client.request_agent_question_answer(harnix_protocol::AgentQuestionAnswerReq {
                workspace_root: self.workspace_root_str(),
                question_id: q.question_id,
                selected_options: selected_options.clone(),
                free_text: if skipped {
                    String::new()
                } else {
                    free_text.clone()
                },
                skipped,
            });
        }
        let summary = if skipped {
            "已跳过此问题".to_string()
        } else {
            let mut parts = Vec::new();
            if !selected_options.is_empty() {
                parts.push(selected_options.join(", "));
            }
            if !free_text.is_empty() {
                parts.push(free_text);
            }
            if parts.is_empty() {
                "已确认".to_string()
            } else {
                parts.join("；")
            }
        };
        self.agent_timeline.push(AgentTimelineEntry {
            role_tag: "user".to_string(),
            body: summary,
            reasoning: String::new(),
            meta: "澄清回复".to_string(),
            tool_cards: Vec::new(),
            message_index: None,
            checkpoint_snapshot_id: None,
            ..Default::default()
        });
        self.status_notice = if skipped {
            "已跳过澄清问题".to_string()
        } else {
            "已发送澄清回复".to_string()
        };
    }

    pub fn trigger_stop_bg_proc(&mut self, bg_id: String) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        if let Some(client) = &self.client {
            client.request_agent_bg_proc_stop(harnix_protocol::AgentBgProcStopReq {
                workspace_root: self.workspace_root_str(),
                bg_id: bg_id.clone(),
            });
            self.status_notice = format!("正在停止后台进程 {bg_id}…");
        }
    }

    pub fn attach_workspace_image_paths(&mut self, paths: Vec<PathBuf>) {
        const MAX_IMAGES: usize = 4;
        const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
        const MAX_TOTAL_INLINE_BYTES: usize = 10 * 1024 * 1024;
        let ws_canon = self
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| self.workspace_root.clone());
        let mut inline_total: usize = self
            .agent_attached_images
            .iter()
            .filter_map(|img| img.inline_bytes.as_ref().map(Vec::len))
            .sum();
        let mut added = 0usize;
        let mut skipped_format = 0usize;
        let mut skipped_limit = 0usize;
        let mut skipped_size = 0usize;

        for raw in paths {
            if self.agent_attached_images.len() >= MAX_IMAGES {
                skipped_limit += 1;
                continue;
            }
            let abs = if raw.is_absolute() {
                raw
            } else {
                ws_canon.join(raw)
            };
            let canon = abs.canonicalize().unwrap_or(abs);
            let ext_ok = canon
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .is_some_and(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp"));
            if !ext_ok || !canon.is_file() {
                skipped_format += 1;
                continue;
            }
            let Ok(bytes) = std::fs::read(&canon) else {
                skipped_format += 1;
                continue;
            };
            let Some(mime) = detect_local_image_mime(&bytes) else {
                skipped_format += 1;
                continue;
            };
            if bytes.len() > MAX_IMAGE_BYTES {
                skipped_size += 1;
                continue;
            }

            let name = canon
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image.png")
                .to_string();
            let in_local_ws = if !self.snapshot.is_remote {
                canon
                    .strip_prefix(&ws_canon)
                    .ok()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
            } else {
                None
            };
            if let Some(rel) = in_local_ws {
                if self
                    .agent_attached_images
                    .iter()
                    .any(|i| i.workspace_rel_path.as_deref() == Some(rel.as_str()))
                {
                    continue;
                }
                self.agent_attached_images.push(AttachedImage {
                    display_name: name,
                    workspace_rel_path: Some(rel),
                    inline_mime: None,
                    inline_bytes: None,
                });
                added += 1;
            } else {
                if inline_total.saturating_add(bytes.len()) > MAX_TOTAL_INLINE_BYTES {
                    skipped_size += 1;
                    continue;
                }
                inline_total = inline_total.saturating_add(bytes.len());
                self.agent_attached_images.push(AttachedImage {
                    display_name: name,
                    workspace_rel_path: None,
                    inline_mime: Some(mime.to_string()),
                    inline_bytes: Some(bytes),
                });
                added += 1;
            }
        }

        if skipped_format > 0 {
            self.status_notice = "仅支持有效的 PNG、JPEG、GIF 或 WebP 图片文件".to_string();
        } else if skipped_size > 0 {
            self.status_notice = "图片过大（单张上限 4 MB，总计上限 10 MB）".to_string();
        } else if skipped_limit > 0 {
            self.status_notice = "单条消息最多可添加 4 张图片".to_string();
        } else if added > 0 {
            self.status_notice = format!("已添加 {added} 张图片附件");
        }
    }

    pub fn paste_image_bytes(&mut self, filename: String, bytes: Vec<u8>) -> bool {
        const MAX_IMAGES: usize = 4;
        const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
        const MAX_TOTAL_INLINE_BYTES: usize = 10 * 1024 * 1024;
        if self.agent_attached_images.len() >= MAX_IMAGES {
            self.status_notice = "单条消息最多可添加 4 张图片".to_string();
            return false;
        }
        let Some(mime) = detect_local_image_mime(&bytes) else {
            self.status_notice = "剪贴板图片格式不支持（仅支持 PNG/JPEG/GIF/WebP）".to_string();
            return false;
        };
        if bytes.len() > MAX_IMAGE_BYTES {
            self.status_notice = "截图超过单张 4 MB 上限".to_string();
            return false;
        }
        let inline_total: usize = self
            .agent_attached_images
            .iter()
            .filter_map(|img| img.inline_bytes.as_ref().map(Vec::len))
            .sum();
        if inline_total.saturating_add(bytes.len()) > MAX_TOTAL_INLINE_BYTES {
            self.status_notice = "附件图片总大小超过 10 MB 上限".to_string();
            return false;
        }
        let display_name = std::path::Path::new(&filename)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("clipboard.png")
            .to_string();
        self.agent_attached_images.push(AttachedImage {
            display_name: display_name.clone(),
            workspace_rel_path: None,
            inline_mime: Some(mime.to_string()),
            inline_bytes: Some(bytes),
        });
        self.status_notice = format!("已粘贴图片：{display_name}");
        true
    }

    pub fn try_paste_clipboard_image(&mut self) -> bool {
        if let Some((name, bytes)) = read_clipboard_image_bytes() {
            return self.paste_image_bytes(name, bytes);
        }
        false
    }

    pub fn remove_attached_image(&mut self, index: usize) {
        if index < self.agent_attached_images.len() {
            self.agent_attached_images.remove(index);
        }
    }

    #[cfg(test)]
    pub(super) fn cycle_agent_role(&mut self) {
        let roles = self.agent_role_names();
        let idx = roles
            .iter()
            .position(|r| r == &self.agent_role)
            .map_or(0, |i| (i + 1) % roles.len());
        self.agent_role = roles[idx].clone();
    }

    fn active_role_display_model(&self) -> String {
        if !self.agent_actual_model.is_empty() {
            if !self.agent_actual_provider.is_empty() {
                return format!("{}/{}", self.agent_actual_provider, self.agent_actual_model);
            }
            return self.agent_actual_model.clone();
        }
        if self.is_auto_model() {
            if let Some(r) = self.agent_roles.iter().find(|r| r.name == self.agent_role)
                && !r.effective_model.is_empty()
            {
                return format!("{}/{}", r.effective_provider, r.effective_model);
            }
            return format!("{}/{}", self.selected_connection_id, self.selected_model);
        }
        format!("{}/{}", self.selected_connection_id, self.selected_model)
    }
    fn trigger_port_forward_add(&mut self) {
        if !self.whole_workspace() {
            self.readonly_notice();
            return;
        }
        let bind_port: u32 = self.pf_bind_input.text.trim().parse().unwrap_or(0);
        let target_raw = self.pf_target_input.text.trim();
        let (target_host, target_port_str) = target_raw
            .rsplit_once(':')
            .unwrap_or(("127.0.0.1", target_raw));
        let target_port: u32 = target_port_str.trim().parse().unwrap_or(8080);
        if let Some(client) = &self.client {
            client.request_port_forward(PortForwardReq {
                action: "add".to_string(),
                direction: self.pf_direction.clone(),
                bind_host: "127.0.0.1".to_string(),
                bind_port,
                target_host: target_host.trim().to_string(),
                target_port,
                id: String::new(),
            });
        }
    }

    fn handle_client_event(&mut self, ev: ClientEvent) {
        match ev {
            ClientEvent::Plugin(reply) => self.receive_plugin(*reply),
            ClientEvent::Workspace(epoch, state) => self.apply_access(epoch, state),
            ClientEvent::Refreshed(rel, resp) => self.refresh_remote(rel, resp),
            ClientEvent::RemoteRestored => {
                self.reset_plugin_catalog();
                self.access.reset();
                if self.initial_sync_sent
                    && let Some(client) = &self.client
                {
                    client.request_agent_subscribe(self.workspace_root_str());
                    self.trigger_port_forward_list();
                    self.trigger_agent_refresh();
                }
            }
            ClientEvent::SearchResult(resp) => {
                self.search_elapsed_ms = resp.elapsed_ms;
                self.search_truncated = resp.truncated;
                self.search_results = resp.matches;
                self.status_notice = format!(
                    "ripgrep 命中 {} 处 ({}ms)",
                    self.search_results.len(),
                    self.search_elapsed_ms
                );
            }
            ClientEvent::GitStatus(resp) => {
                self.git_status = Some(resp);
            }
            ClientEvent::GitDiff(resp) => {
                self.git_diff = Some(resp);
            }
            ClientEvent::GitAction(resp) => {
                if !resp.commits.is_empty() {
                    self.git_commits = resp.commits;
                }
                self.git_message = resp.message;
                if resp.ok && !self.git_message.contains("提交记录") {
                    self.git_commit_input = TextEdit::new("");
                    self.git_pr_title.clear();
                    self.git_pr_body.clear();
                    self.trigger_git_status();
                }
            }
            ClientEvent::AgentGitDraft(resp) => {
                self.git_draft_loading = false;
                if resp.ok {
                    self.git_commit_input = TextEdit::new(&resp.commit_message);
                    self.git_signoff = resp.suggest_signoff;
                    self.git_pr_title = resp.pr_title;
                    self.git_pr_body = resp.pr_body;
                    self.git_message = resp.message.clone();
                    self.status_notice = resp.message;
                } else {
                    self.git_message = resp.message.clone();
                    self.status_notice = resp.message;
                }
            }
            ClientEvent::AgentInlineEdit(resp) => {
                if let Some(ie) = self.inline_edit.as_mut() {
                    ie.loading = false;
                    if resp.ok {
                        ie.replacement = Some(resp.replacement);
                        ie.unified_diff = resp.unified_diff;
                        ie.error.clear();
                    } else {
                        ie.error = resp.message;
                    }
                }
            }
            ClientEvent::LspEnsured(resp) => {
                self.lsp_status = Some(resp);
            }
            ClientEvent::LspSynced(resp) => {
                self.lsp_diagnostics = resp.diagnostics;
            }
            ClientEvent::LspQuery { kind, resp } => self.show_lsp_result(&kind, resp),
            ClientEvent::LspAssist { ticket, result } => self.receive_assist(ticket, result),
            ClientEvent::ConfigInspected(resp) => {
                self.pty_allow_osc52 = resp.allow_osc52;
                self.config_inspect = Some(resp);
            }
            ClientEvent::SplitOpened(resp) => {
                self.remember_split();
                self.terminal.split = Some(resp.session_id);
                self.terminal.input = TextEdit::new(
                    self.terminal
                        .drafts
                        .remove(&resp.session_id)
                        .unwrap_or_default(),
                );
                self.attach_terminal(true, &resp.scrollback);
            }
            ClientEvent::PtyOpened(resp) => {
                if let Some(id) = self.pty_session_id {
                    self.terminal
                        .drafts
                        .insert(id, self.pty_cmd_input.text.clone());
                }
                self.pty_cmd_input = TextEdit::new(
                    self.terminal
                        .drafts
                        .remove(&resp.session_id)
                        .unwrap_or_default(),
                );
                self.pty_session_id = Some(resp.session_id);
                self.pty_pid = resp.pid;
                self.pty_attached = true;
                self.pty_allow_osc52 = resp.allow_osc52;
                self.attach_terminal(false, &resp.scrollback);
            }
            ClientEvent::PtyOutput { session_id, bytes } => {
                if self.pty_session_id == Some(session_id) {
                    self.terminal.grids[0].process(&bytes);
                } else if self.terminal.split == Some(session_id) {
                    self.terminal.grids[1].process(&bytes);
                }
            }
            ClientEvent::PtyExited { session_id, code } => {
                self.pty_sessions.retain(|x| x.session_id != session_id);
                if self.terminal.split == Some(session_id) {
                    self.terminal.split = None;
                }
                if self.pty_session_id == Some(session_id) {
                    self.pty_attached = false;
                    self.status_notice = format!("终端 #{session_id} 已退出，退出码 {code}");
                }
            }
            ClientEvent::PtyDetached { session_id } => {
                if self.terminal.split == Some(session_id) {
                    self.remember_split();
                } else if self.pty_session_id == Some(session_id) {
                    self.pty_attached = false;
                    self.status_notice = format!("终端 #{session_id} 已断开，可重新连接");
                    if let Some(client) = &self.client {
                        client.pty_list(self.workspace_root_str());
                    }
                }
            }
            ClientEvent::PtyList(resp) => {
                self.pty_sessions = resp.sessions;
                if !self.whole_workspace()
                    && !self.pty_attached
                    && self.drawer_open
                    && matches!(self.drawer_tab, DrawerTab::Remote | DrawerTab::Terminal)
                    && let Some(session) = self.pty_sessions.iter().find(|item| item.alive)
                {
                    self.trigger_pty_open_or_reattach(session.session_id);
                }
            }
            ClientEvent::FsListed {
                rel_path,
                entries,
                via_sftp,
            } => {
                if self.remote_sftp_mode == via_sftp {
                    self.remote_cur_dir = rel_path;
                    self.remote_entries = entries;
                }
            }
            ClientEvent::FsRead { rel_path, resp } => {
                if !self.snapshot.is_remote || resp.truncated {
                    self.status_notice = "未打开文件，请确认远端连接和文件大小".into();
                    return;
                }
                let Some(origin) = self.remote.clone() else {
                    return;
                };
                if let Some(idx) = self.tabs.iter().position(|t| {
                    t.remote_origin.as_ref() == Some(&origin)
                        && t.remote_rel_path.as_deref() == Some(&rel_path)
                }) {
                    self.active_tab = idx;
                } else {
                    let Ok(text) = std::str::from_utf8(&resp.content) else {
                        self.status_notice = "远端文件不是 UTF-8 文本".into();
                        return;
                    };
                    let mut tab = TabDoc::from_remote(
                        rel_path.clone(),
                        resp.modified_ms,
                        EditorDocument::from_text(text),
                        origin,
                    );
                    self.plugins.prepare_tab(&mut tab);
                    self.tabs.push(tab);
                    self.active_tab = self.tabs.len() - 1;
                }
                self.show_tab(DrawerTab::Files);
                if self
                    .files
                    .remote_jump
                    .as_ref()
                    .is_some_and(|(path, _)| *path == rel_path)
                    && let Some((_, pos)) = self.files.remote_jump.take()
                {
                    self.move_to_location(pos, None);
                }
                self.status_notice = format!("已打开远端文件 {rel_path}");
                self.sync_active_tab_to_lsp("open");
            }
            ClientEvent::FsWritten { rel_path, resp } => {
                let Some(origin) = self.remote.clone() else {
                    return;
                };
                if let Some(tab) = self.tabs.iter_mut().find(|t| {
                    t.remote_origin.as_ref() == Some(&origin)
                        && t.remote_rel_path.as_deref() == Some(&rel_path)
                }) && let Some(rev) = tab.saving.take()
                    && resp.ok
                {
                    tab.remote_modified_ms = resp.modified_ms;
                    if tab.doc.revision() == rev {
                        tab.doc.mark_saved(resp.sha256);
                    } else {
                        tab.doc.update_disk_base(resp.sha256);
                    }
                }
                self.status_notice = if resp.ok {
                    format!("远端保存成功: {rel_path}")
                } else {
                    resp.message
                };
            }
            ClientEvent::TransferFailed { rel_path, message } => {
                self.status_notice = format!("{rel_path} · {message}");
                self.transfer_history.push(self.status_notice.clone());
                if self.transfer_history.len() > 20 {
                    self.transfer_history.remove(0);
                }
            }
            ClientEvent::TransferCompleted {
                direction,
                rel_path,
                bytes,
                sha256,
                message,
            } => {
                let short_sha: String = sha256.chars().take(12).collect();
                let log =
                    format!("[{direction}] {rel_path} ({bytes}B) sha256={short_sha} · {message}");
                self.status_notice = log.clone();
                self.transfer_history.push(log);
                if self.transfer_history.len() > 20 {
                    self.transfer_history.remove(0);
                }
                self.trigger_remote_fs_list(self.remote_cur_dir.clone());
            }
            ClientEvent::PortForwards(resp) => {
                self.port_forwards = resp.forwards;
                self.status_notice = resp.message;
            }
            ClientEvent::EventsPolled(resp) => {
                self.snapshot.event_cursor = resp.latest_seq;
                for ev in resp.events {
                    self.polled_events.push(ev);
                }
                if self.polled_events.len() > 40 {
                    let drop_n = self.polled_events.len() - 40;
                    self.polled_events.drain(0..drop_n);
                }
            }
            ClientEvent::AgentStream(ev) => {
                if !ev.task_id.is_empty() {
                    match ev.kind.as_str() {
                        "task_started" => {
                            if !self.active_tasks.iter().any(|t| t.task_id == ev.task_id) {
                                let detail: serde_json::Value =
                                    serde_json::from_str(&ev.detail_json).unwrap_or_default();
                                let sid = detail["session_id"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string();
                                let title = self
                                    .agent_sessions
                                    .iter()
                                    .find(|s| s.session_id == sid)
                                    .map(|s| s.title.clone())
                                    .unwrap_or_else(|| "并行任务".to_string());
                                self.active_tasks
                                    .push(harnix_protocol::AgentActiveTaskProto {
                                        task_id: ev.task_id.clone(),
                                        session_id: sid,
                                        title,
                                        mode: detail["mode"]
                                            .as_str()
                                            .unwrap_or(self.agent_exec_mode.as_str())
                                            .to_string(),
                                        role: detail["role"]
                                            .as_str()
                                            .unwrap_or("implementer")
                                            .to_string(),
                                        status: "running".to_string(),
                                        current_step: 0,
                                        active_tool: String::new(),
                                        started_ms: ev.timestamp_ms,
                                    });
                            }
                        }
                        "step_progress" => {
                            if let Some(t) = self
                                .active_tasks
                                .iter_mut()
                                .find(|t| t.task_id == ev.task_id)
                                && let Ok(detail) =
                                    serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                                && let Some(step) = detail["step"].as_u64()
                            {
                                t.current_step = step as u32;
                            }
                        }
                        "tool_call" => {
                            if let Some(t) = self
                                .active_tasks
                                .iter_mut()
                                .find(|t| t.task_id == ev.task_id)
                                && let Ok(detail) =
                                    serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                                && let Some(tn) = detail["tool_name"].as_str()
                            {
                                t.active_tool = tn.to_string();
                            }
                        }
                        "task_completed" | "task_failed" | "task_cancelled" | "task_paused" => {
                            self.active_tasks.retain(|t| t.task_id != ev.task_id);
                        }
                        _ => {}
                    }
                }
                if !self.writer() {
                    if ev.kind == "task_started"
                        && let Ok(detail) =
                            serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                        && detail["session_id"]
                            .as_str()
                            .is_some_and(|id| !id.is_empty() && id == self.agent_active_session_id)
                    {
                        self.agent_active_task_id = ev.task_id.clone();
                        self.agent_running = true;
                    }
                    if ev.kind == "file_edited" {
                        self.files_changed();
                    }
                    if matches!(
                        ev.kind.as_str(),
                        "task_started"
                            | "patch_proposed"
                            | "grant_requested"
                            | "task_failed"
                            | "task_cancelled"
                    ) {
                        self.trigger_agent_refresh();
                    }
                }
                if self.agent_running
                    && self.agent_active_task_id.is_empty()
                    && !ev.task_id.is_empty()
                {
                    self.turn.early.push(ev);
                    return;
                }
                if !ev.task_id.is_empty() && ev.task_id != self.agent_active_task_id {
                    if matches!(
                        ev.kind.as_str(),
                        "task_completed" | "task_failed" | "task_cancelled" | "task_paused"
                    ) {
                        self.trigger_agent_refresh();
                    }
                    return;
                }
                if matches!(
                    ev.kind.as_str(),
                    "tool_call"
                        | "tool_result"
                        | "file_edited"
                        | "patch_proposed"
                        | "grant_requested"
                ) {
                    self.turn.tool_started();
                }
                match ev.kind.as_str() {
                    "task_started" => {
                        self.agent_active_tool_label.clear();
                        self.agent_active_tool_output.clear();
                        self.agent_turn_input_tokens = 0;
                        self.agent_turn_output_tokens = 0;
                        self.agent_current_step = 0;
                        if let Ok(detail) =
                            serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                        {
                            let binding = &detail["binding"];
                            if let Some(pv) = binding["provider"].as_str()
                                && !pv.is_empty()
                            {
                                self.agent_actual_provider = pv.to_string();
                            }
                            if let Some(md) = binding["model"].as_str()
                                && !md.is_empty()
                            {
                                self.agent_actual_model = md.to_string();
                            }
                            if let Some(layer) = binding["source_layer"].as_str() {
                                self.agent_actual_source_layer = layer.to_string();
                            }
                        }
                    }
                    "usage" => {
                        if let Ok(detail) =
                            serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                        {
                            let in_tok = detail["input_tokens"].as_u64().unwrap_or(0);
                            let out_tok = detail["output_tokens"].as_u64().unwrap_or(0);
                            self.agent_turn_input_tokens =
                                self.agent_turn_input_tokens.saturating_add(in_tok);
                            self.agent_turn_output_tokens =
                                self.agent_turn_output_tokens.saturating_add(out_tok);
                            self.context_tokens = self
                                .context_tokens
                                .saturating_add(in_tok)
                                .saturating_add(out_tok);
                            if let Some(active) = detail["active_context_tokens"].as_u64()
                                && active > 0
                            {
                                self.agent_active_context_tokens = active;
                            }
                            if let Some(win) = detail["context_window_tokens"].as_u64()
                                && win > 0
                            {
                                self.agent_context_window_tokens = win;
                            }
                        }
                    }
                    "step_progress" => {
                        if !self.agent_streaming_reasoning.is_empty()
                            && !self.agent_streaming_reasoning.ends_with('\n')
                        {
                            self.agent_streaming_reasoning.push_str("\n\n");
                        }
                        if let Ok(detail) =
                            serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                        {
                            if let Some(cur) = detail["step"].as_u64() {
                                self.agent_current_step = cur as u32;
                            }
                            if let Some(active) = detail["active_context_tokens"].as_u64() {
                                self.agent_active_context_tokens = active;
                            }
                            if let Some(win) = detail["context_window_tokens"].as_u64()
                                && win > 0
                            {
                                self.agent_context_window_tokens = win;
                            }
                            if let Some(cost) = detail["estimated_cost_usd"].as_f64()
                                && cost.is_finite()
                                && cost >= 0.0
                            {
                                self.agent_estimated_cost_usd = cost;
                            }
                        }
                    }
                    "plan_updated" => {
                        if let Ok(detail) =
                            serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            && let Some(arr) = detail["steps"].as_array()
                        {
                            self.agent_plan = arr
                                .iter()
                                .filter_map(|item| {
                                    Some(AgentPlanStep {
                                        id: item["id"].as_str().unwrap_or_default().to_string(),
                                        title: item["title"].as_str()?.to_string(),
                                        status: item["status"]
                                            .as_str()
                                            .unwrap_or("pending")
                                            .to_string(),
                                        note: item["note"].as_str().unwrap_or_default().to_string(),
                                    })
                                })
                                .collect();
                        }
                        self.status_notice = ev.delta;
                    }
                    "loop_guard_triggered" => {
                        if !self.agent_last_warnings.contains(&ev.delta) {
                            self.agent_last_warnings.push(ev.delta.clone());
                        }
                        self.status_notice = ev.delta;
                    }
                    "text_delta" => self.agent_streaming_text.push_str(&ev.delta),
                    "reasoning_delta" => self.agent_streaming_reasoning.push_str(&ev.delta),
                    "task_steered" | "steer_applied" => {
                        self.status_notice = ev.delta;
                    }
                    "bg_proc_started" | "bg_proc_stopped" | "memory_updated" => {
                        self.status_notice = ev.delta;
                        self.trigger_agent_refresh();
                    }
                    "hook_executed" => {
                        self.status_notice = ev.delta;
                    }
                    "commit_draft_ready" => {
                        if let Ok(detail) =
                            serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                        {
                            if let Some(m) = detail["commit_message"].as_str()
                                && !m.trim().is_empty()
                            {
                                self.git_commit_input = TextEdit::new(m);
                            }
                            if let Some(s) = detail["signoff"].as_bool() {
                                self.git_signoff = s;
                            }
                            self.git_pr_title =
                                detail["pr_title"].as_str().unwrap_or_default().to_string();
                            self.git_pr_body =
                                detail["pr_body"].as_str().unwrap_or_default().to_string();
                            self.show_tab(DrawerTab::Git);
                        }
                        self.status_notice = ev.delta;
                    }
                    "user_question_requested" => {
                        if let Ok(detail) =
                            serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                        {
                            let qv = &detail["question"];
                            let qid = qv["question_id"].as_str().unwrap_or_default().to_string();
                            let question = qv["question"].as_str().unwrap_or(&ev.delta).to_string();
                            let options: Vec<String> = qv["options"]
                                .as_array()
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(serde_json::Value::as_str)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let allow_multiple = qv["allow_multiple"].as_bool().unwrap_or(false);
                            if !qid.is_empty() {
                                self.agent_pending_question = Some(PendingQuestionUi {
                                    question_id: qid,
                                    task_id: ev.task_id.clone(),
                                    question,
                                    options,
                                    allow_multiple,
                                    selected: Vec::new(),
                                    free_text_input: TextEdit::new(""),
                                });
                            }
                        }
                        self.status_notice = "Agent 需要你的确认".to_string();
                    }
                    "user_question_answered" => {
                        if let Ok(detail) =
                            serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            && let Some(qid) = detail["question_id"].as_str()
                            && self
                                .agent_pending_question
                                .as_ref()
                                .is_some_and(|q| q.question_id == qid)
                        {
                            self.agent_pending_question = None;
                        }
                    }
                    "patch_proposed" | "grant_requested" => {
                        self.show_tab(DrawerTab::Review);
                        self.status_notice = ev.delta;
                        self.trigger_agent_refresh();
                    }
                    "grant_decided" | "grant_budget_exhausted" => {
                        self.status_notice = ev.delta;
                        self.trigger_agent_refresh();
                    }
                    "subagent_started" => {
                        let detail = serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            .unwrap_or_default();
                        let sub_id = detail["subagent_id"]
                            .as_str()
                            .filter(|v| !v.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                format!("sub-{}", self.agent_active_subagents.len())
                            });
                        let kind = detail["kind"]
                            .as_str()
                            .filter(|v| !v.is_empty())
                            .unwrap_or("explore")
                            .to_string();
                        let goal = detail["goal"]
                            .as_str()
                            .filter(|v| !v.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| ev.delta.clone());
                        let scope = detail["scope"].as_str().unwrap_or_default().to_string();
                        let model = detail["model"].as_str().unwrap_or_default().to_string();
                        let entry = ActiveSubagentUi {
                            subagent_id: sub_id.clone(),
                            kind,
                            goal,
                            scope,
                            model,
                            status: "running".to_string(),
                            step: 0,
                            tool_calls: 0,
                            active_tool: String::new(),
                            input_tokens: 0,
                            output_tokens: 0,
                            elapsed_ms: 0,
                            staged_patches: 0,
                            summary: String::new(),
                            recent_steps: Vec::new(),
                        };
                        let resumed = detail["resumed"].as_bool().unwrap_or(false);
                        if let Some(existing) = self
                            .agent_active_subagents
                            .iter_mut()
                            .find(|x| x.subagent_id == sub_id)
                        {
                            if resumed {
                                existing.status = "running".to_string();
                                if !entry.goal.is_empty() {
                                    existing.goal = entry.goal;
                                }
                                if !entry.model.is_empty() {
                                    existing.model = entry.model;
                                }
                                existing.active_tool.clear();
                                let note = if self.locale == Locale::ZhCn {
                                    "续跑 · 继续上下文分析".to_string()
                                } else {
                                    "Resumed · continuing context".to_string()
                                };
                                existing.recent_steps.push(note);
                            } else {
                                *existing = entry;
                            }
                        } else {
                            self.agent_active_subagents.push(entry);
                        }
                        self.subagent_dock_open = true;
                        self.status_notice = ev.delta;
                    }
                    "subagent_progress" => {
                        let detail = serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            .unwrap_or_default();
                        let sub_id = detail["subagent_id"].as_str().unwrap_or_default();
                        if !sub_id.is_empty() {
                            let entry = if let Some(existing) = self
                                .agent_active_subagents
                                .iter_mut()
                                .find(|x| x.subagent_id == sub_id)
                            {
                                existing
                            } else {
                                self.agent_active_subagents.push(ActiveSubagentUi {
                                    subagent_id: sub_id.to_string(),
                                    kind: detail["kind"].as_str().unwrap_or("explore").to_string(),
                                    status: "running".to_string(),
                                    ..Default::default()
                                });
                                self.agent_active_subagents.last_mut().expect("pushed")
                            };
                            if let Some(step) = detail["step"].as_u64() {
                                entry.step = step as u32;
                            }
                            if let Some(tc) = detail["tool_calls"].as_u64() {
                                entry.tool_calls = tc as usize;
                            }
                            if let Some(in_tok) = detail["input_tokens"].as_u64() {
                                entry.input_tokens = in_tok;
                            }
                            if let Some(out_tok) = detail["output_tokens"].as_u64() {
                                entry.output_tokens = out_tok;
                            }
                            if let Some(ms) = detail["elapsed_ms"].as_u64() {
                                entry.elapsed_ms = ms;
                            }
                            let active = detail["active_tool"].as_str().unwrap_or_default().trim();
                            entry.active_tool = active.to_string();
                            if !active.is_empty() {
                                let step_n = entry.step.max(1);
                                let line = if self.locale == Locale::ZhCn {
                                    format!("第 {step_n} 步 · {active}")
                                } else {
                                    format!("Step {step_n} · {active}")
                                };
                                if entry.recent_steps.last().map(String::as_str)
                                    != Some(line.as_str())
                                {
                                    entry.recent_steps.push(line);
                                    if entry.recent_steps.len() > 50 {
                                        let drop_n = entry.recent_steps.len() - 50;
                                        entry.recent_steps.drain(0..drop_n);
                                    }
                                }
                            }
                        }
                    }
                    "subagent_completed" => {
                        let detail = serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            .unwrap_or_default();
                        let sub_id = detail["subagent_id"].as_str().unwrap_or_default();
                        if !sub_id.is_empty() {
                            let entry = if let Some(existing) = self
                                .agent_active_subagents
                                .iter_mut()
                                .find(|x| x.subagent_id == sub_id)
                            {
                                existing
                            } else {
                                self.agent_active_subagents.push(ActiveSubagentUi {
                                    subagent_id: sub_id.to_string(),
                                    kind: detail["kind"].as_str().unwrap_or("explore").to_string(),
                                    ..Default::default()
                                });
                                self.agent_active_subagents.last_mut().expect("pushed")
                            };
                            entry.status =
                                detail["status"].as_str().unwrap_or("completed").to_string();
                            if let Some(steps) = detail["steps"].as_u64() {
                                entry.step = steps as u32;
                            }
                            if let Some(tc) = detail["tool_calls"].as_u64() {
                                entry.tool_calls = tc as usize;
                            }
                            if let Some(in_tok) = detail["input_tokens"].as_u64() {
                                entry.input_tokens = in_tok;
                            }
                            if let Some(out_tok) = detail["output_tokens"].as_u64() {
                                entry.output_tokens = out_tok;
                            }
                            if let Some(ms) = detail["elapsed_ms"].as_u64() {
                                entry.elapsed_ms = ms;
                            }
                            if let Some(patches) = detail["staged_patches"].as_u64() {
                                entry.staged_patches = patches as usize;
                            }
                            entry.active_tool.clear();
                            if let Some(summary) = detail["summary"].as_str()
                                && !summary.trim().is_empty()
                            {
                                entry.summary = summary.trim().to_string();
                            }
                        }
                        self.status_notice = ev.delta;
                    }
                    "tool_call" => {
                        self.agent_active_tool_label = ev.delta.clone();
                        self.agent_active_tool_output.clear();
                        self.status_notice = ev.delta;
                    }
                    "tool_output_delta" => {
                        self.agent_active_tool_output.push_str(&ev.delta);
                        const MAX_LIVE_OUTPUT: usize = 4096;
                        if self.agent_active_tool_output.len() > MAX_LIVE_OUTPUT {
                            let drop_to = self.agent_active_tool_output.ceil_char_boundary(
                                self.agent_active_tool_output.len() - MAX_LIVE_OUTPUT,
                            );
                            self.agent_active_tool_output.drain(0..drop_to);
                        }
                    }
                    "tool_result" => {
                        self.agent_active_tool_label.clear();
                        self.agent_active_tool_output.clear();
                        let detail = serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            .unwrap_or_default();
                        let record = detail.get("record").unwrap_or(&detail);
                        self.agent_pending_tool_cards
                            .push(AgentToolCard::from_record(
                                record,
                                &ev.delta,
                                &ev.detail_json,
                            ));
                    }
                    "file_edited" => {
                        let detail = serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            .ok()
                            .and_then(|v| {
                                v.get("unified_diff")
                                    .and_then(|d| d.as_str())
                                    .map(str::to_string)
                            })
                            .unwrap_or(ev.detail_json);
                        self.agent_pending_tool_cards.push(AgentToolCard {
                            title: ev.delta,
                            detail,
                            expanded: false,
                        });
                        self.trigger_git_status();
                    }
                    "context_compacted" => {
                        self.agent_active_context_tokens = 0;
                        let summary = serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            .ok()
                            .and_then(|v| v["summary"].as_str().map(str::to_string))
                            .unwrap_or_default();
                        let body = if summary.is_empty() {
                            ev.delta.clone()
                        } else {
                            format!("{}\n\n{summary}", ev.delta)
                        };
                        self.agent_timeline.push(AgentTimelineEntry {
                            role_tag: "system".to_string(),
                            body,
                            reasoning: String::new(),
                            meta: "上下文两阶段压缩".to_string(),
                            tool_cards: Vec::new(),
                            message_index: None,
                            checkpoint_snapshot_id: None,
                            ..Default::default()
                        });
                        self.status_notice = ev.delta;
                    }
                    "model_fallback" | "role_warning" => {
                        if ev.kind == "model_fallback"
                            && let Ok(detail) =
                                serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            && let Some(to) = detail["to"].as_str()
                            && let Some((pv, md)) = to.split_once('/')
                        {
                            self.agent_actual_provider = pv.to_string();
                            self.agent_actual_model = md.to_string();
                            self.agent_actual_source_layer = "fallback".to_string();
                        }
                        let meta_tag = match ev.kind.as_str() {
                            "model_fallback" => "已自动切换至备用模型",
                            _ => "角色与模型提示",
                        };
                        if !self.agent_last_warnings.contains(&ev.delta) {
                            self.agent_last_warnings.push(ev.delta.clone());
                        }
                        self.agent_timeline.push(AgentTimelineEntry {
                            role_tag: "system".to_string(),
                            body: ev.delta.clone(),
                            reasoning: String::new(),
                            meta: meta_tag.to_string(),
                            tool_cards: Vec::new(),
                            message_index: None,
                            checkpoint_snapshot_id: None,
                            ..Default::default()
                        });
                        self.status_notice = ev.delta;
                    }
                    "task_completed" | "task_failed" | "task_cancelled" | "task_paused" => {
                        let was_running = self.agent_running;
                        if was_running {
                            self.turn.finish(&ev.kind, &ev.delta);
                        }
                        self.agent_running = false;
                        self.agent_pending_question = None;
                        self.agent_current_step = 0;
                        self.agent_active_tool_label.clear();
                        self.agent_active_tool_output.clear();
                        let mut modified_files: Vec<String> = Vec::new();
                        let mut verification_status = String::new();
                        let mut last_verification_command = String::new();
                        if matches!(ev.kind.as_str(), "task_completed" | "task_paused")
                            && let Ok(detail) =
                                serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                        {
                            if let Some(pv) = detail["provider"].as_str()
                                && !pv.is_empty()
                            {
                                self.agent_actual_provider = pv.to_string();
                            }
                            if let Some(md) = detail["model"].as_str()
                                && !md.is_empty()
                            {
                                self.agent_actual_model = md.to_string();
                            }
                            if let Some(arr) = detail["modified_files"].as_array() {
                                modified_files = arr
                                    .iter()
                                    .filter_map(serde_json::Value::as_str)
                                    .map(str::to_string)
                                    .collect();
                            }
                            if let Some(vs) = detail["verification_status"].as_str() {
                                verification_status = vs.to_string();
                            }
                            if let Some(cmd) = detail["last_verification_command"].as_str() {
                                last_verification_command = cmd.to_string();
                            }
                        }
                        if was_running
                            || !self.agent_streaming_text.is_empty()
                            || !self.agent_streaming_reasoning.is_empty()
                            || !self.agent_pending_tool_cards.is_empty()
                        {
                            let reasoning = std::mem::take(&mut self.agent_streaming_reasoning);
                            let stream_txt = std::mem::take(&mut self.agent_streaming_text);
                            let tool_cards = std::mem::take(&mut self.agent_pending_tool_cards);
                            let body = if !stream_txt.is_empty() {
                                stream_txt
                            } else if ev.kind == "task_failed" {
                                "模型未完成本轮回复。".to_string()
                            } else if ev.kind == "task_cancelled" {
                                "任务已由用户中止。".to_string()
                            } else if ev.kind == "task_paused" {
                                "任务已安全暂停，核对后可继续未完成步骤。".to_string()
                            } else {
                                ev.delta
                            };
                            let pv = if self.agent_actual_provider.is_empty() {
                                self.selected_connection_id.as_str()
                            } else {
                                self.agent_actual_provider.as_str()
                            };
                            let md = if self.agent_actual_model.is_empty() {
                                self.selected_model.as_str()
                            } else {
                                self.agent_actual_model.as_str()
                            };
                            let parsed_md = if body.is_empty() {
                                None
                            } else {
                                Some(Arc::new(parse_markdown(&body)))
                            };
                            self.agent_timeline.push(AgentTimelineEntry {
                                role_tag: self.agent_role.clone(),
                                body,
                                parsed_md,
                                reasoning,
                                meta: format!("{} · {pv}/{md}", self.agent_exec_mode),
                                tool_cards,
                                message_index: None,
                                checkpoint_snapshot_id: None,
                                modified_files,
                                verification_status,
                                last_verification_command,
                            });
                        }
                        if matches!(ev.kind.as_str(), "task_completed" | "task_paused") {
                            self.reload_clean_open_tabs();
                        }
                        self.trigger_agent_refresh();
                        if !self.agent_active_session_id.is_empty()
                            && let Some(client) = &self.client
                        {
                            client.request_agent_session_get(
                                self.session_generation,
                                self.workspace_root_str(),
                                self.agent_active_session_id.clone(),
                            );
                        }
                        if ev.kind == "task_completed"
                            && !self.agent_queued_prompts.is_empty()
                            && self.whole_workspace()
                            && self.snapshot.connected
                            && !self.snapshot.sftp_only
                            && self.client.is_some()
                        {
                            let next = self.agent_queued_prompts.remove(0);
                            let mut labels = next.image_paths.clone();
                            labels.extend(next.inline_images.iter().map(|i| i.filename.clone()));
                            self.submit_with_selection(
                                next.prompt,
                                next.image_paths,
                                next.inline_images,
                                labels,
                                next.plugin,
                                None,
                            );
                        }
                    }
                    _ => {}
                }
            }
            ClientEvent::AgentRunCompleted(resp) => {
                self.agent_running = false;
                self.agent_last_warnings = resp.binding_warnings.clone();
                let reasoning = std::mem::take(&mut self.agent_streaming_reasoning);
                let stream_txt = std::mem::take(&mut self.agent_streaming_text);
                let tool_cards = std::mem::take(&mut self.agent_pending_tool_cards);
                let body = if resp.ok {
                    if resp.assistant_summary.is_empty() {
                        stream_txt
                    } else {
                        resp.assistant_summary
                    }
                } else {
                    format!("执行中止：{}", resp.message)
                };
                self.agent_timeline.push(AgentTimelineEntry {
                    role_tag: resp.role.clone(),
                    body,
                    reasoning,
                    meta: format!(
                        "{}/{} ({}) · in={} out={} · 指令={}篇",
                        resp.provider,
                        resp.model,
                        resp.model_source_layer,
                        resp.input_tokens,
                        resp.output_tokens,
                        resp.loaded_instructions.len()
                    ),
                    tool_cards,
                    message_index: None,
                    checkpoint_snapshot_id: None,
                    ..Default::default()
                });
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentSessionList(resp) => {
                self.agent_sessions = resp.sessions;
            }
            ClientEvent::AgentSessionLoaded(generation, resp) => {
                if self.session_generation != generation {
                    return;
                }
                if !resp.ok {
                    self.status_notice = resp.message;
                    return;
                }
                self.apply_loaded_session_json(&resp.session_json);
                self.status_notice = format!("已恢复会话 {}", self.agent_active_session_id);
            }
            ClientEvent::AgentSessionTurnStarted(generation, resp) => {
                self.turn_started(generation, resp);
            }
            ClientEvent::ProviderChecked(id, resp) => self.provider_check.receive(id, resp),
            ClientEvent::AgentProviderConfig(resp) => {
                self.provider_check.reset();
                let action = self.pending_config_action.take();
                let ok = resp.ok;
                let message = resp.message.clone();
                self.agent_presets = resp.presets;
                self.agent_connections = resp.connections;
                self.agent_config_notices = resp.config_notices;
                self.agent_config_warnings = resp.config_warnings;
                self.agent_config_errors = resp.config_errors;
                self.agent_config_error = resp.config_error;
                self.agent_available_models = resp.available_models;
                self.agent_auto_resolved_label = resp.auto_resolved_label;
                if !resp.egress_mode.is_empty() {
                    self.agent_egress_mode = resp.egress_mode;
                }
                self.agent_ignore_same_model_warning = resp.ignore_same_model_review_warning;
                self.agent_require_verification_before_finish =
                    resp.require_verification_before_finish;
                self.agent_enable_project_hooks = resp.enable_project_hooks;
                self.agent_max_budget_cents = resp.max_budget_cents;
                if !resp.web_search_provider.trim().is_empty() {
                    self.agent_web_search_provider = resp.web_search_provider;
                }
                for role in &resp.roles {
                    self.agent_role_binding_inputs
                        .entry(role.name.clone())
                        .or_insert_with(|| TextEdit::new(&role.configured_binding));
                    self.agent_role_fallback_inputs
                        .entry(role.name.clone())
                        .or_insert_with(|| TextEdit::new(role.configured_fallbacks.join(", ")));
                }
                self.agent_roles = resp.roles;

                if matches!(action, Some(ConfigAction::SaveRoles)) && ok {
                    for role in &self.agent_roles {
                        self.agent_role_binding_inputs
                            .insert(role.name.clone(), TextEdit::new(&role.configured_binding));
                        self.agent_role_fallback_inputs.insert(
                            role.name.clone(),
                            TextEdit::new(role.configured_fallbacks.join(", ")),
                        );
                    }
                }

                match action {
                    Some(ConfigAction::SaveConnection) if ok => {
                        self.connection_editor = None;
                    }
                    Some(ConfigAction::ClearKey) if ok => {
                        if let Some(ed) = self.connection_editor.as_mut() {
                            ed.api_key = TextEdit::new("").secure();
                            ed.clear_key_confirm = false;
                            ed.error.clear();
                        }
                    }
                    Some(ConfigAction::DeleteConnection) if ok => {
                        self.connection_editor = None;
                    }
                    Some(_) if !ok => {
                        if let Some(ed) = self.connection_editor.as_mut() {
                            ed.error = message.clone();
                        }
                    }
                    _ => {}
                }
                if let Some(ed) = self.connection_editor.as_ref()
                    && let Some(id) = ed.connection_id.as_deref()
                    && self.connection_by_id(id).is_none()
                    && action == Some(ConfigAction::DeleteConnection)
                {
                    self.connection_editor = None;
                }

                let had_manual = !self.is_auto_model();
                let selected_exists = self
                    .connection_by_id(&self.selected_connection_id)
                    .is_some();
                let mut selection_fallback_notice: Option<String> = None;
                if had_manual && !selected_exists {
                    self.selected_connection_id = "auto".to_string();
                    self.selected_model = "auto".to_string();
                    selection_fallback_notice =
                        Some("当前选择的连接已被删除，已回退自动选型".to_string());
                }
                if !message.is_empty() {
                    self.status_notice = match selection_fallback_notice {
                        Some(notice) if !message.contains(&notice) => {
                            format!("{message}；{notice}")
                        }
                        _ => message,
                    };
                } else if let Some(notice) = selection_fallback_notice {
                    self.status_notice = notice;
                }
            }
            ClientEvent::AgentSessionDeleted(resp) => {
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentMcpList(resp) => {
                self.mcp_servers = resp.servers;
                if !resp.ok && !resp.message.is_empty() {
                    self.status_notice = resp.message;
                }
            }
            ClientEvent::AgentMcpUpserted(resp) => {
                self.status_notice = resp.message;
                if resp.ok {
                    self.mcp_form_open = false;
                    self.mcp_draft_name = TextEdit::new("");
                    self.mcp_draft_command = TextEdit::new("");
                    self.mcp_draft_args = TextEdit::new("");
                    self.mcp_draft_url = TextEdit::new("");
                }
                self.trigger_agent_mcp_list();
            }
            ClientEvent::AgentMcpTrusted(resp) => {
                self.status_notice = resp.message;
                self.trigger_agent_mcp_list();
            }
            ClientEvent::AgentMcpDeleted(resp) => {
                self.status_notice = resp.message;
                self.trigger_agent_mcp_list();
            }
            ClientEvent::AgentMcpResourceRead(resp) => {
                self.status_notice = if resp.ok {
                    let preview: String = resp.content.chars().take(120).collect();
                    format!("已读取扩展内容：{preview}")
                } else {
                    resp.message
                };
            }
            ClientEvent::AgentMcpPromptGet(resp) => {
                self.status_notice = if resp.ok {
                    let preview: String = resp.content.chars().take(120).collect();
                    format!("已获取扩展模板：{preview}")
                } else {
                    resp.message
                };
            }
            ClientEvent::AgentSessionCompacted(resp) => {
                self.status_notice = if resp.ok {
                    format!(
                        "会话已压缩（{}，收回 {} 字符）",
                        resp.mode, resp.saved_chars
                    )
                } else {
                    resp.message
                };
                if resp.ok
                    && !resp.session_id.is_empty()
                    && self.agent_active_session_id == resp.session_id
                    && let Some(client) = &self.client
                {
                    client.request_agent_session_get(
                        self.session_generation,
                        self.workspace_root_str(),
                        resp.session_id,
                    );
                }
            }
            ClientEvent::AgentSessionSearchResult(resp) => {
                self.session_search_hits = resp.hits;
                if !resp.ok && !resp.message.is_empty() {
                    self.status_notice = resp.message;
                }
            }
            ClientEvent::AgentSessionBranched(resp) => {
                self.status_notice = resp.message.clone();
                if resp.ok {
                    if !resp.session_json.is_empty() {
                        self.apply_loaded_session_json(&resp.session_json);
                    }
                    if !resp.rewound_prompt.trim().is_empty()
                        && self.agent_prompt_input.text.trim().is_empty()
                    {
                        self.agent_prompt_input = TextEdit::new(&resp.rewound_prompt);
                    }
                    self.trigger_agent_refresh();
                    if !resp.restored_snapshot_id.is_empty() {
                        self.reload_clean_open_tabs();
                        self.trigger_git_status();
                    }
                }
            }
            ClientEvent::AgentCancelled(task_id, resp) => {
                if self.agent_active_task_id != task_id {
                    return;
                }
                // 回执只说明服务端收到了请求。等任务结束事件再允许发送下一条消息。
                if !self.agent_running {
                    return;
                }
                self.turn.stop_requested = resp.ok;
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentPatchDecided(resp) => {
                if resp.ok && resp.status != "rejected" {
                    self.reload_clean_open_tabs();
                }
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
                self.trigger_git_status();
            }
            ClientEvent::AgentPatchBatchDecided(resp) => {
                if resp.ok && !resp.snapshot_id.is_empty() {
                    self.reload_clean_open_tabs();
                }
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
                self.trigger_git_status();
            }
            ClientEvent::AgentPatchRebased(resp) => {
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentGrantDecided(resp) => {
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentSteerResult(resp) => {
                self.status_notice = resp.message;
            }
            ClientEvent::AgentQuestionAnswerResult(resp) => {
                if !resp.ok {
                    self.status_notice = resp.message;
                }
            }
            ClientEvent::AgentBgProcStopped(resp) => {
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentStatus(resp) => {
                self.active_tasks = resp.active_tasks.clone();
                if self.agent_active_task_id.is_empty()
                    && !self.agent_active_session_id.is_empty()
                    && let Some(active) = self
                        .active_tasks
                        .iter()
                        .find(|t| t.session_id == self.agent_active_session_id)
                        .cloned()
                {
                    self.agent_active_task_id = active.task_id;
                    self.agent_running = true;
                    self.agent_current_step = active.current_step;
                    self.agent_active_tool_label = active.active_tool;
                }
                if !self.agent_active_task_id.is_empty() {
                    self.session_patch_ids.extend(
                        resp.pending_patches
                            .iter()
                            .filter(|p| p.task_id == self.agent_active_task_id)
                            .map(|p| p.patch_id.clone()),
                    );
                }
                if self.agent_pending_question.is_none()
                    && let Some(q) = resp.pending_questions.iter().find(|q| {
                        (!self.agent_active_task_id.is_empty()
                            && q.task_id == self.agent_active_task_id)
                            || (self.agent_active_task_id.is_empty()
                                && q.task_id == resp.active_task_id)
                    })
                {
                    self.agent_pending_question = Some(PendingQuestionUi {
                        question_id: q.question_id.clone(),
                        task_id: q.task_id.clone(),
                        question: q.question.clone(),
                        options: q.options.clone(),
                        allow_multiple: q.allow_multiple,
                        selected: Vec::new(),
                        free_text_input: TextEdit::new(""),
                    });
                }
                self.agent_status = Some(resp);
            }
            ClientEvent::AgentAuditVerified(resp) => {
                self.agent_audit_report = Some(resp);
            }
            ClientEvent::AgentAuditExported(resp) => {
                self.status_notice = resp.message;
            }
            ClientEvent::AgentProvenance(resp) => {
                self.agent_provenance = resp.entries;
            }
            ClientEvent::AgentRolledBack(resp) => {
                if resp.ok {
                    self.reload_clean_open_tabs();
                }
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
                self.trigger_git_status();
            }
            ClientEvent::BackendError(err) => {
                self.status_notice = format!("服务端错误: {err}");
            }
        }
    }
}

struct Palette {
    layout: WorkbenchLayout,
    hover: Color,
    press: Color,
    blue: Color,
    remote: Color,
    accent_soft: Color,
    canvas: Color,
    panel: Color,
    elevated: Color,
    overlay: Color,
    border_subtle: Color,
    border_strong: Color,
    fg_primary: Color,
    fg_secondary: Color,
    fg_muted: Color,
    accent: Color,
    safe: Color,
    advisor: Color,
    danger: Color,
    tokens: ThemeTokens,
}

impl Palette {
    fn from_tokens(tokens: ThemeTokens, layout: WorkbenchLayout) -> Self {
        Self {
            layout,
            blue: c(tokens.colors.action.primary),
            remote: c(tokens.colors.text.remote),
            hover: c(tokens.colors.text.primary).alpha(if tokens.kind == ThemeKind::Dark {
                0.11
            } else {
                0.09
            }),
            press: c(tokens.colors.text.primary).alpha(if tokens.kind == ThemeKind::Dark {
                0.17
            } else {
                0.14
            }),
            accent_soft: c(tokens.colors.signal.accent_primary).alpha(
                if tokens.kind == ThemeKind::Dark {
                    0.12
                } else {
                    0.09
                },
            ),
            canvas: c(tokens.colors.surface.canvas),
            panel: c(tokens.colors.surface.panel),
            elevated: c(tokens.colors.surface.elevated),
            overlay: c(tokens.colors.surface.overlay),
            border_subtle: c(tokens.colors.border.subtle),
            border_strong: c(tokens.colors.border.strong),
            fg_primary: c(tokens.colors.text.primary),
            fg_secondary: c(tokens.colors.text.secondary),
            fg_muted: c(tokens.colors.text.muted),
            accent: c(tokens.colors.signal.accent_primary),
            safe: c(tokens.colors.text.safe),
            advisor: c(tokens.colors.text.advisor),
            danger: c(tokens.colors.text.danger),
            tokens,
        }
    }

    fn syntax_color(&self, kind: HighlightKind) -> Color {
        let sx = self.tokens.colors.syntax;
        match kind {
            HighlightKind::Normal => self.fg_primary,
            HighlightKind::Keyword => c(sx.keyword),
            HighlightKind::TypeName => c(sx.type_name),
            HighlightKind::Function => c(sx.function),
            HighlightKind::String => c(sx.string),
            HighlightKind::Comment => c(sx.comment),
            HighlightKind::Number => c(sx.number),
            HighlightKind::Macro => c(sx.macro_name),
            HighlightKind::Operator => c(sx.operator),
            HighlightKind::Heading => c(sx.heading),
        }
    }
}

/// 设置弹窗专用配色：中性近黑底、炭灰卡片、柔和灰选中态和亮蓝主色。
fn settings_palette(p: &Palette) -> Palette {
    let mut out = Palette::from_tokens(p.tokens, p.layout);
    if p.tokens.kind == ThemeKind::Dark {
        out.canvas = Color::srgb_u8(0x16, 0x16, 0x16);
        out.panel = Color::srgb_u8(0x1c, 0x1c, 0x1c);
        out.elevated = Color::srgb_u8(0x2a, 0x2a, 0x2a);
        out.overlay = Color::srgb_u8(0x30, 0x30, 0x30);
        out.hover = Color::WHITE.alpha(0.06);
        out.border_subtle = Color::srgb_u8(0x2e, 0x2e, 0x2e);
        out.border_strong = Color::srgb_u8(0x40, 0x40, 0x40);
        out.fg_primary = Color::srgb_u8(0xf3, 0xf3, 0xf2);
        out.fg_secondary = Color::srgb_u8(0xb8, 0xb8, 0xb6);
        out.fg_muted = c(p.tokens.colors.text.muted);
        out.accent = Color::srgb_u8(0x3d, 0x8b, 0xf6);
        out.blue = c(p.tokens.colors.action.primary);
        out.accent_soft = out.accent.alpha(0.15);
        out.safe = Color::srgb_u8(0x4a, 0xde, 0x80);
        out.advisor = Color::srgb_u8(0xf0, 0xb4, 0x5b);
        out.danger = Color::srgb_u8(0xf2, 0x6d, 0x6d);
        out.remote = Color::srgb_u8(0x9a, 0x9a, 0x98);
    } else {
        out.canvas = Color::srgb_u8(0xf6, 0xf6, 0xf4);
        out.panel = Color::srgb_u8(0xff, 0xff, 0xff);
        out.elevated = Color::srgb_u8(0xf0, 0xf0, 0xee);
        out.overlay = Color::srgb_u8(0xe7, 0xe7, 0xe4);
        out.hover = Color::BLACK.alpha(0.05);
        out.border_subtle = Color::srgb_u8(0xe4, 0xe4, 0xe0);
        out.border_strong = Color::srgb_u8(0xcf, 0xcf, 0xca);
        out.fg_primary = Color::srgb_u8(0x1f, 0x1f, 0x1e);
        out.fg_secondary = Color::srgb_u8(0x55, 0x55, 0x52);
        out.fg_muted = c(p.tokens.colors.text.muted);
        out.accent = Color::srgb_u8(0x25, 0x63, 0xeb);
        out.blue = c(p.tokens.colors.action.primary);
        out.accent_soft = out.accent.alpha(0.12);
        out.safe = Color::srgb_u8(0x16, 0x80, 0x3d);
        out.advisor = Color::srgb_u8(0xb4, 0x53, 0x09);
        out.danger = Color::srgb_u8(0xdc, 0x26, 0x26);
        out.remote = Color::srgb_u8(0x6b, 0x6b, 0x68);
    }
    out
}

fn settings_sidebar_bg(p: &Palette) -> Color {
    if p.tokens.kind == ThemeKind::Dark {
        Color::srgb_u8(0x11, 0x11, 0x11)
    } else {
        Color::srgb_u8(0xee, 0xee, 0xeb)
    }
}

fn c(rgba: Rgba) -> Color {
    // 设计稿的字节值是 sRGB，Rune 的 Color 分量是线性值。
    Color::srgb_u8(
        (rgba.r * 255.).round() as u8,
        (rgba.g * 255.).round() as u8,
        (rgba.b * 255.).round() as u8,
    )
    .alpha(rgba.a)
}

fn ui_text(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh)
}

pub fn view_desktop(s: &DesktopState, cx: &mut Cx<DesktopState>) -> El {
    cx.press_cursor(Cursor::Pointer);
    workbench::view(s, cx)
}

fn inline_edit_key(s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => {
            s.cancel_inline_edit(Some(tx));
            true
        }
        Key::Enter => {
            s.submit_inline_edit();
            true
        }
        _ => false,
    }
}

fn view_inline_edit(s: &DesktopState, tab: &TabDoc, p: &Palette) -> Option<El> {
    let ie = s.inline_edit.as_ref()?;
    if ie.tab_id != tab.id {
        return None;
    }
    let side_tree = p.layout.drawer > 550.
        && if p.layout.mobile {
            s.tree_mobile_open
        } else {
            s.embedded_tree_open
        };
    let editor_width = p.layout.drawer - if side_tree { s.tree_width + 1. } else { 0. };
    let card_w = (editor_width - 24.).clamp(280., 640.);
    let mut card = col()
        .key("inline-edit-card")
        .absolute(12., 12.)
        .w(card_w)
        .max_h(340.)
        .fill(if p.layout.blur_allowed {
            p.panel.alpha(0.94)
        } else {
            p.panel
        })
        .border(1., p.border_subtle)
        .radius(18.)
        .shadow(20., 52., Color::BLACK.alpha(0.46))
        .px(14.)
        .py(12.)
        .gap(10.);
    card = with_backdrop_blur(card, p, 10.);

    let ie_model_label =
        if ie.provider == "auto" || ie.model == "auto" || ie.model.trim().is_empty() {
            s.tr("自动", "Auto").to_string()
        } else {
            ie.model.clone()
        };
    let header = row()
        .w_full()
        .center_y()
        .gap(8.)
        .child(small(s.tr("内联 AI 改写", "Inline AI Edit"), p.fg_primary))
        .child(el().grow(1.))
        .child(
            row()
                .key("inline-edit-model-btn")
                .h(24.)
                .px(8.)
                .gap(4.)
                .center_y()
                .radius(999.)
                .fill(p.elevated)
                .border(1., p.border_subtle)
                .hover_border(p.border_strong)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.toggle_picker(PickerMenu::InlineEditModel, tx);
                })
                .child(
                    text(ie_model_label)
                        .font(ui_text(11., 400., 15.).mono())
                        .color(p.fg_secondary)
                        .max_w(160.)
                        .truncate(),
                )
                .child(glyph(&icons::CHEVRON_DOWN, p.fg_muted)),
        )
        .child(hint("Esc", p.fg_muted));
    card = card.child(header);

    let input_row = row()
        .w_full()
        .h(32.)
        .px(10.)
        .radius(10.)
        .border(1., p.border_subtle)
        .fill(p.canvas)
        .center_y()
        .gap(6.)
        .child(
            single_line_field(
                &s.inline_edit_input,
                ui_text(13., 400., 18.),
                "inline-edit-input",
                s.tr(
                    "输入改写要求，按 Enter 生成…",
                    "Describe the edit, Enter to run…",
                ),
                p,
                |s| &mut s.inline_edit_input,
            )
            .on_input_key(inline_edit_key),
        );
    card = card.child(input_row);

    if !ie.error.is_empty() {
        card = card.child(
            hint(&ie.error, p.advisor)
                .key("inline-edit-error")
                .wrap_anywhere(),
        );
    }

    if ie.replacement.is_some() {
        let diff_text = if ie.unified_diff.trim().is_empty() {
            s.tr("无文本变化", "No text changes").to_string()
        } else {
            ie.unified_diff.clone()
        };
        card = card.child(
            col()
                .key("inline-edit-diff")
                .w_full()
                .max_h(160.)
                .px(10.)
                .py(8.)
                .radius(10.)
                .fill(p.canvas)
                .border(1., p.border_subtle)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(diff_text)
                        .font(ui_text(12., 400., 17.).mono())
                        .color(p.fg_primary)
                        .wrap_anywhere()
                        .selectable(true)
                        .selection_color(p.accent.alpha(0.30)),
                ),
        );
    }

    let mut actions = row().w_full().center_y().gap(6.).child(el().grow(1.));
    actions = actions.child(
        files::button(p, "inline-edit-cancel-btn", s.tr("取消", "Cancel"))
            .on_press(|s: &mut DesktopState, tx: &mut Tx| s.cancel_inline_edit(Some(tx))),
    );
    if ie.replacement.is_some() {
        actions = actions.child(
            primary(p, s.tr("接受改写", "Accept"))
                .key("inline-edit-accept-btn")
                .on_press(|s: &mut DesktopState, tx: &mut Tx| s.accept_inline_edit(Some(tx))),
        );
    } else {
        let label = if ie.loading {
            s.tr("生成中…", "Generating…")
        } else {
            s.tr("生成改写", "Generate")
        };
        actions = actions.child(
            primary(p, label)
                .key("inline-edit-run-btn")
                .on_press(|s: &mut DesktopState| s.submit_inline_edit()),
        );
    }
    card = card.child(actions);
    Some(card)
}

fn single_line_field(
    edit: &TextEdit,
    style: TextStyle,
    key: impl Into<String>,
    placeholder: impl Into<String>,
    p: &Palette,
    on_edit: impl for<'a> Fn(&'a mut DesktopState) -> &'a mut TextEdit + 'static,
) -> El {
    let hint: String = placeholder.into();
    text_input(edit, style)
        .single_line()
        .align_y(Align::Center)
        .w_full()
        .h_full()
        .py(4.0)
        .key(key.into())
        .label(hint.clone())
        .placeholder(hint, p.fg_muted)
        .color(p.fg_primary)
        .caret_color(p.accent)
        .on_edit(on_edit)
}

#[allow(clippy::too_many_arguments)]
fn setting_row(
    key: &str,
    title: &str,
    desc: &str,
    control: El,
    divider: bool,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let mut wrap = col().key(key).w_full();
    if divider {
        wrap = wrap.child(el().w_full().h(1.0).fill(p.border_subtle));
    }
    let full_width_control = matches!(
        key,
        "mod-name" | "mod-sugg" | "prov-base-url" | "prov-api-key" | "app-theme-row"
    ) || key.starts_with("mcp-draft-name")
        || key.starts_with("mcp-draft-url")
        || key.starts_with("mcp-draft-cmd")
        || key.starts_with("mcp-draft-args")
        || key.starts_with("mcp-draft-caps");
    let stacked =
        (p.layout.width < 720.0 && !key.starts_with("provider-row-")) || full_width_control;
    let _ = style_sm_med;
    let labels = col()
        .min_w(0.)
        .gap(3.)
        .child(
            text(title.to_string())
                .font(ui_text(13.5, 500.0, 19.0))
                .color(p.fg_primary),
        )
        .child(
            text(desc.to_string())
                .wrap_anywhere()
                .font(style_xs)
                .color(p.fg_secondary),
        );
    let content = if stacked {
        col()
            .w_full()
            .px(16.)
            .py(14.)
            .gap(10.)
            .child(labels)
            .child(control)
    } else {
        row()
            .w_full()
            .px(16.)
            .py(14.)
            .gap(24.)
            .center_y()
            .child(labels.grow(1.))
            .child(control)
    };
    wrap.child(content)
}

fn setting_toggle(
    key: &str,
    on: bool,
    p: &Palette,
    on_press: impl Fn(&mut DesktopState, &mut Tx) + 'static,
) -> El {
    let pill = el()
        .key(key)
        .w(42.0)
        .h(24.0)
        .px(3.0)
        .py(3.0)
        .radius(999.0)
        .fill(if on { p.accent } else { p.elevated })
        .border(1.0, if on { p.accent } else { p.border_strong })
        .on_press(on_press);
    let knob = el()
        .w(18.0)
        .h(18.0)
        .radius(999.0)
        .fill(if on { Color::WHITE } else { p.fg_muted });
    pill.child(if on {
        row().w_full().center_y().child(el().grow(1.0)).child(knob)
    } else {
        row().w_full().center_y().child(knob)
    })
}

fn setting_dropdown_pill(
    key: &str,
    label: String,
    p: &Palette,
    style_sm: TextStyle,
    on_press: impl Fn(&mut DesktopState, &mut Tx) + 'static,
) -> El {
    let _ = style_sm;
    row()
        .key(key)
        .h(30.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .radius(999.0)
        .fill(p.elevated)
        .border(1.0, p.border_subtle)
        .hover_fill(p.hover)
        .hover_border(p.border_strong)
        .on_press(on_press)
        .child(
            text(label)
                .font(ui_text(12.5, 500.0, 18.0))
                .color(p.fg_primary),
        )
        .child(glyph(&icons::CHEVRON_DOWN, p.fg_muted))
}

fn build_settings_modal(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    const RADIUS: f32 = 18.;
    const BORDER: f32 = 1.;
    let sp = settings_palette(p);
    let p = &sp;
    let modal_w = (p.layout.width - 96.).clamp(320., 1040.);
    let _ = style_sm_med;
    col()
        .key("settings-modal-backdrop")
        .modal(false, |s: &mut DesktopState| s.leave_settings())
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .center()
        .px(((p.layout.width - modal_w) / 2.).max(12.))
        .py(24.)
        .child(with_backdrop_blur(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .fill(Color::BLACK.alpha(0.64))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.leave_settings();
                }),
            p,
            8.,
        ))
        .child(
            col()
                .key("settings-modal")
                .w(modal_w)
                .h_full()
                .max_h(1440.)
                .min_h(0.)
                .radius(RADIUS)
                .border(BORDER, p.border_strong)
                .border_layout()
                .fill(p.canvas)
                .shadow(28., 72., Color::BLACK.alpha(0.55))
                // 卡片自己吞掉空白处点击，避免穿透到后面的遮罩把弹窗关掉。
                .on_press(|_: &mut DesktopState, _: &mut Tx| {})
                // 只裁切弹窗内容，保留外层的边框和阴影。
                .child(
                    col()
                        .w_full()
                        .grow(1.)
                        .min_h(0.)
                        .clip_rounded(RADIUS - BORDER)
                        .child(build_settings_page(
                            s,
                            p,
                            style_xs,
                            style_sm,
                            style_sm_med,
                            modal_w - 2. * BORDER,
                        )),
                ),
        )
}

fn settings_group_title(label: &str, p: &Palette) -> El {
    el().w_full().pt(10.).child(
        text(label.to_string())
            .font(ui_text(13.5, 600.0, 19.0))
            .color(p.fg_primary),
    )
}

fn build_settings_page(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    container_w: f32,
) -> El {
    let sp = settings_palette(p);
    let p = &sp;
    let q = s.settings_search_input.text.trim().to_ascii_lowercase();
    let narrow = container_w < 700.;
    let heading = match s.settings_section {
        SettingsSection::Preferences => s.tr("偏好设置", "Preferences"),
        SettingsSection::Appearance => s.tr("外观与语言", "Appearance"),
        SettingsSection::Shortcuts => s.tr("快捷键", "Shortcuts"),
        SettingsSection::Providers => s.tr("服务商与密钥", "Providers & keys"),
        SettingsSection::Models => s.tr("模型", "Models"),
        SettingsSection::Plugins => s.tr("插件", "Plugins"),
        SettingsSection::Extensions => s.tr("扩展与 MCP", "Extensions & MCP"),
        SettingsSection::Security => s.tr("安全与信任", "Security & trust"),
        SettingsSection::Server => s.tr("连接与远程", "Connection & SSH"),
        SettingsSection::About => s.tr("关于 Harnix", "About Harnix"),
    };
    let groups: [(&str, &[SettingsSection]); 3] = [
        (
            s.tr("通用", "GENERAL"),
            &[
                SettingsSection::Preferences,
                SettingsSection::Appearance,
                SettingsSection::Shortcuts,
            ],
        ),
        (
            s.tr("智能体", "AGENT"),
            &[
                SettingsSection::Models,
                SettingsSection::Extensions,
                SettingsSection::Plugins,
            ],
        ),
        (
            s.tr("系统", "SYSTEM"),
            &[
                SettingsSection::Security,
                SettingsSection::Server,
                SettingsSection::About,
            ],
        ),
    ];
    let mut nav = if narrow {
        row()
            .key("settings-nav")
            .w_full()
            .h(38.)
            .gap(4.)
            .scroll_x()
            .center_y()
    } else {
        scroll_column("settings-nav").gap(0.)
    };
    for (group_label, sections) in groups {
        let mut visible = Vec::new();
        for section in sections {
            if *section == SettingsSection::Plugins && !s.show_distribution() {
                continue;
            }
            let (icon, label) = match section {
                SettingsSection::Models => (&icons::BRANCH, s.tr("模型", "Models")),
                SettingsSection::Plugins => (&icons::SERVER, s.tr("插件", "Plugins")),
                SettingsSection::Extensions => {
                    (&icons::SERVER, s.tr("扩展与 MCP", "Extensions & MCP"))
                }
                SettingsSection::Security => {
                    (&icons::SHIELD, s.tr("安全与信任", "Security & trust"))
                }
                SettingsSection::Server => {
                    (&icons::TERMINAL, s.tr("连接与远程", "Connection & SSH"))
                }
                SettingsSection::Appearance => (&icons::SUN, s.tr("外观与语言", "Appearance")),
                SettingsSection::Providers => {
                    (&icons::KEY, s.tr("服务商与密钥", "Providers & keys"))
                }
                SettingsSection::Preferences => (&icons::SETTINGS, s.tr("偏好设置", "Preferences")),
                SettingsSection::Shortcuts => (&icons::ZAP, s.tr("快捷键", "Shortcuts")),
                SettingsSection::About => (&icons::INFO, s.tr("关于 Harnix", "About Harnix")),
            };
            if !q.is_empty()
                && ![label, section.title(), section.subtitle()]
                    .iter()
                    .any(|x| x.to_lowercase().contains(&q))
            {
                continue;
            }
            visible.push((*section, icon, label));
        }
        if visible.is_empty() {
            continue;
        }
        if !narrow {
            nav = nav.child(
                row().w_full().h(30.).px(10.).center_y().child(
                    text(group_label.to_string())
                        .font(ui_text(11.0, 600.0, 14.0))
                        .color(p.fg_muted),
                ),
            );
        }
        for (section, icon, label) in visible {
            let active = s.settings_section == section;
            let color = if active { p.fg_primary } else { p.fg_secondary };
            let mut item = row()
                .key(format!("settings-nav-{}", section.title()))
                .h(34.)
                .px(10.)
                .gap(10.)
                .center_y()
                .radius(8.)
                .hover_fill(p.hover)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.close_picker(None);
                    s.blur_text_inputs(Some(tx));
                    s.settings_section = section;
                    if section == SettingsSection::Plugins {
                        s.list_management();
                        s.refresh_plugin_edits();
                    }
                })
                .child(glyph(icon, color))
                .child(
                    text(label.to_string())
                        .font(ui_text(13., if active { 500. } else { 400. }, 18.))
                        .color(color),
                );
            if active {
                item = item.fill(p.overlay);
            }
            if !narrow {
                item = item.w_full();
            }
            nav = nav.child(item);
        }
    }
    let search = row()
        .key("settings-search-box")
        .w_full()
        .h(34.)
        .px(10.)
        .gap(8.)
        .center_y()
        .radius(10.)
        .fill(p.elevated)
        .border(1., p.border_subtle)
        .child(glyph(&icons::SEARCH, p.fg_muted))
        .child(el().grow(1.).min_w(0.).h_full().child(single_line_field(
            &s.settings_search_input,
            style_sm,
            "settings-search-input",
            s.tr("搜索设置", "Find settings"),
            p,
            |s| &mut s.settings_search_input,
        )));
    let sidebar = if narrow {
        col()
            .w_full()
            .px(12.)
            .py(10.)
            .gap(6.)
            .fill(settings_sidebar_bg(p))
            .child(search)
            .child(nav)
    } else {
        col()
            .key("settings-sidebar")
            .w(232.)
            .h_full()
            .px(12.)
            .py(14.)
            .gap(12.)
            .fill(settings_sidebar_bg(p))
            .child(search)
            .child(nav)
            .child(
                row()
                    .key("settings-workspace-footer")
                    .w_full()
                    .px(8.)
                    .py(8.)
                    .gap(10.)
                    .center_y()
                    .radius(10.)
                    .child(
                        el().w(30.)
                            .h(30.)
                            .radius(15.)
                            .center()
                            .fill(p.accent_soft)
                            .border(1., p.accent.alpha(0.35))
                            .child(glyph(&icons::FOLDER, p.accent)),
                    )
                    .child(
                        col()
                            .grow(1.)
                            .min_w(0.)
                            .gap(1.)
                            .child(
                                text(s.project())
                                    .font(ui_text(12.5, 500., 17.))
                                    .color(p.fg_primary)
                                    .truncate(),
                            )
                            .child(
                                text(if s.snapshot.is_remote {
                                    format!(
                                        "{} · {}",
                                        s.tr("远程工作区", "Remote workspace"),
                                        s.host()
                                    )
                                } else {
                                    s.tr("本机工作区", "Local workspace").to_string()
                                })
                                .font(style_xs)
                                .color(p.fg_muted)
                                .truncate(),
                            ),
                    ),
            )
    };
    let close = el()
        .key("settings-close-btn")
        .w(30.)
        .h(30.)
        .center()
        .radius(8.)
        .hover_fill(p.hover)
        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
            s.blur_text_inputs(Some(tx));
            s.leave_settings();
        })
        .child(glyph(&icons::CLOSE, p.fg_secondary));
    let page_px = if narrow { 20. } else { 36. };
    let header = row()
        .key("settings-modal-header")
        .w_full()
        .px(page_px)
        .pt(if narrow { 16. } else { 24. })
        .pb(10.)
        .gap(12.)
        .center_y()
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(4.)
                .child(
                    text(heading.to_string())
                        .font(ui_text(22., 600., 28.))
                        .color(p.fg_primary),
                )
                .child(
                    text(s.settings_section.subtitle().to_string())
                        .font(ui_text(12.5, 400., 18.))
                        .color(p.fg_secondary)
                        .wrap(),
                ),
        )
        .child(kbd(p, "Esc"))
        .child(close);
    let mut content = (if narrow {
        col().w_full()
    } else {
        col().h_full()
    })
    .key(format!("settings-content-{:?}", s.settings_section))
    .grow(1.)
    .min_w(0.)
    .min_h(0.)
    .px(page_px)
    .pt(4.)
    .pb(32.)
    .gap(14.)
    .scroll(ScrollSpec {
        stick_bottom: false,
    });

    match s.settings_section {
        SettingsSection::Preferences => {
            let mode_label = match s.agent_exec_mode.as_str() {
                "plan" => "规划",
                "advisor" => "询问审核",
                "full" => "完全放行",
                _ => "自动判断",
            };
            let card = col()
                .key("settings-pref-card")
                .w_full()
                .px(0.0)
                .py(4.0)
                .radius(12.0)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "pref-exec-mode",
                    "默认执行权限",
                    "询问审核：写入与敏感命令先确认；自动判断（默认）：常规操作自动放行、高危操作确认；完全放行：直接放行全部命令与改动",
                    setting_dropdown_pill(
                        "settings-exec-mode-pill",
                        mode_label.to_string(),
                        p,
                        style_sm,
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.toggle_picker(PickerMenu::SettingsExecMode, tx);
                        },
                    ),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "pref-role",
                    "默认助手角色",
                    "新建对话时默认使用的助手角色",
                    setting_dropdown_pill(
                        "settings-role-pill",
                        s.agent_role.clone(),
                        p,
                        style_sm,
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.toggle_picker(PickerMenu::SettingsDefaultRole, tx);
                        },
                    ),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "pref-git-signoff",
                    "Git 提交自动附带签署信息 (-s)",
                    "提交代码时自动在末尾添加 Signed-off-by 签署行",
                    setting_toggle(
                        "settings-signoff-toggle",
                        s.git_signoff,
                        p,
                        |s: &mut DesktopState, _tx: &mut Tx| {
                            s.git_signoff = !s.git_signoff;
                        },
                    ),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "pref-drawer-open",
                    "默认展开右侧工作区面板",
                    "控制工作台是否展开右侧文件、改动审阅、终端与传输面板",
                    setting_toggle(
                        "settings-drawer-toggle",
                        s.drawer_open,
                        p,
                        |s: &mut DesktopState, _tx: &mut Tx| {
                            s.drawer_open = !s.drawer_open;
                        },
                    ),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content.child(settings_group_title("通用", p)).child(card);
        }
        SettingsSection::Appearance => {
            let lang_label = match s.locale {
                Locale::ZhCn => "简体中文",
                Locale::EnUs => "English",
            };
            let dark_active = s.theme_kind == ThemeKind::Dark;
            let theme_cards = row()
                .w_full()
                .gap(12.0)
                .flex_wrap()
                .child(
                    el().key("settings-theme-dark")
                        .grow(1.0)
                        .min_w(200.0)
                        .px(14.0)
                        .py(12.0)
                        .radius(12.0)
                        .fill(if dark_active { p.accent_soft } else { p.canvas })
                        .border(
                            1.5,
                            if dark_active {
                                p.accent
                            } else {
                                p.border_subtle
                            },
                        )
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.theme_kind = ThemeKind::Dark;
                        })
                        .child(
                            row()
                                .w_full()
                                .gap(12.0)
                                .center_y()
                                .child(
                                    el().w(36.0)
                                        .h(36.0)
                                        .radius(10.0)
                                        .center()
                                        .fill(Color::srgb_u8(0x1E, 0x1E, 0x1E))
                                        .border(1.0, p.border_subtle)
                                        .child(
                                            col()
                                                .gap(3.0)
                                                .child(
                                                    el().w(16.0)
                                                        .h(3.0)
                                                        .radius(1.5)
                                                        .fill(Color::srgb_u8(0xE8, 0xE8, 0xE6)),
                                                )
                                                .child(
                                                    el().w(11.0)
                                                        .h(3.0)
                                                        .radius(1.5)
                                                        .fill(Color::srgb_u8(0x77, 0x77, 0x75)),
                                                ),
                                        ),
                                )
                                .child(
                                    col()
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .gap(2.0)
                                        .child(
                                            text("深色")
                                                .font(ui_text(13.5, 500.0, 19.0))
                                                .color(p.fg_primary),
                                        )
                                        .child(
                                            text("近黑背景与中性灰，适合长时间编码")
                                                .font(style_xs)
                                                .color(p.fg_secondary)
                                                .wrap(),
                                        ),
                                )
                                .child(
                                    el().w(18.0)
                                        .h(18.0)
                                        .radius(9.0)
                                        .center()
                                        .border(
                                            1.5,
                                            if dark_active {
                                                p.accent
                                            } else {
                                                p.border_strong
                                            },
                                        )
                                        .child(if dark_active {
                                            el().w(8.0).h(8.0).radius(4.0).fill(p.accent)
                                        } else {
                                            el().w(8.0).h(8.0)
                                        }),
                                ),
                        ),
                )
                .child(
                    el().key("settings-theme-light")
                        .grow(1.0)
                        .min_w(200.0)
                        .px(14.0)
                        .py(12.0)
                        .radius(12.0)
                        .fill(if !dark_active {
                            p.accent_soft
                        } else {
                            p.canvas
                        })
                        .border(
                            1.5,
                            if !dark_active {
                                p.accent
                            } else {
                                p.border_subtle
                            },
                        )
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.theme_kind = ThemeKind::Light;
                        })
                        .child(
                            row()
                                .w_full()
                                .gap(12.0)
                                .center_y()
                                .child(
                                    el().w(36.0)
                                        .h(36.0)
                                        .radius(10.0)
                                        .center()
                                        .fill(Color::srgb_u8(0xF2, 0xF2, 0xF0))
                                        .border(1.0, p.border_subtle)
                                        .child(
                                            col()
                                                .gap(3.0)
                                                .child(
                                                    el().w(16.0)
                                                        .h(3.0)
                                                        .radius(1.5)
                                                        .fill(Color::srgb_u8(0x2A, 0x2A, 0x28)),
                                                )
                                                .child(
                                                    el().w(11.0)
                                                        .h(3.0)
                                                        .radius(1.5)
                                                        .fill(Color::srgb_u8(0xA0, 0xA0, 0x9C)),
                                                ),
                                        ),
                                )
                                .child(
                                    col()
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .gap(2.0)
                                        .child(
                                            text("浅色")
                                                .font(ui_text(13.5, 500.0, 19.0))
                                                .color(p.fg_primary),
                                        )
                                        .child(
                                            text("清爽浅灰与白色卡片，适合明亮环境")
                                                .font(style_xs)
                                                .color(p.fg_secondary)
                                                .wrap(),
                                        ),
                                )
                                .child(
                                    el().w(18.0)
                                        .h(18.0)
                                        .radius(9.0)
                                        .center()
                                        .border(
                                            1.5,
                                            if !dark_active {
                                                p.accent
                                            } else {
                                                p.border_strong
                                            },
                                        )
                                        .child(if !dark_active {
                                            el().w(8.0).h(8.0).radius(4.0).fill(p.accent)
                                        } else {
                                            el().w(8.0).h(8.0)
                                        }),
                                ),
                        ),
                );

            let card = col()
                .key("settings-appearance-card")
                .w_full()
                .px(0.0)
                .py(4.0)
                .radius(12.0)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "pref-lang",
                    s.tr("界面语言", "Language"),
                    "简体中文 / English",
                    setting_dropdown_pill(
                        "settings-locale-pill",
                        lang_label.to_string(),
                        p,
                        style_sm,
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.toggle_picker(PickerMenu::SettingsLocale, tx);
                        },
                    ),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "app-theme-row",
                    "界面外观主题",
                    "切换高对比深色或清爽浅色工作台配色",
                    theme_cards,
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "app-layout-reset",
                    "重置分栏宽度",
                    "将左侧导航与右侧工作区恢复为默认宽度",
                    el().key("settings-reset-layout-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_strong)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            let layout = ThemeTokens::for_kind(s.theme_kind).layout;
                            s.left_rail_width = layout.left_rail_default;
                            s.drawer_wide = false;
                            s.drawer_manual = false;
                            s.tree_width = 210.;
                            s.drawer_width = layout.drawer_default;
                            s.status_notice = "已恢复默认左右面板宽度".to_string();
                        })
                        .child(text("恢复默认").font(style_xs).color(p.fg_primary)),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(settings_group_title("外观与布局", p))
                .child(card);
        }
        SettingsSection::Shortcuts => {
            content = content.child(conversation::shortcuts(s, p));
        }
        SettingsSection::Providers | SettingsSection::Models => {
            content = content.child(model_settings::view(s, p, style_xs, style_sm, style_sm_med));
        }
        SettingsSection::Plugins => {
            if s.show_distribution() {
                content = content.child(plugin_settings::build_plugin_settings(s, p));
            }
        }
        SettingsSection::Extensions => {
            if s.mcp_servers.is_empty() {
                content = content.child(
                    el().key("mcp-empty-card")
                        .w_full()
                        .px(16.0)
                        .py(18.0)
                        .radius(12.0)
                        .fill(p.panel)
                        .border(1.0, p.border_subtle)
                        .child(
                            text(s.tr(
                                "尚未添加外部工具扩展（MCP），可点击下方按钮新增。",
                                "No MCP extensions added yet.",
                            ))
                            .wrap()
                            .font(style_xs)
                            .color(p.fg_secondary),
                        ),
                );
            } else {
                for srv in &s.mcp_servers {
                    let badge_color = match srv.status.as_str() {
                        "running" => p.safe,
                        "untrusted" | "fingerprint_changed" => p.advisor,
                        "circuit_open" | "error" => p.danger,
                        _ => p.fg_muted,
                    };
                    let fp_short: String = srv.fingerprint.chars().take(12).collect();
                    let srv_name_trust = srv.name.clone();
                    let srv_name_toggle = srv.name.clone();
                    let srv_name_revoke = srv.name.clone();
                    let srv_name_del = srv.name.clone();
                    let srv_scope_del = srv.scope.clone();
                    let next_enabled = !srv.enabled;

                    let mut actions = row().w_full().flex_wrap().gap(6.0);
                    if !srv.trusted
                        || srv.status == "fingerprint_changed"
                        || srv.status == "circuit_open"
                    {
                        actions = actions.child(
                            el().key(format!("mcp-trust-{}", srv.name))
                                .disabled(!s.whole_workspace())
                                .px(10.0)
                                .py(6.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.blue)
                                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                    s.blur_text_inputs(Some(tx));
                                    if s.whole_workspace()
                                        && let Some(client) = &s.client
                                    {
                                        client.request_agent_mcp_trust(AgentMcpTrustReq {
                                            workspace_root: s.workspace_root_str(),
                                            name: srv_name_trust.clone(),
                                            trusted: true,
                                            enabled: true,
                                            is_trusted_input: true,
                                        });
                                    }
                                })
                                .child(text("信任并启用").font(style_xs).color(Color::WHITE)),
                        );
                    } else {
                        actions = actions
                            .child(
                                el().key(format!("mcp-toggle-{}", srv.name))
                                    .disabled(!s.whole_workspace())
                                    .px(10.0)
                                    .py(6.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.elevated)
                                    .border(1.0, p.border_subtle)
                                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                        s.blur_text_inputs(Some(tx));
                                        if s.whole_workspace()
                                            && let Some(client) = &s.client
                                        {
                                            client.request_agent_mcp_trust(AgentMcpTrustReq {
                                                workspace_root: s.workspace_root_str(),
                                                name: srv_name_toggle.clone(),
                                                trusted: true,
                                                enabled: next_enabled,
                                                is_trusted_input: true,
                                            });
                                        }
                                    })
                                    .child(
                                        text(if srv.enabled { "停用" } else { "启用" })
                                            .font(style_xs)
                                            .color(p.fg_primary),
                                    ),
                            )
                            .child(
                                el().key(format!("mcp-revoke-{}", srv.name))
                                    .disabled(!s.whole_workspace())
                                    .px(10.0)
                                    .py(6.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.elevated)
                                    .border(1.0, p.border_subtle)
                                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                        s.blur_text_inputs(Some(tx));
                                        if s.whole_workspace()
                                            && let Some(client) = &s.client
                                        {
                                            client.request_agent_mcp_trust(AgentMcpTrustReq {
                                                workspace_root: s.workspace_root_str(),
                                                name: srv_name_revoke.clone(),
                                                trusted: false,
                                                enabled: false,
                                                is_trusted_input: true,
                                            });
                                        }
                                    })
                                    .child(text("撤销信任").font(style_xs).color(p.advisor)),
                            );
                    }
                    if srv.scope != "plugin" {
                        actions = actions.child(
                            el().key(format!("mcp-del-{}", srv.name))
                                .disabled(!s.whole_workspace())
                                .px(10.0)
                                .py(6.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.elevated)
                                .border(1.0, p.border_subtle)
                                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                    s.blur_text_inputs(Some(tx));
                                    if s.whole_workspace()
                                        && let Some(client) = &s.client
                                    {
                                        client.request_agent_mcp_delete(
                                            s.workspace_root_str(),
                                            srv_scope_del.clone(),
                                            srv_name_del.clone(),
                                        );
                                    }
                                })
                                .child(text("删除").font(style_xs).color(p.danger)),
                        );
                    }
                    let status = match srv.status.as_str() {
                        "running" => s.tr("已启用", "Enabled"),
                        "blocked" => s.tr("缺少插件权限", "Plugin access denied"),
                        "untrusted" => s.tr("待确认信任", "Trust required"),
                        "fingerprint_changed" => s.tr("配置已变化", "Config changed"),
                        "circuit_open" => s.tr("已暂停保护", "Paused"),
                        _ => srv.status.as_str(),
                    };
                    let scope = if srv.scope == "plugin" {
                        s.tr("插件清单", "Plugin manifest")
                    } else if srv.scope == "project" {
                        ".harnix/mcp.json"
                    } else {
                        "mcp.json"
                    };
                    let mut card = col()
                        .key(format!("mcp-card-{}", srv.name))
                        .w_full()
                        .px(12.)
                        .py(10.)
                        .gap(8.)
                        .radius(12.)
                        .fill(p.panel)
                        .border(
                            1.,
                            if srv.trusted {
                                p.border_subtle
                            } else {
                                badge_color.alpha(0.5)
                            },
                        )
                        .child(
                            row()
                                .w_full()
                                .center_y()
                                .flex_wrap()
                                .gap(6.)
                                .child(glyph(&icons::SERVER, p.fg_secondary))
                                .child(small(srv.name.clone(), p.fg_primary).wrap_anywhere())
                                .child(
                                    hint(scope, p.fg_secondary)
                                        .px(7.)
                                        .py(2.)
                                        .fill(p.canvas)
                                        .radius(999.),
                                )
                                .child(el().grow(1.))
                                .child(badge(p, status, badge_color)),
                        )
                        .child(
                            el().w_full()
                                .px(9.)
                                .py(7.)
                                .fill(p.canvas)
                                .radius(8.)
                                .border(1., p.border_subtle)
                                .child(
                                    text(srv.command_preview.clone())
                                        .font(style_xs.mono())
                                        .color(p.fg_secondary)
                                        .wrap_anywhere(),
                                ),
                        );
                    let info = |title: &str, values: Vec<String>| {
                        let mut details = col().grow(1.).min_w(0.).gap(4.);
                        for value in values {
                            details = details.child(
                                text(value)
                                    .font(style_xs.mono())
                                    .color(p.fg_secondary)
                                    .wrap_anywhere(),
                            );
                        }
                        row()
                            .w_full()
                            .gap(6.)
                            .child(hint(title, p.fg_muted).w(56.))
                            .child(details)
                    };
                    card = card
                        .child(info(
                            s.tr("方式", "Mode"),
                            vec![
                                if srv.transport == "http" {
                                    s.tr("远程地址", "Remote URL")
                                } else {
                                    s.tr("本地程序", "Local program")
                                }
                                .into(),
                            ],
                        ))
                        .child(info(s.tr("指纹", "Digest"), vec![fp_short]))
                        .child(info(
                            s.tr("权限", "Access"),
                            vec![
                                srv.capabilities.join(" · "),
                                if srv.allow_network {
                                    s.tr("声明允许联网", "Network requested")
                                } else {
                                    s.tr("默认无网", "Offline")
                                }
                                .into(),
                            ],
                        ));
                    if !srv.tools.is_empty() {
                        card = card.child(info(
                            s.tr("工具", "Tools"),
                            srv.tools
                                .iter()
                                .map(|t| t.namespaced_name.clone())
                                .collect(),
                        ));
                    }
                    if !srv.resources.is_empty() || !srv.resource_templates.is_empty() {
                        let mut items: Vec<String> = srv
                            .resources
                            .iter()
                            .map(|r| format!("{} ({})", r.name, r.uri))
                            .collect();
                        for tpl in &srv.resource_templates {
                            items.push(format!("{} ({})", tpl.name, tpl.uri_template));
                        }
                        card = card.child(info(s.tr("可访问内容", "Content"), items));
                    }
                    if !srv.prompts.is_empty() {
                        card = card.child(info(
                            s.tr("快捷模板", "Templates"),
                            srv.prompts.iter().map(|pt| pt.name.clone()).collect(),
                        ));
                    }
                    if !srv.last_error.is_empty() {
                        card = card.child(hint(srv.last_error.clone(), p.danger).wrap_anywhere());
                    } else if !srv.trusted {
                        card = card.child(
                            hint(
                                s.tr(
                                    "请核对指纹和来源后再信任并启用。",
                                    "Verify the source and fingerprint before enabling.",
                                ),
                                p.advisor,
                            )
                            .wrap(),
                        );
                    }
                    content = content.child(card.child(actions));
                }
            }
            content = content.child(
                row()
                    .gap(8.)
                    .center_y()
                    .child(
                        row()
                            .key("mcp-add-btn")
                            .h(26.)
                            .px(10.)
                            .gap(6.)
                            .center_y()
                            .radius(999.)
                            .border(1., p.border_subtle)
                            .hover_fill(p.hover)
                            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.mcp_form_open = !s.mcp_form_open;
                            })
                            .child(glyph(
                                if s.mcp_form_open {
                                    &icons::CLOSE
                                } else {
                                    &icons::PLUS
                                },
                                p.fg_secondary,
                            ))
                            .child(hint(
                                if s.mcp_form_open {
                                    s.tr("收起表单", "Close form")
                                } else {
                                    s.tr("添加扩展服务…", "Add extension…")
                                },
                                p.fg_primary,
                            )),
                    )
                    .child(
                        tool(
                            p,
                            "mcp-refresh-btn",
                            s.tr("刷新列表", "Refresh"),
                            &icons::REFRESH,
                        )
                        .on_press(|s: &mut DesktopState| s.trigger_agent_mcp_list()),
                    ),
            );
            if s.mcp_form_open {
                let scope_row = row()
                    .gap(8.0)
                    .child(
                        el().key("mcp-scope-project")
                            .px(10.0)
                            .py(6.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(if s.mcp_draft_scope == "project" {
                                p.elevated
                            } else {
                                p.canvas
                            })
                            .border(
                                1.0,
                                if s.mcp_draft_scope == "project" {
                                    p.accent
                                } else {
                                    p.border_subtle
                                },
                            )
                            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.mcp_draft_scope = "project".to_string();
                            })
                            .child(text("当前项目").font(style_xs).color(p.fg_primary)),
                    )
                    .child(
                        el().key("mcp-scope-user")
                            .px(10.0)
                            .py(6.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(if s.mcp_draft_scope == "user" {
                                p.elevated
                            } else {
                                p.canvas
                            })
                            .border(
                                1.0,
                                if s.mcp_draft_scope == "user" {
                                    p.accent
                                } else {
                                    p.border_subtle
                                },
                            )
                            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.mcp_draft_scope = "user".to_string();
                            })
                            .child(text("全局用户").font(style_xs).color(p.fg_primary)),
                    );

                let transport_row = row()
                    .gap(8.0)
                    .child(
                        el().key("mcp-transport-stdio")
                            .px(10.0)
                            .py(6.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(if s.mcp_draft_transport != "http" {
                                p.elevated
                            } else {
                                p.canvas
                            })
                            .border(
                                1.0,
                                if s.mcp_draft_transport != "http" {
                                    p.accent
                                } else {
                                    p.border_subtle
                                },
                            )
                            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.mcp_draft_transport = "stdio".to_string();
                            })
                            .child(text("本地程序").font(style_xs).color(p.fg_primary)),
                    )
                    .child(
                        el().key("mcp-transport-http")
                            .px(10.0)
                            .py(6.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(if s.mcp_draft_transport == "http" {
                                p.elevated
                            } else {
                                p.canvas
                            })
                            .border(
                                1.0,
                                if s.mcp_draft_transport == "http" {
                                    p.accent
                                } else {
                                    p.border_subtle
                                },
                            )
                            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.mcp_draft_transport = "http".to_string();
                            })
                            .child(text("远程地址").font(style_xs).color(p.fg_primary)),
                    );

                let is_http = s.mcp_draft_transport == "http";
                let mut add_card = col()
                    .key("mcp-add-card")
                    .w_full()
                    .px(0.0)
                    .py(4.0)
                    .radius(12.0)
                    .fill(p.panel)
                    .border(1.0, p.border_subtle)
                    .child(setting_row(
                        "mcp-draft-scope",
                        "生效范围",
                        "选择仅对当前项目生效，或对所有项目全局生效",
                        scope_row,
                        false,
                        p,
                        style_xs,
                        style_sm_med,
                    ))
                    .child(setting_row(
                        "mcp-draft-transport",
                        "连接方式",
                        "选择启动本地程序或连接远程服务地址",
                        transport_row,
                        true,
                        p,
                        style_xs,
                        style_sm_med,
                    ))
                    .child(setting_row(
                        "mcp-draft-name-row",
                        "服务名称",
                        "扩展的唯一名称，用于区分不同服务提供的功能",
                        el().w_full()
                            .h(30.0)
                            .px(10.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.canvas)
                            .border(1.0, p.border_subtle)
                            .child(single_line_field(
                                &s.mcp_draft_name,
                                style_sm,
                                "mcp-draft-name-input",
                                "demo",
                                p,
                                |s: &mut DesktopState| &mut s.mcp_draft_name,
                            )),
                        true,
                        p,
                        style_xs,
                        style_sm_med,
                    ));
                if is_http {
                    add_card = add_card.child(setting_row(
                        "mcp-draft-url-row",
                        "服务地址",
                        "填写可访问的 HTTP 或 HTTPS 地址，连接前需手动确认信任",
                        el().w_full()
                            .h(30.0)
                            .px(10.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.canvas)
                            .border(1.0, p.border_subtle)
                            .child(single_line_field(
                                &s.mcp_draft_url,
                                style_sm,
                                "mcp-draft-url-input",
                                "https://example.com/mcp",
                                p,
                                |s: &mut DesktopState| &mut s.mcp_draft_url,
                            )),
                        true,
                        p,
                        style_xs,
                        style_sm_med,
                    ));
                } else {
                    add_card = add_card
                        .child(setting_row(
                            "mcp-draft-cmd-row",
                            "启动命令",
                            "要运行的程序路径或命令名（自动隐藏敏感环境变量）",
                            el().w_full()
                                .h(30.0)
                                .px(10.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_subtle)
                                .child(single_line_field(
                                    &s.mcp_draft_command,
                                    style_sm,
                                    "mcp-draft-cmd-input",
                                    "npx / uvx / /bin/sh",
                                    p,
                                    |s: &mut DesktopState| &mut s.mcp_draft_command,
                                )),
                            true,
                            p,
                            style_xs,
                            style_sm_med,
                        ))
                        .child(setting_row(
                            "mcp-draft-args-row",
                            "启动参数",
                            "以空格分隔的参数列表",
                            el().w_full()
                                .h(30.0)
                                .px(10.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_subtle)
                                .child(single_line_field(
                                    &s.mcp_draft_args,
                                    style_sm,
                                    "mcp-draft-args-input",
                                    "-y @modelcontextprotocol/server-...",
                                    p,
                                    |s: &mut DesktopState| &mut s.mcp_draft_args,
                                )),
                            true,
                            p,
                            style_xs,
                            style_sm_med,
                        ));
                }
                let add_card = add_card
                    .child(setting_row(
                        "mcp-draft-caps-row",
                        "权限说明",
                        "以逗号分隔该扩展所需权限，添加后需确认信任才会启动",
                        el().w_full()
                            .h(30.0)
                            .px(10.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.canvas)
                            .border(1.0, p.border_subtle)
                            .child(single_line_field(
                                &s.mcp_draft_capabilities,
                                style_sm,
                                "mcp-draft-caps-input",
                                "tools.read,resources.read,prompts.read",
                                p,
                                |s: &mut DesktopState| &mut s.mcp_draft_capabilities,
                            )),
                        true,
                        p,
                        style_xs,
                        style_sm_med,
                    ))
                    .child(setting_row(
                        "mcp-draft-save-row",
                        "保存扩展配置",
                        "保存后默认处于未启用状态，确认信任后才会运行",
                        el().key("mcp-draft-save-btn")
                            .px(12.0)
                            .py(6.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.blue)
                            .hover_fill(c(p.tokens.colors.action.primary_hover))
                            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.trigger_agent_mcp_upsert();
                            })
                            .child(text("保存配置").font(style_xs).color(Color::WHITE)),
                        true,
                        p,
                        style_xs,
                        style_sm_med,
                    ));

                content = content
                    .child(
                        text("新增 / 更新 MCP 服务")
                            .font(style_sm_med)
                            .color(p.fg_primary),
                    )
                    .child(add_card);
            }
            let mut audit = col()
                .w_full()
                .px(11.)
                .py(10.)
                .gap(7.)
                .radius(8.)
                .fill(p.panel)
                .border(1., p.border_subtle)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .child(small(
                            s.tr("工具操作记录", "Tool activity log"),
                            p.fg_primary,
                        ))
                        .child(el().grow(1.))
                        .child(
                            tool(
                                p,
                                "settings-mcp-audit",
                                s.tr("校验记录完整性", "Verify log"),
                                &icons::SHIELD_CHECK,
                            )
                            .on_press(|s: &mut DesktopState| {
                                s.execute_command("agent.audit_verify", None)
                            }),
                        ),
                );
            if let Some(report) = &s.agent_audit_report {
                audit = audit.child(
                    hint(
                        report.summary.clone(),
                        if report.ok { p.safe } else { p.danger },
                    )
                    .wrap_anywhere(),
                );
            } else if let Some(status) = &s.agent_status {
                audit = audit.child(hint(
                    format!(
                        "{} #{:04}",
                        s.tr("最新记录", "Latest entry"),
                        status.audit_head_seq
                    ),
                    p.fg_muted,
                ));
            }
            content = content.child(audit);
        }
        SettingsSection::Security => {
            let (trusted, trust_desc) = if let Some(cfg) = &s.config_inspect {
                let desc = if cfg.trusted {
                    "已允许加载项目语言服务、构建脚本与宏扩展"
                } else {
                    "受限模式：已禁用项目自动执行的构建脚本与宏扩展"
                };
                (cfg.trusted, desc)
            } else {
                (false, "正在读取当前项目安全配置…")
            };

            let card = col()
                .key("settings-security-card")
                .w_full()
                .px(0.0)
                .py(4.0)
                .radius(12.0)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "sec-trust",
                    "信任当前项目",
                    trust_desc,
                    setting_toggle(
                        "settings-toggle-trust-btn",
                        trusted,
                        p,
                        move |s: &mut DesktopState, _tx: &mut Tx| {
                            let next = !trusted;
                            s.trigger_config_inspect(Some((next, next, next)));
                        },
                    ),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "sec-audit",
                    "校验操作记录完整性",
                    "检查本机安全操作日志是否完整、未被篡改",
                    el().key("settings-audit-verify-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_strong)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.leave_settings();
                            s.execute_command("agent.audit_verify", None);
                        })
                        .child(text("立即校验").font(style_xs).color(p.fg_primary)),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(settings_group_title("项目信任与操作记录", p))
                .child(card);
        }
        SettingsSection::Server => {
            let rtt_str = s
                .snapshot
                .last_ping_rtt_ms
                .map_or_else(|| "-".to_string(), |ms| format!("{ms:.2} ms"));
            let card = col()
                .key("settings-server-card")
                .w_full()
                .px(0.0)
                .py(4.0)
                .radius(12.0)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "srv-ping",
                    "后台引擎连接状态",
                    &format!("状态: {} · 响应延迟 {rtt_str}", s.snapshot.status_label),
                    el().key("settings-ping-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.blue)
                        .hover_fill(c(p.tokens.colors.action.primary_hover))
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            if let Some(client) = &s.client {
                                s.pending_ping = true;
                                client.request_ping();
                                tx.wake_after(Duration::from_millis(20));
                            }
                        })
                        .child(text("检测连接").font(style_xs).color(Color::WHITE)),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "srv-ssh",
                    "远程 SSH 开发主机",
                    "打开右侧远程工作区，管理 SSH 主机、端口转发与持久终端",
                    el().key("settings-goto-ssh-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_strong)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.leave_settings();
                            if s.no_project {
                                s.open_hosts(Some(tx));
                            } else {
                                s.activate_tab(DrawerTab::Remote);
                            }
                        })
                        .child(text("管理远程主机").font(style_xs).color(p.fg_primary)),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(settings_group_title("服务状态与远程开发", p))
                .child(card);
        }
        SettingsSection::About => {
            let card = col()
                .key("settings-about-card")
                .w_full()
                .px(0.0)
                .py(4.0)
                .radius(12.0)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "abt-ver",
                    "Harnix 跨平台 IDE",
                    "面向智能协同开发的跨平台桌面工作台，支持本地与远程项目开发",
                    text(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .font(style_xs)
                        .color(p.fg_muted),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "abt-sec",
                    "安全保护机制",
                    "系统级命令沙箱 · 修改前自动备份 · 可撤销补丁审阅 · 本地加密操作日志",
                    text("已启用").font(style_xs).color(p.safe),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(settings_group_title("关于项目", p))
                .child(card);
        }
    }

    let right = if narrow {
        col()
            .w_full()
            .grow(1.)
            .min_h(0.)
            .fill(p.canvas)
            .child(header)
            .child(content)
    } else {
        col()
            .h_full()
            .grow(1.)
            .min_w(0.)
            .min_h(0.)
            .fill(p.canvas)
            .child(header)
            .child(content)
    };

    (if narrow { col() } else { row() })
        .key("settings-page-root")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.canvas)
        .child(sidebar)
        .child(if narrow {
            el().w_full().h(1.).fill(p.border_subtle)
        } else {
            el().w(1.).h_full().fill(p.border_subtle)
        })
        .child(right)
}

fn with_backdrop_blur(el: El, p: &Palette, sigma: f32) -> El {
    if p.layout.blur_allowed {
        el.backdrop_blur(sigma)
    } else {
        el
    }
}

#[allow(clippy::too_many_arguments)]
fn render_agent_markdown(
    key_prefix: &str,
    body: &str,
    cached: Option<&MarkdownDocument>,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
) -> El {
    let owned_md;
    let md = if let Some(c) = cached {
        c
    } else {
        owned_md = parse_markdown(body);
        &owned_md
    };
    let sel_color = p.accent.alpha(0.30);
    let mut box_col = col().w_full().gap(8.0).selection_group(true);
    for (b_idx, block) in md.blocks.iter().take(120).enumerate() {
        let block_el = match block {
            MarkdownBlock::Heading {
                level, text: title, ..
            } => {
                let sz = match level {
                    1 => 18.0,
                    2 => 16.0,
                    _ => 14.0,
                };
                text(title.clone())
                    .key(format!("{key_prefix}-h-{b_idx}"))
                    .font(ui_text(sz, 600.0, sz + 5.0))
                    .color(p.fg_primary)
                    .selectable(true)
                    .selection_color(sel_color)
            }
            MarkdownBlock::CodeBlock { lang, code } => col()
                .key(format!("{key_prefix}-c-{b_idx}"))
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(5.0)
                .radius(10.0)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(
                    text(if lang.is_empty() {
                        "code".to_string()
                    } else {
                        lang.clone()
                    })
                    .font(style_xs)
                    .color(p.fg_muted),
                )
                .child(
                    text(code.clone())
                        .wrap_anywhere()
                        .font(code_style)
                        .color(p.fg_primary)
                        .selectable(true)
                        .selection_color(sel_color),
                ),
            MarkdownBlock::TaskItem { checked, text: it } => {
                text(format!("{} {it}", if *checked { "[x]" } else { "[ ]" }))
                    .key(format!("{key_prefix}-t-{b_idx}"))
                    .wrap_anywhere()
                    .font(style_base)
                    .color(if *checked { p.safe } else { p.fg_primary })
                    .selectable(true)
                    .selection_color(sel_color)
            }
            MarkdownBlock::BulletItem(it) => conversation::inline(&format!("•  {it}"), p)
                .key(format!("{key_prefix}-li-{b_idx}"))
                .wrap_anywhere()
                .font(style_base)
                .color(p.fg_primary)
                .selectable(true)
                .selection_color(sel_color),
            MarkdownBlock::Quote(q) => el()
                .key(format!("{key_prefix}-q-{b_idx}"))
                .w_full()
                .px(10.0)
                .py(4.0)
                .fill(p.canvas)
                .border_sides([0.0, 0.0, 0.0, 3.0], p.accent)
                .child(
                    text(q.clone())
                        .wrap_anywhere()
                        .font(style_sm)
                        .color(p.fg_secondary)
                        .selectable(true)
                        .selection_color(sel_color),
                ),
            MarkdownBlock::HorizontalRule => el()
                .key(format!("{key_prefix}-hr-{b_idx}"))
                .w_full()
                .h(1.0)
                .fill(p.border_strong),
            MarkdownBlock::Table { headers, rows } => {
                let mut tbl = col()
                    .key(format!("{key_prefix}-tbl-{b_idx}"))
                    .w_full()
                    .border(1.0, p.border_subtle)
                    .fill(p.canvas);
                let mut hr = row().w_full().px(6.0).py(4.0).gap(8.0).fill(p.elevated);
                for h in headers {
                    hr = hr.child(
                        text(h.clone())
                            .font(style_sm_med)
                            .color(p.fg_primary)
                            .grow(1.0)
                            .selectable(true)
                            .selection_color(sel_color),
                    );
                }
                tbl = tbl.child(hr);
                for cells in rows.iter().take(20) {
                    let mut rr = row().w_full().px(6.0).py(3.0).gap(8.0);
                    for c in cells {
                        rr = rr.child(
                            text(c.clone())
                                .wrap_anywhere()
                                .font(style_sm)
                                .color(p.fg_secondary)
                                .grow(1.0)
                                .selectable(true)
                                .selection_color(sel_color),
                        );
                    }
                    tbl = tbl.child(rr);
                }
                tbl
            }
            MarkdownBlock::ImageBlocked { alt, url } => {
                text(format!("[已拦截外网图片: {alt} ({url})]"))
                    .key(format!("{key_prefix}-ib-{b_idx}"))
                    .font(style_xs)
                    .color(p.advisor)
            }
            MarkdownBlock::LocalImage { alt, path } => text(format!("[本地图片: {alt} -> {path}]"))
                .key(format!("{key_prefix}-il-{b_idx}"))
                .font(style_xs)
                .color(p.accent),
            MarkdownBlock::Paragraph(txt) => conversation::inline(txt, p)
                .key(format!("{key_prefix}-p-{b_idx}"))
                .wrap_anywhere()
                .font(style_base)
                .color(p.fg_primary)
                .selectable(true)
                .selection_color(sel_color),
        };
        box_col = box_col.child(block_el);
    }
    box_col
}

#[allow(clippy::too_many_arguments)]
fn build_center_agent(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
) -> El {
    let first_pending_grant = s.agent_status.as_ref().and_then(|st| {
        st.pending_grants
            .iter()
            .find(|g| g.status == "pending")
            .cloned()
    });

    let (pad_l, pad_r) = p.layout.thread_margins();
    let mut timeline = col()
        .key("agent-timeline-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pl(pad_l)
        .pr(pad_r)
        .pt(20.)
        .pb(12.)
        .gap(20.0)
        .scroll(ScrollSpec { stick_bottom: true });

    let interruption = turn::notice(s, p);
    if s.agent_timeline.is_empty() && !s.agent_running && interruption.is_none() {
        timeline = timeline.child(conversation::welcome(s, p));
    }
    let total_msgs = s.agent_timeline.len();
    let visible_start = total_msgs.saturating_sub(s.timeline_visible_limit.max(1));
    if visible_start > 0 {
        let hidden = visible_start;
        timeline = timeline.child(
            row().w_full().center().child(
                el().key("timeline-load-earlier")
                    .px(12.0)
                    .py(5.0)
                    .radius(999.0)
                    .fill(p.panel)
                    .border(1.0, p.border_subtle)
                    .hover_fill(p.hover)
                    .on_press(|s: &mut DesktopState| {
                        s.timeline_visible_limit = s.timeline_visible_limit.saturating_add(16);
                        let start = s
                            .agent_timeline
                            .len()
                            .saturating_sub(s.timeline_visible_limit);
                        for entry in s.agent_timeline.iter_mut().skip(start) {
                            if entry.role_tag != "user"
                                && !entry.body.is_empty()
                                && entry.parsed_md.is_none()
                            {
                                entry.parsed_md = Some(Arc::new(parse_markdown(&entry.body)));
                            }
                        }
                    })
                    .child(hint(
                        if s.locale == Locale::ZhCn {
                            format!("查看更早的消息（还有 {hidden} 条）")
                        } else {
                            format!("Show earlier messages ({hidden} more)")
                        },
                        p.fg_secondary,
                    )),
            ),
        );
    }
    let mut checkpoint = None;
    for (idx, item) in s.agent_timeline.iter().enumerate() {
        let is_user = item.role_tag == "user";
        if idx < visible_start {
            if is_user {
                checkpoint = item
                    .message_index
                    .map(|index| (index, item.checkpoint_snapshot_id.clone()));
            }
            continue;
        }
        if is_user {
            let bubble_col = col()
                .key(format!("agent-msg-{idx}"))
                .w_full()
                .gap(4.0)
                .child(
                    row().w_full().child(el().grow(1.0)).child(
                        col()
                            .px(14.0)
                            .py(10.0)
                            .radius(14.)
                            .max_w((p.layout.stage - pad_l - pad_r).max(240.) * 0.86)
                            .fill(p.elevated)
                            .border(1., p.border_subtle)
                            .child(
                                conversation::inline(&item.body, p)
                                    .font(style_base)
                                    .color(p.fg_primary),
                            ),
                    ),
                );
            checkpoint = item
                .message_index
                .map(|index| (index, item.checkpoint_snapshot_id.clone()));
            timeline = timeline.child(bubble_col);
            continue;
        }

        let mut turn = col().key(format!("agent-msg-{idx}")).w_full().gap(10.0);
        if let Some(activity) = turn::activity_block(s, p, idx, item, style_xs, code_style) {
            turn = turn.child(activity);
        }
        turn = turn.child(render_agent_markdown(
            &format!("ag-md-{idx}"),
            &item.body,
            item.parsed_md.as_deref(),
            p,
            style_xs,
            style_sm,
            style_sm_med,
            style_base,
            code_style,
        ));
        if let Some(vrow) = turn::verify_summary(s, p, idx, item) {
            turn = turn.child(vrow);
        }
        let body = item.body.clone();
        let mut actions = row().w_full().gap(12.).center_y().child(
            row()
                .key(format!("copy-{idx}"))
                .gap(5.)
                .center_y()
                .on_press(move |_: &mut DesktopState, tx: &mut Tx| tx.copy(body.clone()))
                .child(glyph(&icons::COPY, p.fg_muted))
                .child(hint(s.tr("复制", "Copy"), p.fg_muted)),
        );
        if item.role_tag != "system"
            && let Some((index, snapshot)) = checkpoint.take()
            && !s.agent_active_session_id.is_empty()
        {
            if snapshot.is_some() {
                let quick_snap = snapshot.clone();
                actions = actions.child(
                    row()
                        .key(format!("msg-quick-rewind-{idx}"))
                        .gap(5.)
                        .center_y()
                        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            if s.agent_running
                                || s.turn_files.range(index..).nth(1).is_some()
                                || !s.snapshot.connected
                                || s.snapshot.sftp_only
                                || !s.dirty_tab_paths().is_empty()
                            {
                                s.dialog = Some(conversation::Dialog::Rewind {
                                    index,
                                    snapshot: quick_snap.clone(),
                                });
                            } else {
                                s.trigger_session_branch(index, "rewind_both");
                            }
                        })
                        .child(glyph(&icons::REWIND, p.accent))
                        .child(hint(
                            if s.turn_files.range(index..).nth(1).is_some() {
                                s.tr("查看回退范围", "Review changes to undo")
                            } else {
                                s.tr("撤回本轮改动", "Undo turn")
                            },
                            p.accent,
                        )),
                );
            }
            actions = actions.child(
                row()
                    .key(format!("msg-rewind-{idx}"))
                    .gap(5.)
                    .center_y()
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.dialog = Some(conversation::Dialog::Rewind {
                            index,
                            snapshot: snapshot.clone(),
                        });
                    })
                    .child(glyph(&icons::REWIND, p.fg_muted))
                    .child(hint(s.tr("回退 / 分叉", "Rewind / fork"), p.fg_muted)),
            );
        }
        timeline = timeline.child(turn.child(actions));
    }

    if !s.agent_last_warnings.is_empty() {
        for (i, w) in s.agent_last_warnings.iter().enumerate() {
            timeline = timeline.child(
                el().key(format!("agent-warn-{i}"))
                    .w_full()
                    .px(12.0)
                    .py(8.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.advisor.alpha(0.14))
                    .border(1.0, p.advisor)
                    .child(text(w.clone()).font(style_xs).color(p.advisor)),
            );
        }
    }

    if let Some(notice) = interruption {
        timeline = timeline.child(notice);
    }
    let has_running_bg_procs = s
        .agent_status
        .as_ref()
        .is_some_and(|st| st.background_procs.iter().any(|p| p.running));
    if s.agent_running
        || !s.agent_streaming_text.is_empty()
        || !s.agent_streaming_reasoning.is_empty()
        || !s.agent_pending_tool_cards.is_empty()
        || has_running_bg_procs
    {
        let rendered_md = if s.agent_streaming_text.is_empty() {
            None
        } else {
            Some(render_agent_markdown(
                "ag-md-stream",
                &s.agent_streaming_text,
                None,
                p,
                style_xs,
                style_sm,
                style_sm_med,
                style_base,
                code_style,
            ))
        };
        timeline = timeline.child(turn::streaming_block(
            s,
            p,
            rendered_md,
            style_xs,
            code_style,
        ));
    }

    let mut composer_dock = col()
        .key("agent-composer-box")
        .w_full()
        .pl(pad_l)
        .pr(pad_r)
        .pt(8.)
        .pb(if p.layout.width > 1280. { 14. } else { 12. })
        .gap(7.);
    let patches = review::session_patches(s);
    if !patches.is_empty() {
        timeline = timeline.child(review::changes(s, p, &patches));
        composer_dock = composer_dock.child(review::strip(s, p, &patches));
    }
    if let Some(grant) = first_pending_grant {
        let rid = grant.request_id.clone();
        let tok = grant.approval_token.clone();
        let rid_reject = grant.request_id.clone();
        let tok_reject = grant.approval_token.clone();
        let cmd_display = if !grant.command_preview.trim().is_empty() {
            grant.command_preview.trim().to_string()
        } else {
            grant.reason.clone()
        };
        let reason_line = if !grant.reason.trim().is_empty() && grant.reason.trim() != cmd_display {
            grant.reason.trim().to_string()
        } else {
            s.tr(
                "该命令不在默认只读白名单内，确认后将在本地沙箱中运行。",
                "This command is outside the default read-only allowlist and will run in the local sandbox once approved.",
            )
            .to_string()
        };
        timeline = timeline.child(
            col()
                .key("agent-grant-strip")
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(10.0)
                .radius(12.0)
                .fill(p.panel)
                .border(1.0, p.advisor.alpha(0.45))
                .child(
                    row()
                        .w_full()
                        .gap(10.0)
                        .center_y()
                        .child(
                            el().size(28., 28.)
                                .radius(8.)
                                .center()
                                .fill(p.advisor.alpha(0.14))
                                .child(glyph(&icons::SHIELD_ALERT, p.advisor)),
                        )
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(2.0)
                                .child(
                                    text(s.tr("需要允许运行命令", "Allow command execution"))
                                        .font(ui_text(13., 600., 18.))
                                        .color(p.fg_primary),
                                )
                                .child(hint(reason_line, p.fg_secondary).wrap_anywhere()),
                        ),
                )
                .child(
                    el().w_full()
                        .px(11.0)
                        .py(8.0)
                        .radius(8.0)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .child(
                            text(format!("$ {cmd_display}"))
                                .font(ui_text(12., 400., 18.).mono())
                                .color(p.fg_primary)
                                .wrap_anywhere(),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(
                            el().key("strip-grant-approve-btn")
                                .disabled(!s.whole_workspace())
                                .opacity(if s.whole_workspace() { 1.0 } else { 0.45 })
                                .h(30.0)
                                .px(14.0)
                                .center()
                                .radius(8.0)
                                .fill(p.blue)
                                .hover_fill(c(p.tokens.colors.action.primary_hover))
                                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                    if s.whole_workspace()
                                        && let Some(client) = &s.client
                                    {
                                        client.request_agent_grant_decision(
                                            AgentGrantDecisionReq {
                                                workspace_root: s.workspace_root_str(),
                                                request_id: rid.clone(),
                                                approved: true,
                                                is_trusted_input: true,
                                                approval_token: tok.clone(),
                                            },
                                        );
                                    }
                                })
                                .child(small(s.tr("允许运行", "Allow"), Color::WHITE)),
                        )
                        .child(
                            el().key("strip-grant-reject-btn")
                                .disabled(!s.whole_workspace())
                                .opacity(if s.whole_workspace() { 1.0 } else { 0.45 })
                                .h(30.0)
                                .px(12.0)
                                .center()
                                .radius(8.0)
                                .fill(p.elevated)
                                .border(1.0, p.border_subtle)
                                .hover_fill(p.hover)
                                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                    if s.whole_workspace()
                                        && let Some(client) = &s.client
                                    {
                                        client.request_agent_grant_decision(
                                            AgentGrantDecisionReq {
                                                workspace_root: s.workspace_root_str(),
                                                request_id: rid_reject.clone(),
                                                approved: false,
                                                is_trusted_input: true,
                                                approval_token: tok_reject.clone(),
                                            },
                                        );
                                    }
                                })
                                .child(small(s.tr("拒绝", "Deny"), p.fg_secondary)),
                        ),
                ),
        );
    }

    if let Some(pq) = &s.agent_pending_question {
        let mut q_card = col()
            .key("agent-question-card")
            .w_full()
            .px(10.0)
            .py(10.0)
            .gap(8.0)
            .radius(p.tokens.layout.radius_md)
            .fill(p.elevated)
            .border(1.0, p.accent)
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(text("需要确认").font(style_xs).color(p.accent))
                    .child(
                        text(pq.question.clone())
                            .font(ui_text(13.0, 500.0, 19.0))
                            .color(p.fg_primary)
                            .wrap()
                            .grow(1.0),
                    ),
            );
        if !pq.options.is_empty() {
            let mut opts_row = row().w_full().gap(6.0).flex_wrap();
            for (idx, opt) in pq.options.iter().enumerate() {
                let selected = pq.selected.iter().any(|x| x == opt);
                let opt_val = opt.clone();
                opts_row = opts_row.child(
                    el().key(format!("question-opt-{idx}"))
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if selected { p.accent } else { p.panel })
                        .border(1.0, if selected { p.accent } else { p.border_strong })
                        .hover_fill(if selected { p.accent } else { p.hover })
                        .on_press(move |s: &mut DesktopState| {
                            s.toggle_question_option(opt_val.clone());
                        })
                        .child(text(opt.clone()).font(style_xs).color(if selected {
                            Color::WHITE
                        } else {
                            p.fg_primary
                        })),
                );
            }
            q_card = q_card.child(opts_row);
        }
        q_card = q_card.child(
            text_input(&pq.free_text_input, ui_text(12.5, 400.0, 18.0))
                .key("question-free-input")
                .w_full()
                .h(30.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .border(1.0, p.border_subtle)
                .fill(p.panel)
                .color(p.fg_primary)
                .placeholder("补充说明（可选）", p.fg_muted)
                .on_edit(|s: &mut DesktopState| {
                    &mut s
                        .agent_pending_question
                        .as_mut()
                        .expect("pending question active")
                        .free_text_input
                }),
        );
        q_card = q_card.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(el().grow(1.0))
                .child(
                    el().key("question-skip-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .border(1.0, p.border_strong)
                        .hover_fill(p.hover)
                        .on_press(|s: &mut DesktopState| s.submit_question_answer(true))
                        .child(text("跳过").font(style_xs).color(p.fg_secondary)),
                )
                .child(
                    el().key("question-submit-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState| s.submit_question_answer(false))
                        .child(text("确认回复").font(style_xs).color(Color::WHITE)),
                ),
        );
        composer_dock = composer_dock.child(q_card);
    }

    if s.can_recheck_plugins() {
        composer_dock = composer_dock.child(
            el().key("plugin-check-status")
                .px(12.)
                .py(6.)
                .on_press(DesktopState::recheck_plugins)
                .child(
                    text(s.tr("查询插件操作结果", "Check plugin request status"))
                        .font(style_xs)
                        .color(p.accent),
                ),
        );
    }
    if s.has_failed_plugin_draft() {
        let occupied = !s.agent_prompt_input.text.is_empty() || !s.agent_attached_images.is_empty();
        let label = if occupied {
            s.tr(
                "处理当前输入后可恢复插件草稿",
                "Finish this draft before restoring the plugin draft",
            )
        } else {
            s.tr(
                "恢复未发送的插件草稿和附件",
                "Restore plugin draft and attachments",
            )
        };
        composer_dock = composer_dock.child(
            el().key("plugin-recover-draft")
                .px(12.)
                .py(6.)
                .disabled(occupied)
                .on_press(DesktopState::recover_plugin_draft)
                .child(text(label).font(style_xs).color(if occupied {
                    p.fg_muted
                } else {
                    p.accent
                })),
        );
    }
    if !s.agent_queued_prompts.is_empty() {
        let mut q_bar = col()
            .key("agent-queue-bar")
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(4.0)
            .radius(p.tokens.layout.radius_md)
            .fill(p.panel)
            .border(1.0, p.border_subtle)
            .child(
                text(format!("待发队列（{} 条）", s.agent_queued_prompts.len()))
                    .font(style_xs)
                    .color(p.fg_muted),
            );
        for (idx, item) in s.agent_queued_prompts.iter().enumerate() {
            let can_steer_item = s.agent_running && item.image_paths.is_empty();
            let mut item_row = row()
                .key(format!("agent-queue-item-{idx}"))
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text(item.prompt.clone())
                        .font(style_xs)
                        .color(p.fg_primary)
                        .truncate()
                        .grow(1.0),
                );
            if can_steer_item {
                item_row = item_row.child(
                    el().key(format!("agent-queue-steer-{idx}"))
                        .px(8.0)
                        .py(2.0)
                        .radius(999.)
                        .border(1.0, p.border_subtle)
                        .hover_fill(p.hover)
                        .on_press(move |s: &mut DesktopState| {
                            s.promote_queued_prompt_to_steer(idx);
                        })
                        .child(text("插话").font(style_xs).color(p.accent)),
                );
            }
            item_row = item_row.child(
                el().key(format!("agent-queue-remove-{idx}"))
                    .px(8.0)
                    .py(2.0)
                    .radius(999.)
                    .border(1.0, p.border_subtle)
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.remove_queued_prompt(idx);
                    })
                    .child(text("移除").font(style_xs).color(p.fg_secondary)),
            );
            q_bar = q_bar.child(item_row);
        }
        composer_dock = composer_dock.child(q_bar);
    }

    if let Some(plugin_cards) = plugin_views::build_plugin_tool_cards(s, p) {
        composer_dock = composer_dock.child(plugin_cards);
    }
    composer_dock = composer_dock.child(conversation::composer(s, p));
    let mut stage = col()
        .key("agent-stage")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .clip_x()
        .fill(p.canvas);
    let show_parallel_bar = s.active_tasks.len() > 1
        || s.active_tasks
            .iter()
            .any(|t| !t.session_id.is_empty() && t.session_id != s.agent_active_session_id);
    if show_parallel_bar {
        let mut bar = row()
            .key("agent-parallel-tasks-bar")
            .w_full()
            .px(p.layout.gutter())
            .py(6.0)
            .gap(6.0)
            .center_y()
            .scroll_x()
            .fill(p.panel)
            .border(1.0, p.border_subtle)
            .child(hint(
                format!("并行任务 ({})", s.active_tasks.len()),
                p.fg_secondary,
            ));
        for task in &s.active_tasks {
            let is_current = !s.agent_active_session_id.is_empty()
                && task.session_id == s.agent_active_session_id;
            let switch_sid = task.session_id.clone();
            let stop_tid = task.task_id.clone();
            let mode_zh = match task.mode.as_str() {
                "plan" => "规划",
                "advisor" => "询问审核",
                "full" => "完全放行",
                _ => "自动判断",
            };
            let mut detail_parts = vec![mode_zh.to_string()];
            if task.current_step > 0 {
                detail_parts.push(format!("第 {} 步", task.current_step));
            }
            if !task.active_tool.is_empty() {
                detail_parts.push(task.active_tool.clone());
            }
            let title_text = if task.title.trim().is_empty() {
                "未命名任务".to_string()
            } else {
                task.title.clone()
            };
            bar = bar.child(
                col()
                    .key(format!("parallel-task-{}", task.task_id))
                    .px(10.0)
                    .py(5.0)
                    .gap(2.0)
                    .radius(10.0)
                    .fill(if is_current { p.overlay } else { p.panel })
                    .border(1.0, p.border_subtle)
                    .hover_border(p.border_strong)
                    .on_press(move |s: &mut DesktopState| {
                        s.select_session(switch_sid.clone());
                    })
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(dot(if task.status == "pausing" {
                                p.advisor
                            } else {
                                p.accent
                            }))
                            .child(small(title_text, p.fg_primary).max_w(120.).truncate())
                            .child(
                                el().key(format!("parallel-task-stop-{}", task.task_id))
                                    .px(5.0)
                                    .py(1.0)
                                    .radius(4.0)
                                    .fill(p.danger.alpha(0.12))
                                    .on_press(move |s: &mut DesktopState| {
                                        s.trigger_cancel_specific_task(stop_tid.clone());
                                    })
                                    .child(hint("停", p.danger)),
                            ),
                    )
                    .child(
                        hint(detail_parts.join(" · "), p.fg_secondary)
                            .key(format!("parallel-task-detail-{}", task.task_id))
                            .truncate(),
                    ),
            );
        }
        bar = bar.child(
            el().key("new-parallel-task-btn")
                .px(10.0)
                .py(5.0)
                .radius(999.)
                .fill(p.elevated)
                .border(1.0, p.border_subtle)
                .hover_border(p.border_strong)
                .on_press(|s: &mut DesktopState| {
                    s.start_parallel_task();
                })
                .child(hint(s.tr("+ 并行任务", "+ Parallel"), p.fg_primary)),
        );
        stage = stage.child(bar);
    }
    stage = stage.child(timeline);
    if !p.layout.corner_float
        && let Some(plan_card) = turn::plan_dock(s, p, style_xs)
    {
        stage = stage.child(col().w_full().pl(pad_l).pr(pad_r).pt(6.).child(plan_card));
    }
    stage = stage.child(composer_dock);
    let user_turns: Vec<(usize, &str)> = s
        .agent_timeline
        .iter()
        .enumerate()
        .filter(|(idx, e)| *idx >= visible_start && e.role_tag == "user")
        .map(|(idx, e)| (idx, e.body.as_str()))
        .collect();
    if user_turns.len() >= 2 && p.layout.stage >= 640. {
        let count = user_turns.len().min(12);
        let mut rail = col()
            .key("turn-jump-rail")
            .absolute(6.0, 120.0)
            .w(16.0)
            .gap(4.0)
            .center();
        for (i, (msg_idx, prompt_txt)) in
            user_turns.iter().skip(user_turns.len() - count).enumerate()
        {
            let is_last = i + 1 == count;
            let preview: String = prompt_txt.chars().take(24).collect();
            let target_key = format!("agent-msg-{msg_idx}");
            rail = rail.child(
                el().key(format!("turn-jump-dot-{i}"))
                    .w(14.0)
                    .h(if is_last { 18.0 } else { 10.0 })
                    .center()
                    .radius(4.0)
                    .hover_fill(p.hover)
                    .help(preview)
                    .on_press(move |_: &mut DesktopState, tx: &mut Tx| {
                        tx.scroll_into_view_in("agent-timeline-scroll", target_key.clone());
                    })
                    .child(
                        el().w(4.0)
                            .h(if is_last { 14.0 } else { 4.0 })
                            .radius(999.0)
                            .fill(if is_last { p.accent } else { p.border_strong }),
                    ),
            );
        }
        stage = stage.child(rail);
    }
    if let Some(corner) = turn::subagent_corner_dock(s, p, style_xs) {
        stage = stage.child(corner);
    }
    stage
}

#[allow(clippy::too_many_arguments)]
fn build_center_editor(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
) -> El {
    let tab_strip = editor_bar::header(s, p);
    let mut stage = col()
        .key("center-stage")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(p.canvas)
        .child(tab_strip);

    if let Some(prompt) = &s.conflict_prompt
        && prompt.tab_idx == s.active_tab
    {
        stage = stage.child(editor_bar::conflict(s, p, prompt));
    }

    if s.find_open {
        stage = stage.child(build_find_bar(s, p, style_xs, style_sm));
    }

    let body = if let Some(tab) = s.active_tab_ref() {
        let lite = s.mode == AppMode::LiteSingleFile;
        let mut panes = row().w_full().min_h(0.).grow(1.);
        let outline =
            lite && s.outline_open && tab.cached_markdown.is_some() && p.layout.width > 600.;
        if outline {
            let nav = scroll_column("outline")
                .px(12.)
                .py(12.)
                .gap(8.)
                .fill(p.panel)
                .child(hint(s.tr("大纲", "Outline"), p.fg_secondary));
            panes = panes
                .child(
                    col()
                        .w(207.)
                        .h_full()
                        .child(append_outline_and_module_cards(nav, s, p, style_xs)),
                )
                .child(divider(p));
        }
        let split =
            lite && s.split_preview && tab.cached_markdown.is_some() && p.layout.width > 760.;
        let pane = || col().w(0.).grow(1.).min_w(0.).h_full().clip_x();
        if !tab.markdown_preview || split {
            let mut code = pane().child(build_code_viewport(s, tab, p, code_style));
            if let Some(menu) = assist::view(s, tab, p) {
                code = code.child(menu);
            }
            if let Some(card) = view_inline_edit(s, tab, p) {
                code = code.child(card);
            }
            panes = panes.child(code);
        }
        if split {
            panes = panes.child(divider(p));
        }
        if tab.markdown_preview || split {
            let width = if lite {
                (p.layout.width - if outline { 208. } else { 0. }) / if split { 2. } else { 1. }
            } else {
                p.layout.drawer
            };
            panes = panes.child(pane().child(build_markdown_preview(
                tab,
                p,
                style_sm,
                style_sm_med,
                style_base,
                code_style,
                ((width - 768.) * 0.5).max(22.),
            )));
        }
        panes
    } else {
        col()
            .key("empty-editor")
            .w_full()
            .grow(1.0)
            .px(24.0)
            .py(24.0)
            .child(
                text(t(s.locale, TextKey::NoFileOpen))
                    .font(style_base)
                    .color(p.fg_muted),
            )
    };

    stage.child(body)
}

fn build_find_bar(s: &DesktopState, p: &Palette, style_xs: TextStyle, style_sm: TextStyle) -> El {
    row()
        .key("find-replace-bar")
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .child(
            el().key("find-box")
                .w(200.0)
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_strong)
                .child(single_line_field(
                    &s.find_input,
                    style_sm,
                    "find-input",
                    "查找输入框",
                    p,
                    |s: &mut DesktopState| &mut s.find_input,
                )),
        )
        .child(
            el().key("replace-box")
                .w(200.0)
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_strong)
                .child(single_line_field(
                    &s.replace_input,
                    style_sm,
                    "replace-input",
                    "替换输入框",
                    p,
                    |s: &mut DesktopState| &mut s.replace_input,
                )),
        )
        .child(
            el().key("find-next-btn")
                .label(t(s.locale, TextKey::FindNext))
                .px(8.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| s.find_next_in_active(Some(tx)))
                .child(
                    text(t(s.locale, TextKey::FindNext))
                        .font(style_xs)
                        .color(p.fg_primary),
                ),
        )
        .child(
            el().key("replace-all-btn")
                .label(t(s.locale, TextKey::ReplaceAll))
                .px(8.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| s.replace_all_in_active())
                .child(
                    text(t(s.locale, TextKey::ReplaceAll))
                        .font(style_xs)
                        .color(p.fg_primary),
                ),
        )
}

fn build_markdown_preview(
    tab: &TabDoc,
    p: &Palette,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
    margin: f32,
) -> El {
    let rev = tab.doc.revision();
    let theme_kind = p.tokens.kind;
    let scroll = tab.scroll.clone();
    let md_snapshot = tab.cached_markdown.clone();

    memo(
        "markdown-preview-viewport",
        (tab.id, rev, theme_kind as u8, margin.to_bits()),
        move || {
            let p_local = Palette::from_tokens(
                ThemeTokens::for_kind(theme_kind),
                WorkbenchLayout::default(),
            );
            let mut doc_col = col()
                .label("Markdown 预览区")
                .on_scroll_offset(move |pos| scroll.set([scroll.get()[0], pos.offset[1]]))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(margin)
                .py(20.0)
                .gap(10.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                });

            if let Some(md) = &md_snapshot {
                for (idx, block) in md.blocks.iter().take(400).enumerate() {
                    let block_el = match block {
                        MarkdownBlock::Heading {
                            level, text: title, ..
                        } => {
                            let size = match level {
                                1 => 20.0,
                                2 => 17.0,
                                _ => 15.0,
                            };
                            text(title.clone())
                                .key(format!("md-h-{idx}"))
                                .font(ui_text(size, 600.0, size + 6.0))
                                .color(p_local.fg_primary)
                        }
                        MarkdownBlock::CodeBlock { lang, code } => col()
                            .key(format!("md-code-{idx}"))
                            .w_full()
                            .px(12.0)
                            .py(10.0)
                            .gap(4.0)
                            .radius(p_local.tokens.layout.radius_md)
                            .fill(p_local.panel)
                            .border(1.0, p_local.border_subtle)
                            .child(
                                text(lang.clone())
                                    .font(style_sm_med)
                                    .color(p_local.fg_muted),
                            )
                            .child(
                                text(code.clone())
                                    .wrap_anywhere()
                                    .font(code_style)
                                    .color(p_local.fg_primary),
                            ),
                        MarkdownBlock::TaskItem {
                            checked,
                            text: item,
                        } => text(format!("{} {item}", if *checked { "[x]" } else { "[ ]" }))
                            .key(format!("md-task-{idx}"))
                            .wrap_anywhere()
                            .font(style_base)
                            .color(if *checked {
                                p_local.safe
                            } else {
                                p_local.fg_primary
                            }),
                        MarkdownBlock::BulletItem(item) => {
                            conversation::inline(&format!("•  {item}"), &p_local)
                                .key(format!("md-li-{idx}"))
                                .wrap_anywhere()
                                .font(style_base)
                                .color(p_local.fg_primary)
                        }
                        MarkdownBlock::Quote(q) => el()
                            .key(format!("md-q-{idx}"))
                            .w_full()
                            .px(12.0)
                            .py(6.0)
                            .fill(p_local.panel)
                            .border(1.0, p_local.border_subtle)
                            .child(
                                text(q.clone())
                                    .wrap_anywhere()
                                    .font(style_base)
                                    .color(p_local.fg_secondary),
                            ),
                        MarkdownBlock::ImageBlocked { alt, url } => {
                            text(format!("[已拦截外网图片: {alt} ({url})]"))
                                .key(format!("md-img-blk-{idx}"))
                                .wrap_anywhere()
                                .font(style_sm)
                                .color(p_local.advisor)
                        }
                        MarkdownBlock::LocalImage { alt, path } => {
                            text(format!("[本地图片: {alt} -> {path}]"))
                                .key(format!("md-img-loc-{idx}"))
                                .wrap_anywhere()
                                .font(style_sm)
                                .color(p_local.accent)
                        }
                        MarkdownBlock::Table { headers, rows } => {
                            let mut table_col = col()
                                .key(format!("md-tbl-{idx}"))
                                .w_full()
                                .border(1.0, p_local.border_strong)
                                .fill(p_local.panel);
                            let mut hdr_row = row()
                                .key(format!("md-tbl-hdr-{idx}"))
                                .w_full()
                                .px(8.0)
                                .py(5.0)
                                .gap(12.0)
                                .fill(p_local.elevated);
                            for h in headers {
                                hdr_row = hdr_row.child(
                                    text(h.clone())
                                        .font(style_sm_med)
                                        .color(p_local.fg_primary)
                                        .grow(1.0),
                                );
                            }
                            table_col = table_col.child(hdr_row);
                            for (r_idx, cells) in rows.iter().take(40).enumerate() {
                                let mut r = row()
                                    .key(format!("md-tbl-r-{idx}-{r_idx}"))
                                    .w_full()
                                    .px(8.0)
                                    .py(4.0)
                                    .gap(12.0);
                                for cell in cells {
                                    r = r.child(
                                        text(cell.clone())
                                            .wrap_anywhere()
                                            .font(style_sm)
                                            .color(p_local.fg_secondary)
                                            .grow(1.0),
                                    );
                                }
                                table_col = table_col.child(r);
                            }
                            table_col
                        }
                        MarkdownBlock::HorizontalRule => el()
                            .key(format!("md-hr-{idx}"))
                            .w_full()
                            .h(1.0)
                            .fill(p_local.border_strong),
                        MarkdownBlock::Paragraph(txt) => conversation::inline(txt, &p_local)
                            .key(format!("md-p-{idx}"))
                            .wrap_anywhere()
                            .font(style_base)
                            .color(p_local.fg_primary),
                    };
                    doc_col = doc_col.child(block_el);
                }
            }
            doc_col
        },
    )
}

fn build_code_viewport(s: &DesktopState, tab: &TabDoc, p: &Palette, code_style: TextStyle) -> El {
    let total_lines = tab.doc.line_count();
    let line_height = p.tokens.typography.code_line_height;
    let editor_has_ime = !s.text_inputs_focused();
    let structure_rev = tab.doc.structure_rev();
    let caret_pos = tab.caret_pos();
    let caret_line = caret_pos.line as usize;
    let scroll_col = tab.scroll_col;
    let preedit_active = s.preedit.is_active();
    let preedit = s.preedit.clone();
    let cursors = tab.cursors.clone();
    let theme_kind = s.theme_kind;
    let active_tab_idx = s.active_tab;

    let rows_list = col()
        .key("editor-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            total_lines,
            line_height,
            |_s: &DesktopState, i, emit| {
                let mut buf = [
                    b'l', b'-', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                ];
                let mut n = i;
                let mut pos = buf.len();
                if n == 0 {
                    pos -= 1;
                    buf[pos] = b'0';
                } else {
                    while n > 0 {
                        pos -= 1;
                        buf[pos] = b'0' + (n % 10) as u8;
                        n /= 10;
                    }
                }
                pos -= 2;
                buf[pos] = b'l';
                buf[pos + 1] = b'-';
                let s = std::str::from_utf8(&buf[pos..]).unwrap_or("l-0");
                emit(s);
            },
            move |state: &DesktopState, i| {
                build_editor_row(
                    state,
                    active_tab_idx,
                    i,
                    caret_line,
                    &cursors,
                    scroll_col,
                    editor_has_ime,
                    preedit_active,
                    &preedit,
                    theme_kind,
                    code_style,
                    line_height,
                )
            },
        )
        .virtual_rows_version((
            (active_tab_idx, tab.id),
            structure_rev,
            tab.doc.line_version(caret_line),
            scroll_col,
            caret_line,
            tab.cursors.primary(),
            (tab.cursors.all().len(), tab.cursors.selection()),
            editor_has_ime,
            s.preedit.active_events,
            theme_kind as u8,
        ));

    let scroll = tab.scroll.clone();
    col()
        .key("editor-viewport")
        .on_scroll_offset(move |pos| scroll.set([pos.offset[1], scroll.get()[1]]))
        .label(t(s.locale, TextKey::EditorViewportLabel))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
            s.blur_text_inputs(Some(tx));
        })
        .child(rows_list)
}

#[allow(clippy::too_many_arguments)]
fn build_editor_row(
    s: &DesktopState,
    tab_idx: usize,
    line_idx: usize,
    primary_line: usize,
    cursors: &CursorSet,
    scroll_col: usize,
    editor_has_ime: bool,
    preedit_active: bool,
    preedit: &PreeditState,
    theme_kind: ThemeKind,
    code_style: TextStyle,
    line_height: f32,
) -> El {
    let Some(tab) = s.tabs.get(tab_idx) else {
        return el().h(line_height);
    };
    let p = Palette::from_tokens(
        ThemeTokens::for_kind(theme_kind),
        WorkbenchLayout::default(),
    );
    let is_primary_line = line_idx == primary_line;
    let structure_rev = tab.doc.structure_rev();
    let line_ver = tab.doc.line_version(line_idx);
    let caret_key = if is_primary_line {
        (
            cursors.primary(),
            editor_has_ime,
            preedit_active,
            preedit.active_events,
        )
    } else {
        (0, false, false, 0)
    };
    let memo_ver = (
        (tab_idx, tab.id),
        structure_rev,
        line_ver,
        scroll_col,
        is_primary_line,
        caret_key,
        cursors.selection(),
        cursors.all().len(),
        theme_kind as u8,
    );

    memo(format!("row-memo-{line_idx}"), memo_ver, move || {
        let (visible_text, full_line_bytes) =
            tab.doc
                .line_window_chars(line_idx, scroll_col, VISIBLE_COLS);
        let line_num = format!("{:>3}", line_idx + 1);
        let doc_line_start = tab.doc.line_start_byte(line_idx);
        let prefix_bytes_before_window = if scroll_col == 0 {
            0
        } else {
            let (full_prefix, _) = tab.doc.line_window_chars(line_idx, 0, scroll_col);
            full_prefix.len()
        };

        let start = doc_line_start + prefix_bytes_before_window;
        let visible_len = visible_text.len();
        let selected = |el: El| {
            if let Some(r) = cursors.selection() {
                let lo = r.start.saturating_sub(start);
                let hi = r.end.saturating_sub(start).min(visible_len);
                if lo < hi {
                    return el.text_highlight(TextHighlight::new(lo..hi, p.accent.alpha(0.34)));
                }
            }
            el
        };
        let content_el = if is_primary_line {
            let rel_primary = cursors.primary().saturating_sub(doc_line_start);
            let col_in_window = rel_primary
                .saturating_sub(prefix_bytes_before_window)
                .min(visible_text.len());

            if preedit_active {
                let (composed, spans, caret_offset_in_composed) = preedit.compose_visible_line(
                    &visible_text,
                    col_in_window,
                    p.fg_primary,
                    p.accent,
                    p.advisor,
                );
                let caret_byte_in_text = caret_offset_in_composed.min(composed.len());
                let caret_x = composed
                    .get(..caret_byte_in_text)
                    .map_or(0.0, |prefix| advance(prefix, code_style));

                let mut caret_anchor = el()
                    .key("editor-ime-caret")
                    .size(2.0, line_height - 2.0)
                    .absolute(caret_x, 1.0);
                if editor_has_ime {
                    caret_anchor = caret_anchor.ime_cursor();
                }

                let text_el = rich(composed, spans)
                    .font(code_style)
                    .color(p.fg_primary)
                    .text_highlight(
                        TextHighlight::caret(caret_byte_in_text, p.accent).caret_width(2.0),
                    );

                el().grow(1.0)
                    .h(line_height)
                    .child(text_el)
                    .child(caret_anchor)
            } else {
                let caret_byte_in_text = col_in_window.min(visible_text.len());
                let caret_x = visible_text
                    .get(..caret_byte_in_text)
                    .map_or(0.0, |prefix| advance(prefix, code_style));

                let mut caret_anchor = el()
                    .key("editor-caret")
                    .size(2.0, line_height - 2.0)
                    .absolute(caret_x, 1.0);
                if editor_has_ime {
                    caret_anchor = caret_anchor.ime_cursor();
                }

                let (hl_spans, _) = tab.highlighter.highlight_line_window(
                    doc_line_start,
                    &visible_text,
                    prefix_bytes_before_window,
                    full_line_bytes,
                );
                let rune_spans: Vec<Span> = hl_spans
                    .into_iter()
                    .map(|sp| {
                        Span::new(sp.range.start, sp.range.end).color(p.syntax_color(sp.kind))
                    })
                    .collect();

                let caret_color = if editor_has_ime { p.accent } else { p.fg_muted };
                let text_el = selected(rich(visible_text, rune_spans))
                    .font(code_style)
                    .color(p.fg_primary)
                    .text_highlight(
                        TextHighlight::caret(caret_byte_in_text, caret_color).caret_width(2.0),
                    );

                el().grow(1.0)
                    .h(line_height)
                    .child(text_el)
                    .child(caret_anchor)
            }
        } else {
            let (hl_spans, _) = tab.highlighter.highlight_line_window(
                doc_line_start,
                &visible_text,
                prefix_bytes_before_window,
                full_line_bytes,
            );
            let rune_spans: Vec<Span> = hl_spans
                .into_iter()
                .map(|sp| Span::new(sp.range.start, sp.range.end).color(p.syntax_color(sp.kind)))
                .collect();

            // 非主光标所在行若有副光标，补一个轻量光标指示条。
            let secondary_pos = cursors.all().iter().copied().find(|&off| {
                off != cursors.primary() && tab.doc.byte_to_pos(off).line as usize == line_idx
            });
            if let Some(sec_off) = secondary_pos {
                let rel = sec_off
                    .saturating_sub(doc_line_start)
                    .saturating_sub(prefix_bytes_before_window)
                    .min(visible_text.len());
                let sec_x = visible_text
                    .get(..rel)
                    .map_or(0.0, |prefix| advance(prefix, code_style));
                el().grow(1.0)
                    .h(line_height)
                    .child(
                        selected(rich(visible_text, rune_spans))
                            .font(code_style)
                            .color(p.fg_primary),
                    )
                    .child(
                        el().key(format!("sec-caret-{line_idx}"))
                            .size(2.0, line_height - 2.0)
                            .absolute(sec_x, 1.0)
                            .fill(p.accent.alpha(0.8)),
                    )
            } else {
                el().grow(1.0).h(line_height).child(
                    selected(rich(visible_text, rune_spans))
                        .font(code_style)
                        .color(p.fg_primary),
                )
            }
        };

        row()
            .w_full()
            .h(line_height)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .fill(if is_primary_line {
                p.accent_soft
            } else {
                p.canvas
            })
            .child(
                text(line_num)
                    .font(ui_text(11., 400., 22.).mono())
                    .color(p.fg_muted),
            )
            .child(el().w(0.))
            .child(content_el.key(format!("editor-line-{line_idx}")).on_drag(
                move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                    editor_input::drag(s, tab_idx, line_idx, code_style, d, tx)
                },
            ))
            .child(
                el().absolute(0., 0.)
                    .w(2.)
                    .h_full()
                    .fill(if is_primary_line { p.accent } else { p.canvas }),
            )
    })
}

#[allow(clippy::too_many_arguments)]
fn append_outline_and_module_cards(
    mut drawer: El,
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
) -> El {
    if let Some(tab) = s.active_tab_ref()
        && let Some(md) = &tab.cached_markdown
        && !md.headings.is_empty()
    {
        let mut outline_col = col().key("md-outline-list").w_full().gap(4.0);
        for (idx, h) in md.headings.iter().take(40).enumerate() {
            let line = h.line;
            let indent = f32::from(h.level.saturating_sub(1)) * 10.0 + 6.0;
            outline_col = outline_col.child(
                el().key(format!("outline-{idx}"))
                    .label(h.title.clone())
                    .w_full()
                    .pl(indent)
                    .pr(8.0)
                    .py(5.0)
                    .radius(p.tokens.layout.radius_sm)
                    .hover_fill(p.hover)
                    .press_fill(p.press)
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.jump_to_heading_line(line, Some(tx));
                    })
                    .child(
                        text(h.title.clone())
                            .font(style_xs)
                            .color(p.fg_secondary)
                            .truncate(),
                    ),
            );
        }
        drawer = drawer.child(outline_col);
    }

    if !s.last_module_output.is_empty() {
        drawer = drawer.child(
            col()
                .key("l1-module-output-card")
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .border(1.0, p.border_strong)
                .child(
                    text(s.last_module_output.clone())
                        .font(style_xs)
                        .color(p.safe),
                ),
        );
    }
    drawer
}

fn build_drawer_files(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
) -> El {
    if s.no_project {
        return col()
            .key("drawer-files-no-project")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .px(20.)
            .py(24.)
            .gap(8.)
            .child(glyph(&icons::CUBE, p.fg_muted))
            .child(
                text(s.tr("无项目", "No project"))
                    .font(ui_text(14., 600., 20.))
                    .color(p.fg_primary),
            )
            .child(
                hint(
                    s.tr(
                        "当前没有打开工作区。点击输入区上方的工作区按钮，选择或新建项目后即可浏览文件和使用 Git、终端。",
                        "No workspace is open. Use the workspace button above the prompt to open or create a project for files, Git and terminal.",
                    ),
                    p.fg_secondary,
                )
                .wrap(),
            );
    }
    let stacked = p.layout.drawer <= 550.;
    let mut split = (if stacked { col() } else { row() })
        .key("drawer-files-split")
        .w_full()
        .grow(1.0)
        .min_h(0.0);

    if if p.layout.mobile {
        s.tree_mobile_open
    } else {
        s.embedded_tree_open
    } {
        let filter_q = s.tree_filter_input.text.trim().to_ascii_lowercase();
        let mut tree_list = col()
            .key("embedded-tree-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(6.0)
            .py(4.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });

        if s.snapshot.is_remote && !s.remote_sftp_mode {
            tree_list = editor_bar::remote_tree(tree_list, s, p, &filter_q);
        } else if let Some(tree) = &s.workspace_tree {
            for (idx, row_item) in tree.visible_rows().iter().take(250).enumerate() {
                if !filter_q.is_empty()
                    && !row_item.is_dir
                    && !row_item.name.to_ascii_lowercase().contains(&filter_q)
                {
                    continue;
                }
                let indent = (row_item.depth as f32) * 10.0 + 8.0;
                let icon = if row_item.is_dir {
                    if row_item.expanded {
                        &icons::FOLDER_OPEN
                    } else {
                        &icons::FOLDER
                    }
                } else {
                    &icons::FILE_CODE
                };
                let arrow = if row_item.is_dir {
                    glyph(
                        if row_item.expanded {
                            &icons::CHEVRON_DOWN
                        } else {
                            &icons::CHEVRON_RIGHT
                        },
                        p.fg_muted,
                    )
                } else {
                    el().w(14.)
                };
                let path = row_item.path.clone();
                let is_dir = row_item.is_dir;
                let is_active = s
                    .files
                    .directory
                    .as_ref()
                    .or_else(|| s.active_tab_ref().map(|t| &t.path))
                    == Some(&path);
                tree_list = tree_list.child(
                    row()
                        .key(format!("tree-row-{idx}"))
                        .center_y()
                        .gap(5.)
                        .hover_fill(p.hover)
                        .press_fill(p.press)
                        .label(row_item.name.clone())
                        .w_full()
                        .pl(indent)
                        .pr(8.)
                        .h(28.)
                        .radius(8.)
                        .fill(if is_active { p.elevated } else { p.panel })
                        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            if is_dir {
                                s.files.directory = Some(path.clone());
                                if let Some(tree) = &mut s.workspace_tree {
                                    let _ = tree.toggle_dir(&path);
                                }
                            } else {
                                s.open_file(&path);
                            }
                        })
                        .child(arrow)
                        .child(glyph(icon, p.fg_secondary))
                        .child(
                            text(row_item.name.clone())
                                .shrink()
                                .font(style_sm)
                                .color(if is_active {
                                    p.fg_primary
                                } else {
                                    p.fg_secondary
                                })
                                .truncate(),
                        ),
                );
            }
        }

        let tree_pane = (if stacked {
            col().w_full().h(199.)
        } else {
            col().w(s.tree_width).h_full()
        })
        .key("embedded-tree")
        .fill(p.panel)
        .child(
            el().px(8.0).py(8.0).child(
                el().w_full()
                    .h(32.0)
                    .px(10.0)
                    .radius(10.0)
                    .fill(p.elevated)
                    .border(1.0, p.border_subtle)
                    .child(single_line_field(
                        &s.tree_filter_input,
                        style_xs,
                        "tree-filter-input",
                        s.tr("过滤文件…", "Filter files…"),
                        p,
                        |s: &mut DesktopState| &mut s.tree_filter_input,
                    )),
            ),
        )
        .child(el().w_full().h(1.0).fill(p.border_subtle))
        .child(tree_list);

        split = split.child(tree_pane).child(if stacked {
            line(p)
        } else {
            splitter(p, Split::Tree)
        });
    }

    split.child(
        (if stacked {
            col().w_full()
        } else {
            col().h_full()
        })
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.)
        .child(build_center_editor(
            s,
            p,
            style_xs,
            style_sm,
            style_sm_med,
            style_base,
            code_style,
        )),
    )
}

fn build_drawer_review(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    _med: TextStyle,
    _code: TextStyle,
) -> El {
    let mut panel = col().w_full().gap(8.);
    if let Some(st) = &s.agent_status {
        for (idx, grant) in st.pending_grants.iter().enumerate() {
            if grant.status != "pending" {
                continue;
            }
            let rid = grant.request_id.clone();
            let rid2 = grant.request_id.clone();
            let tok = grant.approval_token.clone();
            let tok2 = grant.approval_token.clone();
            panel = panel.child(
                col()
                    .key(format!("review-grant-{idx}"))
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .gap(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.advisor.alpha(0.14))
                    .border(1.0, p.advisor)
                    .child(
                        text(format!(
                            "{}：{}",
                            s.tr("请求运行命令", "Command approval"),
                            if !grant.command_preview.trim().is_empty() {
                                grant.command_preview.trim()
                            } else {
                                grant.reason.as_str()
                            }
                        ))
                        .font(ui_text(12., 400., 18.).mono())
                        .color(p.fg_primary)
                        .wrap_anywhere(),
                    )
                    .child(
                        row()
                            .gap(6.0)
                            .child(
                                el().key(format!("grant-approve-{idx}"))
                                    .disabled(!s.whole_workspace())
                                    .px(10.0)
                                    .py(4.0)
                                    .radius(8.0)
                                    .fill(p.blue)
                                    .hover_fill(c(p.tokens.colors.action.primary_hover))
                                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                        if s.whole_workspace()
                                            && let Some(client) = &s.client
                                        {
                                            client.request_agent_grant_decision(
                                                AgentGrantDecisionReq {
                                                    workspace_root: s.workspace_root_str(),
                                                    request_id: rid.clone(),
                                                    approved: true,
                                                    is_trusted_input: true,
                                                    approval_token: tok.clone(),
                                                },
                                            );
                                        }
                                    })
                                    .child(small(s.tr("允许运行", "Allow"), Color::WHITE)),
                            )
                            .child(
                                el().key(format!("grant-reject-{idx}"))
                                    .disabled(!s.whole_workspace())
                                    .px(10.0)
                                    .py(4.0)
                                    .radius(8.0)
                                    .fill(p.elevated)
                                    .border(1.0, p.border_subtle)
                                    .hover_fill(p.hover)
                                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                        if s.whole_workspace()
                                            && let Some(client) = &s.client
                                        {
                                            client.request_agent_grant_decision(
                                                AgentGrantDecisionReq {
                                                    workspace_root: s.workspace_root_str(),
                                                    request_id: rid2.clone(),
                                                    approved: false,
                                                    is_trusted_input: true,
                                                    approval_token: tok2.clone(),
                                                },
                                            );
                                        }
                                    })
                                    .child(small(s.tr("拒绝", "Deny"), p.fg_secondary)),
                            ),
                    ),
            );
        }

        let active_grants: Vec<_> = st.active_grants.iter().filter(|g| !g.revoked).collect();
        if !active_grants.is_empty() {
            panel = panel.child(
                text(format!(
                    "{} ({})",
                    s.tr("已允许的命令权限", "Allowed permissions"),
                    active_grants.len()
                ))
                .font(style_xs)
                .color(p.safe),
            );
            for (g_idx, ag) in active_grants.iter().enumerate() {
                panel = panel.child(
                    row()
                        .key(format!("review-active-grant-{g_idx}"))
                        .w_full()
                        .px(8.0)
                        .py(5.0)
                        .justify_between()
                        .center_y()
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.safe.alpha(0.10))
                        .border(1.0, p.safe.alpha(0.35))
                        .child(
                            text(format!("✓ {} · {}", ag.profile, ag.scope))
                                .font(style_xs)
                                .color(p.safe)
                                .truncate(),
                        ),
                );
            }
        }

        if !st.snapshots.is_empty() {
            for (idx, snap) in st.snapshots.iter().rev().take(5).enumerate() {
                let sid = snap.id.clone();
                panel = panel.child(
                    row()
                        .key(format!("review-snap-{idx}"))
                        .w_full()
                        .px(8.0)
                        .py(4.0)
                        .justify_between()
                        .center_y()
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .child(
                            text(format!("{} ({})", snap.id, snap.label))
                                .font(style_xs)
                                .color(p.fg_secondary)
                                .truncate(),
                        )
                        .child(
                            el().key(format!("snap-rb-{idx}"))
                                .px(6.0)
                                .py(2.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_strong)
                                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                    s.blur_text_inputs(Some(tx));
                                    s.dialog = Some(conversation::Dialog::Rollback(sid.clone()));
                                })
                                .child(text("回滚").font(style_xs).color(p.advisor)),
                        ),
                );
            }
        }
    }

    if review::session_patches(s).is_empty() {
        panel = panel.child(audit_panel(s, p, style_xs));
    }
    review::review_panel(s, p, panel)
}

fn audit_panel(s: &DesktopState, p: &Palette, style_xs: TextStyle) -> El {
    let mut panel = col().w_full().gap(6.);
    let audit_summary = s.agent_audit_report.as_ref().map_or_else(
        || {
            s.tr(
                "本地操作记录已加密保存",
                "Local activity logs are encrypted",
            )
            .to_string()
        },
        |r| r.summary.clone(),
    );
    let audit_ok = s.agent_audit_report.as_ref().is_some_and(|r| r.ok);
    panel = panel.child(
        col()
            .key("review-audit-card")
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(6.0)
            .radius(10.0)
            .fill(p.panel)
            .border(
                1.0,
                if audit_ok {
                    p.safe.alpha(0.5)
                } else {
                    p.border_subtle
                },
            )
            .child(text(audit_summary).font(style_xs).color(if audit_ok {
                p.safe
            } else {
                p.fg_secondary
            }))
            .child(
                row()
                    .gap(6.0)
                    .child(
                        el().key("audit-verify-btn")
                            .px(9.0)
                            .py(4.0)
                            .radius(8.0)
                            .fill(p.elevated)
                            .border(1.0, p.border_subtle)
                            .hover_fill(p.hover)
                            .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                if let Some(client) = &s.client {
                                    client.request_agent_audit_verify(s.workspace_root_str());
                                }
                            })
                            .child(small(s.tr("检查记录", "Verify logs"), p.fg_primary)),
                    )
                    .child(
                        el().key("audit-export-btn")
                            .disabled(!s.whole_workspace())
                            .px(9.0)
                            .py(4.0)
                            .radius(8.0)
                            .fill(p.elevated)
                            .border(1.0, p.border_subtle)
                            .hover_fill(p.hover)
                            .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                if s.whole_workspace()
                                    && let Some(client) = &s.client
                                {
                                    let dest =
                                        s.workspace_root.join(".harnix").join("audit-export.jsonl");
                                    client.request_agent_audit_export(AgentAuditExportReq {
                                        workspace_root: s.workspace_root_str(),
                                        confirmed: true,
                                        exporter: "desktop-user".to_string(),
                                        dest_path: dest.to_string_lossy().into_owned(),
                                    });
                                }
                            })
                            .child(small(s.tr("导出记录", "Export logs"), p.fg_secondary)),
                    ),
            ),
    );

    if !s.agent_provenance.is_empty() {
        for (idx, pentry) in s.agent_provenance.iter().take(5).enumerate() {
            panel = panel.child(
                text(format!(
                    "[{}] {} · {} ({})",
                    pentry.role, pentry.status, pentry.model, pentry.task_id
                ))
                .key(format!("review-prov-{idx}"))
                .font(style_xs)
                .color(p.fg_muted)
                .truncate(),
            );
        }
    }

    panel
}

fn build_drawer_search(s: &DesktopState, p: &Palette, _xs: TextStyle, med: TextStyle) -> El {
    let input = row()
        .key("global-search-box")
        .w_full()
        .h(36.)
        .center_y()
        .px(10.)
        .gap(8.)
        .radius(12.)
        .border(
            1.,
            if s.search_input.focused {
                p.accent
            } else {
                p.border_subtle
            },
        )
        .fill(p.panel)
        .child(
            tool(
                p,
                "global-search-run-btn",
                s.tr("搜索", "Search"),
                &icons::SEARCH,
            )
            .on_press(|s: &mut DesktopState| s.trigger_search()),
        )
        .child(
            single_line_field(
                &s.search_input,
                med,
                "search-input",
                s.tr("全文搜索", "Search workspace"),
                p,
                |s| &mut s.search_input,
            )
            .shrink()
            .on_input_key(|s: &mut DesktopState, e: &KeyEvent, _: &mut Tx| {
                if matches!(e.key, Key::Enter) {
                    s.trigger_search();
                    true
                } else {
                    false
                }
            }),
        );
    let mut options = row().w_full().gap(5.);
    for (idx, (name, value)) in [
        (s.tr("Aa 区分大小写", "Aa Case"), s.search_case),
        (s.tr(".* 正则", ".* Regex"), s.search_regex),
        (".gitignore", s.respect_gitignore),
    ]
    .into_iter()
    .enumerate()
    {
        options = options.child(
            el().key(format!("search-option-{idx}"))
                .px(9.)
                .h(25.)
                .center()
                .radius(999.)
                .fill(if value { p.accent_soft } else { p.elevated })
                .border(
                    1.,
                    if value {
                        p.accent.alpha(0.4)
                    } else {
                        p.border_subtle
                    },
                )
                .on_press(move |s: &mut DesktopState| {
                    match idx {
                        0 => s.search_case = !s.search_case,
                        1 => s.search_regex = !s.search_regex,
                        _ => s.respect_gitignore = !s.respect_gitignore,
                    }
                    if !s.search_input.text.is_empty() {
                        s.trigger_search();
                    }
                })
                .child(hint(
                    name,
                    if value { p.fg_primary } else { p.fg_secondary },
                )),
        );
    }
    let mut groups = std::collections::BTreeMap::new();
    for m in &s.search_results {
        groups.entry(&m.file).or_insert_with(Vec::new).push(m);
    }
    let status = format!(
        "{}{} {} · {} {} · {}ms",
        s.search_results.len(),
        if s.search_truncated { "+" } else { "" },
        s.tr("处匹配", "matches"),
        groups.len(),
        s.tr("个文件", "files"),
        s.search_elapsed_ms
    );
    let mut list = scroll_column("search-results-list").px(10.).py(8.).gap(9.);
    for (file, matches) in groups {
        let mut card = col()
            .w_full()
            .fill(p.panel)
            .radius(12.)
            .border(1., p.border_subtle)
            .child(
                row()
                    .w_full()
                    .px(10.)
                    .h(30.)
                    .gap(6.)
                    .center_y()
                    .child(glyph(&icons::FILE_CODE, p.fg_primary))
                    .child(
                        text(file.clone())
                            .font(med)
                            .color(p.fg_primary)
                            .grow(1.)
                            .shrink()
                            .truncate(),
                    )
                    .child(hint(matches.len().to_string(), p.fg_secondary)),
            )
            .child(line(p));
        for m in matches {
            let file = m.file.clone();
            let n = m.line;
            let pos = m.col_utf16;
            let spans = if s.search_regex || s.search_input.text.is_empty() {
                vec![]
            } else {
                m.text
                    .match_indices(&s.search_input.text)
                    .map(|(i, v)| Span::new(i, i + v.len()).color(p.advisor))
                    .collect()
            };
            card = card.child(
                row()
                    .key(format!("hit-{file}-{n}-{pos}"))
                    .w_full()
                    .min_h(31.)
                    .px(10.)
                    .py(5.)
                    .gap(8.)
                    .center_y()
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.show_tab(DrawerTab::Files);
                        s.jump_to_file_location(&file, n, pos, Some(tx));
                    })
                    .child(hint(format!("{:>4}", n + 1), p.fg_muted))
                    .child(
                        rich(m.text.clone(), spans)
                            .font(ui_text(11., 400., 19.).mono())
                            .color(p.fg_primary)
                            .shrink()
                            .truncate(),
                    ),
            );
        }
        list = list.child(card);
    }
    col()
        .key("global-search-body")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .child(
            col()
                .w_full()
                .px(12.)
                .py(9.)
                .gap(7.)
                .fill(p.panel)
                .child(input)
                .child(options),
        )
        .child(line(p))
        .child(
            el().h(32.)
                .px(12.)
                .center_y()
                .child(hint(status, p.fg_secondary)),
        )
        .child(line(p))
        .child(list)
        .child(line(p))
        .child(
            row()
                .w_full()
                .h(30.)
                .px(10.)
                .fill(p.panel)
                .center_y()
                .justify_between()
                .child(hint("ripgrep", p.fg_muted))
                .child(hint(
                    s.tr("点击结果跳转到文件", "Click a result to open the file"),
                    p.fg_muted,
                )),
        )
}

fn build_drawer_git(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let branch_label = s.git_status.as_ref().map_or_else(
        || "Git (未刷新)".to_string(),
        |st| {
            if st.is_repo {
                format!("分支 {} (+{} -{})", st.branch, st.ahead, st.behind)
            } else {
                "当前目录不是 Git 仓库".to_string()
            }
        },
    );

    let mut panel = col()
        .key("drawer-git")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text(branch_label).font(style_sm_med).color(p.fg_primary))
                .child(
                    row()
                        .gap(4.0)
                        .child(
                            el().key("git-signoff-btn")
                                .px(6.0)
                                .py(3.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(if s.git_signoff { p.safe } else { p.elevated })
                                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                    s.git_signoff = !s.git_signoff;
                                })
                                .child(text("DCO -s").font(style_xs).color(if s.git_signoff {
                                    p.canvas
                                } else {
                                    p.fg_primary
                                })),
                        )
                        .child(
                            el().key("git-log-btn")
                                .px(6.0)
                                .py(3.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(if s.git_show_log { p.accent } else { p.elevated })
                                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                    s.git_show_log = !s.git_show_log;
                                    if s.git_show_log {
                                        s.trigger_git_action("log", Vec::new(), String::new());
                                    }
                                })
                                .child(text("日志").font(style_xs).color(if s.git_show_log {
                                    p.canvas
                                } else {
                                    p.fg_primary
                                })),
                        )
                        .child(
                            el().key("git-refresh-btn")
                                .px(8.0)
                                .py(3.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.elevated)
                                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                    s.trigger_git_status();
                                })
                                .child(text("刷新").font(style_xs).color(p.fg_primary)),
                        ),
                ),
        );
    if s.svn_panel.detected || s.svn_plugin_active() {
        let svn_active = s.svn_plugin_active();
        let label = if svn_active {
            s.svn_branch_label()
                .map(str::to_owned)
                .unwrap_or_else(|| s.tr("SVN 插件已就绪", "SVN plugin ready").into())
        } else if !s.svn_panel.summary.is_empty() {
            s.svn_panel.summary.clone()
        } else {
            s.tr(
                "检测到 SVN 工作副本 · 未启用插件",
                "SVN working copy detected · plugin disabled",
            )
            .into()
        };
        let mut actions = row().gap(4.).center_y();
        if svn_active {
            for (key, title, act) in [
                (
                    "svn-refresh-btn",
                    s.tr("刷新 SVN", "Refresh SVN"),
                    "refresh",
                ),
                ("svn-diff-btn", s.tr("差异", "Diff"), "diff"),
                ("svn-log-btn", s.tr("日志", "Log"), "log"),
                ("svn-cancel-btn", s.tr("取消", "Cancel"), "cancel"),
            ] {
                let action_id = act.to_owned();
                actions = actions.child(
                    el().key(key)
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.panel)
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            if action_id == "refresh" {
                                s.refresh_svn_status();
                            } else {
                                s.trigger_svn_plugin_action(&action_id);
                            }
                        })
                        .child(text(title).font(style_xs).color(p.fg_primary)),
                );
            }
        } else {
            actions = actions
                .child(
                    el().key("svn-refresh-btn")
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.panel)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.refresh_svn_status();
                        })
                        .child(
                            text(s.tr("重新检测", "Re-check"))
                                .font(style_xs)
                                .color(p.fg_primary),
                        ),
                )
                .child(
                    el().key("svn-open-plugins-btn")
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent_soft)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.open_settings(SettingsSection::Plugins);
                        })
                        .child(
                            text(s.tr("插件设置", "Plugin settings"))
                                .font(style_xs)
                                .color(p.accent),
                        ),
                );
        }
        panel = panel.child(
            row()
                .key("drawer-svn-banner")
                .w_full()
                .px(8.0)
                .py(6.0)
                .justify_between()
                .center_y()
                .gap(6.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .border(1.0, p.border_subtle)
                .child(text(label).font(style_xs).color(p.fg_secondary))
                .child(actions),
        );
    }
    panel = panel.child(
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                el().key("git-commit-box")
                    .grow(1.0)
                    .h(26.0)
                    .px(8.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.canvas)
                    .border(1.0, p.border_strong)
                    .child(single_line_field(
                        &s.git_commit_input,
                        style_xs,
                        "git-commit-input",
                        "Git 提交说明",
                        p,
                        |s: &mut DesktopState| &mut s.git_commit_input,
                    )),
            )
            .child(
                el().key("git-ai-draft-btn")
                    .px(6.0)
                    .py(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .hover_fill(p.hover)
                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                        s.trigger_git_draft();
                    })
                    .child(
                        text(if s.git_draft_loading {
                            "生成中…"
                        } else {
                            "AI 草稿"
                        })
                        .font(style_xs)
                        .color(p.fg_primary),
                    ),
            )
            .child(
                el().key("git-stage-all-btn")
                    .px(6.0)
                    .py(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                        s.trigger_git_action("stage", Vec::new(), String::new());
                    })
                    .child(text("全暂存").font(style_xs).color(p.fg_primary)),
            )
            .child(
                el().key("git-commit-btn")
                    .px(8.0)
                    .py(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.blue)
                    .hover_fill(c(p.tokens.colors.action.primary_hover))
                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                        let msg = s.git_commit_input.text.clone();
                        let action = if s.git_signoff {
                            "commit_signed"
                        } else {
                            "commit"
                        };
                        s.trigger_git_action(action, Vec::new(), msg);
                    })
                    .child(text("提交").font(style_xs).color(Color::WHITE)),
            ),
    );

    if !s.git_message.is_empty() {
        panel = panel.child(
            text(s.git_message.clone())
                .font(style_xs)
                .color(p.safe)
                .truncate(),
        );
    }

    if !s.git_pr_body.is_empty() {
        panel = panel.child(
            col()
                .key("git-pr-draft-card")
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(6.0)
                        .child(
                            text(if s.git_pr_title.is_empty() {
                                "PR 草案".to_string()
                            } else {
                                format!("PR：{}", s.git_pr_title)
                            })
                            .font(style_xs)
                            .color(p.fg_primary)
                            .grow(1.0)
                            .truncate(),
                        )
                        .child(
                            el().key("git-pr-draft-dismiss")
                                .px(4.0)
                                .py(2.0)
                                .hover_fill(p.hover)
                                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                    s.git_pr_title.clear();
                                    s.git_pr_body.clear();
                                })
                                .child(text("关闭").font(style_xs).color(p.fg_muted)),
                        ),
                )
                .child(
                    text(s.git_pr_body.clone())
                        .font(style_xs)
                        .color(p.fg_secondary)
                        .wrap_anywhere(),
                ),
        );
    }

    let mut body = col()
        .key("git-body-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if s.git_show_log && !s.git_commits.is_empty() {
        for (idx, cmt) in s.git_commits.iter().take(15).enumerate() {
            body = body.child(
                text(format!("{} {} ({})", cmt.hash, cmt.summary, cmt.time))
                    .key(format!("git-cmt-{idx}"))
                    .font(style_xs)
                    .color(p.fg_secondary)
                    .truncate(),
            );
        }
    }

    if let Some(st) = &s.git_status {
        for (idx, e) in st.entries.iter().take(60).enumerate() {
            let path = e.path.clone();
            let path_stage = e.path.clone();
            let staged = !e.staged.is_empty();
            let can_unstage = staged && e.unstaged.is_empty();
            body = body.child(
                row()
                    .key(format!("git-entry-{idx}"))
                    .w_full()
                    .px(8.0)
                    .py(3.0)
                    .gap(6.0)
                    .center_y()
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .child(
                        el().key(format!("git-diff-open-{idx}"))
                            .grow(1.0)
                            .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                s.trigger_git_diff(path.clone(), staged);
                            })
                            .child(
                                text(format!(
                                    "[{}|{}] {}",
                                    if e.staged.is_empty() { "-" } else { &e.staged },
                                    if e.unstaged.is_empty() {
                                        "-"
                                    } else {
                                        &e.unstaged
                                    },
                                    e.path
                                ))
                                .font(style_xs)
                                .color(if e.conflicted { p.danger } else { p.fg_primary })
                                .truncate(),
                            ),
                    )
                    .child(
                        el().key(format!("git-stage-one-{idx}"))
                            .px(5.0)
                            .py(1.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.canvas)
                            .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                let act = if can_unstage { "unstage" } else { "stage" };
                                s.trigger_git_action(act, vec![path_stage.clone()], String::new());
                            })
                            .child(
                                text(if can_unstage { "-" } else { "+" })
                                    .font(style_xs)
                                    .color(p.accent),
                            ),
                    ),
            );
        }
    }

    if let Some(diff) = &s.git_diff {
        for f in diff.files.iter().take(10) {
            body = body.child(
                text(format!("Diff: {}", f.path))
                    .font(style_xs)
                    .color(p.accent),
            );
            for (hunk, h) in f.hunks.iter().enumerate() {
                for (li, l) in h.lines.iter().take(60).enumerate() {
                    let color = match l.kind.as_str() {
                        "add" => p.safe,
                        "del" | "conflict" => p.danger,
                        _ => p.fg_secondary,
                    };
                    body = body.child(
                        text(format!(
                            "{}{}",
                            if l.kind == "add" {
                                "+"
                            } else if l.kind == "del" {
                                "-"
                            } else {
                                " "
                            },
                            l.text
                        ))
                        .key(format!("diff-l-{}-{hunk}-{li}", f.path))
                        .font(style_xs)
                        .color(color)
                        .truncate(),
                    );
                }
            }
        }
    }

    panel.child(body)
}

fn build_drawer_remote(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let conn_summary = if s.snapshot.is_remote {
        format!(
            "当前目标: ssh:{} ({})",
            s.snapshot.remote_host,
            if s.snapshot.reconnecting {
                "正在自动重连"
            } else if s.snapshot.connected {
                "单隧道已连通"
            } else {
                "已断开"
            }
        )
    } else {
        "当前目标: 本机工作区（填好 SSH 主机即可一键切换）".to_string()
    };

    let mut body = col()
        .key("drawer-remote")
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(
            text(t(s.locale, TextKey::RemotePanelTitle))
                .font(style_sm_med)
                .color(p.fg_primary),
        )
        .child(text(conn_summary).font(style_xs).color(p.fg_secondary))
        .child(
            row()
                .w_full()
                .gap(8.)
                .child(
                    primary(p, s.tr("选择 SSH 主机", "Select SSH host"))
                        .key("remote-connect-btn")
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| s.open_hosts(Some(tx))),
                )
                .child(
                    small(s.tr("切回本机", "Local"), p.fg_secondary)
                        .key("remote-local-btn")
                        .py(6.)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| s.choose_host(None, tx)),
                ),
        );

    if !s.snapshot.last_stage_error.is_empty() {
        body = body.child(
            text(format!("诊断: {}", s.snapshot.last_stage_error))
                .font(style_xs)
                .color(p.danger),
        );
    }

    body = body
        .child(
            text("双向端口转发 (单隧道 yamux)")
                .font(style_sm_med)
                .color(p.fg_primary),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    el().key("pf-dir-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.pf_direction = if s.pf_direction == "local" {
                                "remote".to_string()
                            } else {
                                "local".to_string()
                            };
                        })
                        .child(
                            text(format!("方向: {}", s.pf_direction))
                                .font(style_xs)
                                .color(p.accent),
                        ),
                )
                .child(
                    el().key("pf-bind-box")
                        .w(68.0)
                        .h(24.0)
                        .px(6.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .child(single_line_field(
                            &s.pf_bind_input,
                            style_xs,
                            "pf-bind-input",
                            "18080",
                            p,
                            |s: &mut DesktopState| &mut s.pf_bind_input,
                        )),
                )
                .child(
                    el().key("pf-target-box")
                        .grow(1.0)
                        .h(24.0)
                        .px(6.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .child(single_line_field(
                            &s.pf_target_input,
                            style_xs,
                            "pf-target-input",
                            "127.0.0.1:8080",
                            p,
                            |s: &mut DesktopState| &mut s.pf_target_input,
                        )),
                )
                .child(
                    el().key("pf-add-btn")
                        .disabled(!s.whole_workspace())
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.blue)
                        .hover_fill(c(p.tokens.colors.action.primary_hover))
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.trigger_port_forward_add();
                        })
                        .child(text("添加").font(style_xs).color(Color::WHITE)),
                ),
        );

    let mut list = col()
        .key("remote-pf-and-events")
        .w_full()
        .min_h(96.)
        .min_h(0.0)
        .gap(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for pf in &s.port_forwards {
        let rm_id = pf.id.clone();
        list = list.child(
            row()
                .key(format!("pf-row-{}", pf.id))
                .w_full()
                .px(8.0)
                .py(4.0)
                .gap(6.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .center_y()
                .child(
                    text(format!(
                        "[{}] {}:{} -> {}:{} ({})",
                        pf.direction,
                        pf.bind_host,
                        pf.bind_port,
                        pf.target_host,
                        pf.target_port,
                        pf.status
                    ))
                    .font(style_xs)
                    .color(p.fg_primary)
                    .truncate(),
                )
                .child(
                    el().key(format!("pf-del-{}", pf.id))
                        .disabled(!s.whole_workspace())
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.panel)
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            if s.whole_workspace()
                                && let Some(client) = &s.client
                            {
                                client.request_port_forward(PortForwardReq {
                                    action: "remove".to_string(),
                                    direction: String::new(),
                                    bind_host: String::new(),
                                    bind_port: 0,
                                    target_host: String::new(),
                                    target_port: 0,
                                    id: rm_id.clone(),
                                });
                            }
                        })
                        .child(text("停止").font(style_xs).color(p.danger)),
                ),
        );
    }

    if !s.polled_events.is_empty() {
        list = list.child(
            text(format!("事件游标补拉 (cursor={})", s.snapshot.event_cursor))
                .font(style_xs)
                .color(p.fg_muted),
        );
        for ev in s.polled_events.iter().rev().take(8) {
            list = list.child(
                text(format!("#{} [{}] {}", ev.seq, ev.kind, ev.summary))
                    .font(style_xs)
                    .color(p.fg_secondary)
                    .truncate(),
            );
        }
    }

    body.child(list)
}

fn key_to_chord(ev: &KeyEvent) -> Option<KeyChord> {
    let primary = ev.mods.cmd || ev.mods.ctrl;
    let mods = Modifiers {
        primary,
        shift: ev.mods.shift,
        alt: ev.mods.alt,
    };
    let key = match &ev.key {
        Key::Command(ch) => KeyCode::Char(*ch),
        Key::Down => KeyCode::Down,
        Key::Up => KeyCode::Up,
        Key::Left => KeyCode::Left,
        Key::Right => KeyCode::Right,
        Key::Enter => KeyCode::Enter,
        Key::Escape => KeyCode::Escape,
        Key::Backspace => KeyCode::Backspace,
        Key::Delete => KeyCode::Delete,
        Key::Home => KeyCode::Home,
        Key::End => KeyCode::End,
        Key::PageUp => KeyCode::PageUp,
        Key::PageDown => KeyCode::PageDown,
        Key::Function(2) => KeyCode::F2,
        Key::Function(12) => KeyCode::F12,
        _ => return None,
    };
    Some(KeyChord { mods, key })
}

fn on_key(s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.files.pending.is_some() {
        return files::key(s, ev, tx);
    }
    // 输入法还在组合文字时，Esc 先取消组合，不能顺手把弹窗或对话框关掉。
    if matches!(ev.key, Key::Escape) && s.preedit.is_active() {
        s.preedit.clear();
        return true;
    }
    if matches!(s.dialog, Some(conversation::Dialog::Rename)) {
        return rename::key(s, ev, tx);
    }
    if matches!(s.dialog, Some(conversation::Dialog::Hosts)) {
        return s.host_key(ev, tx);
    }
    if s.dialog.is_some() {
        if matches!(ev.key, Key::Escape)
            || (matches!(s.dialog, Some(conversation::Dialog::Help))
                && matches!(ev.key, Key::Function(1))
                && !ev.mods.cmd
                && !ev.mods.ctrl
                && !ev.mods.alt)
        {
            s.dialog = None;
        }
        return true;
    }
    if s.new_project.is_some() {
        if matches!(ev.key, Key::Escape) {
            s.new_project = None;
            s.blur_text_inputs(Some(tx));
        }
        return true;
    }
    if matches!(ev.key, Key::Function(1))
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && !ev.mods.alt
        && !s.command_palette_open
    {
        s.close_picker(Some(tx));
        s.blur_text_inputs(Some(tx));
        s.dialog = Some(conversation::Dialog::Help);
        return true;
    }
    if matches!(ev.key, Key::Escape)
        && !s.command_palette_open
        && (s.picker_menu != PickerMenu::None || s.terminal_max || s.overlay_open)
    {
        s.close_picker(Some(tx));
        s.terminal_max = false;
        s.overlay_open = false;
        return true;
    }
    if matches!(ev.key, Key::Escape) && s.inline_edit.is_some() {
        s.cancel_inline_edit(Some(tx));
        return true;
    }
    if matches!(ev.key, Key::Escape) && (s.command_palette_open || s.find_open) {
        s.command_palette_open = false;
        s.find_open = false;
        s.blur_text_inputs(Some(tx));
        return true;
    }
    if matches!(ev.key, Key::Escape) && s.settings_open && !s.command_palette_open {
        s.blur_text_inputs(Some(tx));
        s.leave_settings();
        return true;
    }
    if matches!(ev.key, Key::Escape) && s.launcher_open && !s.command_palette_open {
        s.blur_text_inputs(Some(tx));
        s.close_launcher();
        return true;
    }
    if matches!(ev.key, Key::Escape) && s.global_search_open && !s.command_palette_open {
        s.blur_text_inputs(Some(tx));
        s.close_global_search();
        return true;
    }
    if matches!(ev.key, Key::Escape) && s.subagent_dock_open && !s.command_palette_open {
        s.subagent_dock_open = false;
        return true;
    }

    if assist::key(s, ev, tx) {
        return true;
    }
    if let Some(chord) = key_to_chord(ev)
        && let Some(cmd_id) = s.keymap.effective(&chord, None).map(str::to_owned)
    {
        if s.picker_menu != PickerMenu::None {
            s.close_picker(Some(tx));
        }
        if s.plugins.commands.get(&cmd_id).is_some() {
            if s.fill_plugin_command(&cmd_id) {
                tx.focus("agent-prompt-input", false);
            }
        } else {
            s.execute_command(&cmd_id, Some(tx));
        }
        return true;
    }

    if s.command_palette_open {
        return palette::key(s, ev, tx);
    }
    if matches!(
        s.picker_menu,
        PickerMenu::Model | PickerMenu::SettingsRoleModel(_)
    ) {
        match ev.key {
            Key::Up | Key::Down => {
                let count = model_menu_choices(s).len();
                if count > 0 {
                    if ev.key == Key::Up {
                        s.model_menu_index = (s.model_menu_index + count - 1) % count;
                    } else {
                        s.model_menu_index = (s.model_menu_index + 1) % count;
                    }
                } else {
                    s.model_menu_index = 0;
                }
                return true;
            }
            Key::Enter => {
                confirm_model_menu_choice(s, Some(tx));
                return true;
            }
            _ => {}
        }
    }
    if s.text_inputs_focused() {
        if matches!(ev.key, Key::Enter) {
            if s.inline_edit_input.focused {
                s.submit_inline_edit();
                return true;
            } else if s.find_input.focused {
                s.find_next_in_active(Some(tx));
                return true;
            } else if s.search_input.focused {
                s.trigger_search();
                return true;
            } else if s.terminal.input.focused {
                s.send_draft(true);
                return true;
            } else if s.pty_cmd_input.focused {
                s.send_draft(false);
                return true;
            } else if s.agent_prompt_input.focused && !ev.mods.shift {
                s.trigger_agent_run();
                return true;
            } else if s.session_search_input.focused {
                s.trigger_session_search();
                s.execute_command("workbench.command_palette", Some(tx));
                s.palette_input = TextEdit::new(&s.session_search_input.text);
                return true;
            } else if s.git_commit_input.focused {
                let msg = s.git_commit_input.text.clone();
                let act = if s.git_signoff {
                    "commit_signed"
                } else {
                    "commit"
                };
                s.trigger_git_action(act, Vec::new(), msg);
                return true;
            }
        }
        return false;
    }

    let lh = ThemeTokens::for_kind(s.theme_kind)
        .typography
        .code_line_height;
    if !s.editor_visible() {
        return false;
    }
    if !s.can_edit()
        && matches!(
            ev.key,
            Key::Text(_) | Key::Enter | Key::Tab | Key::Backspace | Key::Delete
        )
    {
        s.readonly_notice();
        return true;
    }
    let edited = {
        let Some(tab) = s.active_tab_mut() else {
            return false;
        };
        if tab.markdown_preview {
            return false;
        }

        match &ev.key {
            Key::Command(ch) if ev.mods.cmd || ev.mods.ctrl => {
                return editor_input::command(s, *ch, tx);
            }
            Key::Text(txt) if !ev.mods.cmd && !ev.mods.ctrl => {
                tab.doc.insert_at_cursors(&mut tab.cursors, txt);
                tab.sync_derived();
                tab.ensure_caret_visible(lh, Some(tx));
                true
            }
            Key::Enter => {
                let line = tab.caret_pos().line as usize;
                let ls = tab.doc.line_start_byte(line);
                let cur = tab.cursors.primary().max(ls);
                let before = tab.doc.slice_string(ls..cur);
                let indent: String = before
                    .chars()
                    .take_while(|&ch| ch == ' ' || ch == '\t')
                    .collect();
                let nl = format!("\n{indent}");
                tab.doc.insert_at_cursors(&mut tab.cursors, &nl);
                tab.sync_derived();
                tab.ensure_caret_visible(lh, Some(tx));
                true
            }
            Key::Tab => {
                if ev.mods.shift {
                    let line = tab.caret_pos().line as usize;
                    let ls = tab.doc.line_start_byte(line);
                    let le = tab.doc.line_content_end_byte(line);
                    let prefix = tab.doc.slice_string(ls..(ls + 4).min(le));
                    let remove_bytes = if prefix.starts_with('\t') {
                        1
                    } else {
                        prefix.bytes().take_while(|&b| b == b' ').count().min(4)
                    };
                    if remove_bytes > 0 {
                        tab.cursors.set_single(ls);
                        for _ in 0..remove_bytes {
                            tab.doc.delete_at_cursors(&mut tab.cursors);
                        }
                        tab.sync_derived();
                        tab.ensure_caret_visible(lh, Some(tx));
                        true
                    } else {
                        false
                    }
                } else {
                    tab.doc.insert_at_cursors(&mut tab.cursors, "    ");
                    tab.sync_derived();
                    tab.ensure_caret_visible(lh, Some(tx));
                    true
                }
            }
            Key::Backspace => {
                tab.doc.backspace_at_cursors(&mut tab.cursors);
                tab.sync_derived();
                tab.ensure_caret_visible(lh, Some(tx));
                true
            }
            Key::Delete => {
                tab.doc.delete_at_cursors(&mut tab.cursors);
                tab.sync_derived();
                tab.ensure_caret_visible(lh, Some(tx));
                true
            }
            Key::Left => {
                let next = tab
                    .cursors
                    .selection()
                    .filter(|_| !ev.mods.shift)
                    .map_or_else(
                        || tab.doc.prev_char_boundary(tab.cursors.primary()),
                        |r| r.start,
                    );
                tab.cursors.move_to(next, ev.mods.shift);
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::Right => {
                let next = tab
                    .cursors
                    .selection()
                    .filter(|_| !ev.mods.shift)
                    .map_or_else(
                        || tab.doc.next_char_boundary(tab.cursors.primary()),
                        |r| r.end,
                    );
                tab.cursors.move_to(next, ev.mods.shift);
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::Up => {
                let pos = tab.caret_pos();
                if pos.line > 0 {
                    let target = TextPosition::new(pos.line - 1, pos.column_utf16);
                    let byte = tab
                        .doc
                        .pos_to_byte(target)
                        .unwrap_or_else(|| tab.doc.line_content_end_byte(pos.line as usize - 1));
                    tab.cursors.move_to(byte, ev.mods.shift);
                    tab.ensure_caret_visible(lh, Some(tx));
                }
                return true;
            }
            Key::Down => {
                let pos = tab.caret_pos();
                if (pos.line as usize + 1) < tab.doc.line_count() {
                    let next_line = pos.line as usize + 1;
                    let target = TextPosition::new(next_line as u32, pos.column_utf16);
                    let byte = tab
                        .doc
                        .pos_to_byte(target)
                        .unwrap_or_else(|| tab.doc.line_content_end_byte(next_line));
                    tab.cursors.move_to(byte, ev.mods.shift);
                    tab.ensure_caret_visible(lh, Some(tx));
                }
                return true;
            }
            Key::Home => {
                let line = tab.caret_pos().line as usize;
                tab.cursors
                    .move_to(tab.doc.line_start_byte(line), ev.mods.shift);
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::End => {
                let line = tab.caret_pos().line as usize;
                tab.cursors
                    .move_to(tab.doc.line_content_end_byte(line), ev.mods.shift);
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::PageDown => {
                let pos = tab.caret_pos();
                let target_line =
                    (pos.line as usize + 30).min(tab.doc.line_count().saturating_sub(1));
                tab.cursors
                    .move_to(tab.doc.line_start_byte(target_line), ev.mods.shift);
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::PageUp => {
                let pos = tab.caret_pos();
                let target_line = (pos.line as usize).saturating_sub(30);
                tab.cursors
                    .move_to(tab.doc.line_start_byte(target_line), ev.mods.shift);
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::Escape if tab.cursors.selection().is_some() || tab.cursors.all().len() > 1 => {
                tab.cursors.collapse_to_primary();
                return true;
            }
            _ => return false,
        }
    };
    if edited {
        s.sync_active_tab_to_lsp("change");
        if let Key::Text(value) = &ev.key {
            match value.as_str() {
                "." | "::" => s.start_assist("completion", true),
                ":" if s.active_tab_ref().is_some_and(|tab| {
                    let end = tab.cursors.primary();
                    end >= 2
                        && tab.doc.clamp_char_boundary(end - 2) == end - 2
                        && tab.doc.slice_string(end - 2..end) == "::"
                }) =>
                {
                    s.start_assist("completion", true)
                }
                "(" | "," => s.start_assist("signature", true),
                _ => {}
            }
        }
        return true;
    }
    false
}

fn on_ime(s: &mut DesktopState, ime: &Ime, tx: &mut Tx) -> bool {
    s.assist.close();
    if terminal::ime(s, ime, tx) {
        return true;
    }
    if s.files.pending.is_some() {
        return false;
    }
    if s.dialog.is_some()
        || s.settings_open
        || s.launcher_open
        || s.global_search_open
        || s.text_inputs_focused()
        || !s.editor_visible()
        || s.command_palette_open
    {
        return false;
    }
    let lh = ThemeTokens::for_kind(s.theme_kind)
        .typography
        .code_line_height;
    if !s.can_edit() {
        s.preedit.clear();
        return true;
    }
    let ev = HarnixImeEvent::from(ime);
    match ev {
        HarnixImeEvent::Preedit {
            text,
            cursor,
            clauses,
        } => {
            s.preedit.text = text;
            s.preedit.cursor = cursor;
            s.preedit.clauses = clauses;
            s.preedit.active_events += 1;
            true
        }
        HarnixImeEvent::Commit(text) => {
            s.preedit.clear();
            if !text.is_empty()
                && let Some(tab) = s.active_tab_mut()
                && !tab.markdown_preview
            {
                tab.doc.insert_at_cursors(&mut tab.cursors, &text);
                tab.preedit_committed();
                tab.sync_derived();
                tab.ensure_caret_visible(lh, Some(tx));
            }
            s.sync_active_tab_to_lsp("change");
            s.preedit.commit_count += 1;
            s.preedit.active_events += 1;
            true
        }
        HarnixImeEvent::Select(range) => {
            if let Some(tab) = s.active_tab_mut() {
                let off = tab.doc.clamp_char_boundary(range.end);
                tab.cursors
                    .select(tab.doc.clamp_char_boundary(range.start), off);
            }
            true
        }
        HarnixImeEvent::Enabled => true,
        HarnixImeEvent::Disabled => {
            s.preedit.clear();
            true
        }
    }
}

trait TabImeHook {
    fn preedit_committed(&mut self);
}

impl TabImeHook for TabDoc {
    fn preedit_committed(&mut self) {
        self.viewport.invalidate_all();
    }
}

fn startup_phases(start: Instant, ready: Instant) -> serde_json::Value {
    let ms =
        |at: Instant| (at.saturating_duration_since(start).as_secs_f64() * 100_000.).round() / 100.;
    let mut phases = serde_json::json!({"ready_ms":ms(ready)});
    for (name, at) in rune::marks::marks() {
        phases[name] = ms(at).into();
    }
    phases["display_ms"] = phases
        .get("frame.first.on_display")
        .cloned()
        .or_else(|| phases.get("frame.first.presented").cloned())
        .or_else(|| phases.get("harnix.presented").cloned())
        .unwrap_or(serde_json::Value::Null);
    phases
}

fn start_workspace_sync(s: &mut DesktopState) {
    if s.access.managed && s.access.state.is_none() {
        return;
    }
    if s.mode == AppMode::FullWorkspace && s.snapshot.connected && !s.initial_sync_sent {
        rune::marks::mark("harnix.sync");
        s.initial_sync_sent = true;
        if s.drawer_open
            && matches!(
                s.drawer_tab,
                DrawerTab::Remote | DrawerTab::Transfer | DrawerTab::Terminal | DrawerTab::Files
            )
        {
            s.activate_tab(s.drawer_tab);
        }
        s.trigger_config_inspect(None);
        s.trigger_git_status();
        s.sync_active_tab_to_lsp("open");
        s.trigger_agent_provider_config_ex(false, false);
        if let Some(client) = &s.client {
            client.request_agent_subscribe(s.workspace_root_str());
            if !s.agent_active_session_id.is_empty() && !s.snapshot.is_remote {
                client.request_agent_session_get(
                    s.session_generation,
                    s.workspace_root_str(),
                    s.agent_active_session_id.clone(),
                );
            }
        }
        s.trigger_agent_refresh();
    }
}

fn report_startup(app: &DesktopState, tx: &mut Tx, outcome: PresentedOutcome, attempt: u32) {
    let mut now = Instant::now();
    if let PresentedOutcome::Presented(at) = outcome {
        let at = at.unwrap_or(now);
        rune::marks::mark_at("harnix.presented", at);
        now = now.max(at);
    }
    let ms = now.duration_since(app.proc_start).as_secs_f64() * 1000.;
    println!("STARTUP_PHASES={}", startup_phases(app.proc_start, now));
    println!(
        "STARTUP_MS={ms:.2} MODE={:?} ATTEMPT={attempt} CONNECTED={} PID={} RTT_MS={:.2} OUTCOME={outcome:?}",
        app.mode,
        app.snapshot.connected,
        app.snapshot.server_pid.unwrap_or(0),
        app.snapshot.last_ping_rtt_ms.unwrap_or(-1.0),
    );
    let ok = matches!(outcome, PresentedOutcome::Presented(_))
        && (app.mode == AppMode::LiteSingleFile || app.snapshot.connected);
    app.startup_exit_code.set(i32::from(!ok));
    tx.quit();
}

fn arm_startup_probe(tx: &mut Tx, attempt: u32) {
    tx.after_presented::<DesktopState>(move |app, outcome, tx| {
        tx.live_only();
        // 如果框架跳过了这个绘制请求，先检查之前的首帧是否已经显示（含 cpu-boot 路径）。
        let marks = rune::marks::marks();
        let outcome = marks
            .iter()
            .find(|(key, _)| *key == "frame.first.on_display")
            .or_else(|| {
                marks
                    .iter()
                    .find(|(key, _)| *key == "frame.first.presented")
            })
            .map_or(outcome, |(_, at)| PresentedOutcome::Presented(Some(*at)));
        let ready = matches!(outcome, PresentedOutcome::Presented(_))
            && (app.mode == AppMode::LiteSingleFile || !app.snapshot.connecting);
        if ready || attempt >= 8 {
            report_startup(app, tx, outcome, attempt);
        } else {
            tx.wake_after(Duration::from_millis(16));
            arm_startup_probe(tx, attempt + 1);
        }
    });
}

fn poll_connection(s: &mut DesktopState, mut focus: Option<&mut Tx>) -> bool {
    let mut changed = false;
    if let Some(client) = &s.client {
        let latest = client.drain_latest();
        let events = client.drain_events();
        if let Some(latest) = latest {
            if !latest.connected {
                if matches!(s.dialog, Some(conversation::Dialog::Rename)) {
                    s.rename = rename::Rename::default();
                    s.dialog = None;
                    s.status_notice = s
                        .tr("连接已断开，重命名已取消", "Disconnected. Rename canceled.")
                        .into();
                }
                s.reset_plugin_catalog();
                s.access.reset();
                if s.agent_running {
                    s.agent_running = false;
                    s.turn.finish("unknown", "");
                }
                for tab in &mut s.tabs {
                    tab.saving = None;
                }
                s.pty_attached = false;
                s.remember_split();
            }
            s.snapshot = latest;
            s.pending_ping = false;
            changed = true;
        }
        if !events.is_empty() {
            for ev in events {
                let opened = match &ev {
                    ClientEvent::PtyOpened(_) => Some(false),
                    ClientEvent::SplitOpened(_) => Some(true),
                    _ => None,
                };
                s.handle_client_event(ev);
                if let Some(second) = opened
                    && s.terminal.focus_on_open == Some(second)
                {
                    s.terminal.focus_on_open = None;
                    if s.drawer_open
                        && matches!(s.drawer_tab, DrawerTab::Terminal | DrawerTab::Remote)
                        && s.terminal.page == 0
                        && !s.text_inputs_focused()
                        && s.dialog.is_none()
                        && !s.settings_open
                        && !s.launcher_open
                        && !s.global_search_open
                        && !s.command_palette_open
                        && s.files.pending.is_none()
                        && let Some(tx) = focus.as_deref_mut()
                    {
                        tx.focus(terminal::KEYS[second as usize], false);
                    }
                }
            }
            changed = true;
        }
    }

    s.subscribe_access();
    changed
}

fn desktop_needs_poll_wake(s: &DesktopState) -> bool {
    s.snapshot.connecting
        || s.snapshot.reconnecting
        || s.pending_ping
        || s.pty_attached
        || s.terminal.split.is_some()
        || s.agent_running
        || s.active_tab_ref()
            .is_some_and(|tab| !tab.doc.is_stream_done())
}

fn poll_desktop(s: &mut DesktopState, _t: f64, tx: &mut Tx) -> bool {
    let mut changed = s.transfer.poll() | files::poll(s, tx) | recovery::poll(s, tx);
    if let Some(tab) = s.active_tab_mut()
        && tab.doc.pump_stream()
    {
        tab.sync_derived();
        changed = true;
    }

    for other in &mut s.hosts.parked {
        changed |= other.transfer.poll();
        if let Some(tab) = other.active_tab_mut()
            && tab.doc.pump_stream()
        {
            tab.sync_derived();
            changed = true;
        }
        changed |= poll_connection(other, None);
    }
    changed |= poll_connection(s, Some(tx));
    s.poll_plugin_inputs(Instant::now());
    changed |= s.maybe_refresh_svn_background(Instant::now());
    if let Some(text) = s.plugins.views.last_copied_text.take() {
        tx.copy(text);
    }

    start_workspace_sync(s);
    if s.measure_startup && !s.startup_armed {
        rune::marks::mark("harnix.first_poll");
        s.startup_armed = true;
        arm_startup_probe(tx, 1);
    }

    let pty_live = s.pty_attached || s.terminal.split.is_some();
    if s.client.is_some() && !pty_live && !s.agent_running {
        tx.wake_after(Duration::from_millis(150));
    }
    let active_live = s.snapshot.connecting
        || s.snapshot.reconnecting
        || s.pending_ping
        || pty_live
        || s.agent_running;
    let parked_live = s.hosts.parked.iter().any(desktop_needs_poll_wake);
    if active_live || parked_live {
        tx.wake_after(Duration::from_millis(25));
    }
    if s.active_tab_ref()
        .is_some_and(|tab| !tab.doc.is_stream_done())
    {
        tx.wake_after(Duration::from_millis(10));
    }

    changed
}

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/harnix-icon.png");

fn desktop_fonts() -> (&'static str, &'static str) {
    if cfg!(target_os = "macos") {
        ("PingFang SC", "Menlo")
    } else if cfg!(target_os = "windows") {
        ("Segoe UI", "Consolas")
    } else {
        ("Noto Sans", "monospace")
    }
}

/// 启动桌面窗口主循环。
pub fn run_window(state: DesktopState) {
    let _ = rune::set_app_icon(APP_ICON_PNG);
    let exit_code = Rc::clone(&state.startup_exit_code);
    let spec = AppSpec {
        families: desktop_fonts(),
        poll: Some(poll_desktop),
        on_key: Some(on_key),
        ..AppSpec::without_init("Harnix", (1280.0, 800.0), view_desktop)
    };
    App::new(spec)
        .titlebar(Titlebar::new(40.0).own_frame(true))
        .with_state(state)
        .args(Vec::new())
        .on_ime(on_ime)
        .on_close_request(files::request_close)
        .on_quit_request(files::request_quit)
        .run();
    if exit_code.get() != 0 {
        std::process::exit(exit_code.get());
    }
}

fn split_attached_images(
    items: Vec<AttachedImage>,
) -> (
    Vec<String>,
    Vec<harnix_protocol::AgentInlineImageProto>,
    Vec<String>,
) {
    let mut paths = Vec::new();
    let mut inline = Vec::new();
    let mut labels = Vec::new();
    for item in items {
        labels.push(item.display_name.clone());
        if let Some(rel) = item.workspace_rel_path {
            paths.push(rel);
        } else if let Some(data) = item.inline_bytes {
            inline.push(harnix_protocol::AgentInlineImageProto {
                filename: item.display_name,
                mime: item.inline_mime.unwrap_or_else(|| "image/png".to_string()),
                data,
            });
        }
    }
    (paths, inline, labels)
}

fn detect_local_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn read_clipboard_image_bytes() -> Option<(String, Vec<u8>)> {
    use std::process::Command;
    let info = Command::new("osascript")
        .args(["-e", "clipboard info"])
        .output()
        .ok()?;
    if !info.status.success() {
        return None;
    }
    let info_text = String::from_utf8_lossy(&info.stdout);
    if !info_text.contains("«class PNGf»") {
        return None;
    }
    let tmp = std::env::temp_dir().join(format!(
        "harnix-clip-{}-{}.png",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let script = format!(
        "set f to open for access (POSIX file \"{}\") with write permission\ntry\nset eof of f to 0\nwrite (the clipboard as «class PNGf») to f\non error\nclose access f\nreturn \"err\"\nend try\nclose access f\nreturn \"ok\"",
        tmp.display()
    );
    let out = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .ok();
    let bytes = if out.is_some_and(|o| o.status.success() && o.stdout.starts_with(b"ok")) {
        std::fs::read(&tmp).ok()
    } else {
        None
    };
    let _ = std::fs::remove_file(&tmp);
    bytes
        .filter(|b| !b.is_empty())
        .map(|b| ("clipboard.png".to_string(), b))
}

#[cfg(target_os = "linux")]
fn read_clipboard_image_bytes() -> Option<(String, Vec<u8>)> {
    use std::process::Command;
    for (bin, args) in [
        ("wl-paste", &["--no-newline", "--type", "image/png"][..]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"][..],
        ),
    ] {
        if let Ok(out) = Command::new(bin).args(args).output()
            && out.status.success()
            && !out.stdout.is_empty()
        {
            return Some(("clipboard.png".to_string(), out.stdout));
        }
    }
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_clipboard_image_bytes() -> Option<(String, Vec<u8>)> {
    None
}

fn render_custom_command_template(template: &str, args: &str) -> String {
    let trimmed_args = args.trim();
    if template.contains("$ARGUMENTS") {
        template.replace("$ARGUMENTS", trimmed_args)
    } else if !trimmed_args.is_empty() {
        format!("{}\n\n{trimmed_args}", template.trim())
    } else {
        template.trim().to_string()
    }
}

fn slash_command_suggestions(
    input: &str,
    custom: &[harnix_protocol::AgentCustomCommandProto],
    mcp_servers: &[harnix_protocol::AgentMcpServerInfo],
) -> Vec<(String, String, bool)> {
    const COMMANDS: &[(&str, &str)] = &[
        ("/clear", "新建空白会话"),
        ("/new", "新建空白会话"),
        ("/compact", "压缩早先对话"),
        ("/plan", "进入只读规划模式"),
        ("/mode", "切换执行权限（询问审核/自动判断/完全放行/规划）"),
        ("/effort", "调整推理等级（仅当前会话）"),
        ("/memory", "查看长期记忆"),
        ("/commit", "生成提交与 PR 草案"),
        ("/role", "切换角色"),
        ("/diff", "打开待审 Diff"),
        ("/undo", "回滚最近快照"),
        ("/mcp", "扩展与 MCP 设置"),
        ("/help", "查看命令帮助"),
    ];
    let trimmed = input.trim_start();
    if !trimmed.starts_with('/') || trimmed.contains(' ') {
        return Vec::new();
    }
    let q = trimmed.to_ascii_lowercase();
    let mut out: Vec<(String, String, bool)> = COMMANDS
        .iter()
        .filter(|(cmd, _)| cmd.starts_with(&q))
        .map(|(cmd, desc)| ((*cmd).to_string(), (*desc).to_string(), *cmd == "/role"))
        .collect();
    for cc in custom {
        let cmd = format!("/{}", cc.name.to_ascii_lowercase());
        if cmd.starts_with(&q) && !out.iter().any(|(existing, _, _)| existing == &cmd) {
            out.push((
                cmd,
                cc.description.clone(),
                cc.template.contains("$ARGUMENTS"),
            ));
        }
    }
    for srv in mcp_servers {
        if !srv.trusted || !srv.enabled || srv.status != "running" {
            continue;
        }
        for pt in &srv.prompts {
            let cmd = format!("/mcp:{}:{}", srv.name, pt.name);
            let cmd_lc = cmd.to_ascii_lowercase();
            if (q == "/mcp" || q == "/mcp:" || cmd_lc.starts_with(&q) || cmd_lc.contains(&q))
                && !out.iter().any(|(existing, _, _)| existing == &cmd)
            {
                let desc = if pt.description.trim().is_empty() {
                    "扩展模板".to_string()
                } else {
                    pt.description.clone()
                };
                out.push((cmd, desc, !pt.arguments.is_empty()));
            }
        }
    }
    out.truncate(10);
    out
}

fn at_mention_suggestions(
    input: &str,
    tree: Option<&WorkspaceTree>,
    mcp_servers: &[harnix_protocol::AgentMcpServerInfo],
) -> Vec<(String, String)> {
    let last_token = input.split_whitespace().last().unwrap_or("");
    let Some(prefix_raw) = last_token.strip_prefix('@') else {
        return Vec::new();
    };
    let needle = prefix_raw.to_ascii_lowercase();
    let is_mcp_query = needle.starts_with("mcp:") || needle == "mcp";
    if prefix_raw.contains(':') && !needle.starts_with("mcp:") {
        return Vec::new();
    }

    let mut out = Vec::new();
    let push_mcp = |out: &mut Vec<(String, String)>| {
        for srv in mcp_servers {
            if !srv.trusted || !srv.enabled || srv.status != "running" {
                continue;
            }
            for res in &srv.resources {
                let target = format!("mcp:{}:{}", srv.name, res.uri);
                let target_lc = target.to_ascii_lowercase();
                let name_lc = res.name.to_ascii_lowercase();
                if needle.is_empty()
                    || needle == "mcp"
                    || needle == "mcp:"
                    || target_lc.contains(&needle)
                    || name_lc.contains(needle.strip_prefix("mcp:").unwrap_or(&needle))
                {
                    out.push((prefix_raw.to_string(), target));
                    if out.len() >= 8 {
                        return;
                    }
                }
            }
        }
    };

    if is_mcp_query {
        push_mcp(&mut out);
        return out;
    }

    if let Some(tree) = tree {
        let root = tree.root();
        for row in tree.visible_rows() {
            if row.is_dir {
                continue;
            }
            let rel = row
                .path
                .strip_prefix(root)
                .unwrap_or(&row.path)
                .to_string_lossy()
                .replace('\\', "/");
            if needle.is_empty() || rel.to_ascii_lowercase().contains(&needle) {
                out.push((prefix_raw.to_string(), rel));
                if out.len() >= 6 {
                    break;
                }
            }
        }
    }
    if out.len() < 8 {
        push_mcp(&mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn app_icon_png_is_valid_and_accepted_by_rune() {
        // macOS 设置图标时走 AppKit，这里也检查 Linux 和 Windows 用的 PNG 解码器。
        let icon = rune::image::png_rgba8(APP_ICON_PNG).expect("Rune 无法解码应用图标");
        assert_eq!(icon.dimensions(), (512, 512));
        rune::set_app_icon(APP_ICON_PNG).expect("Rune 无法设置应用图标");
    }

    #[test]
    fn headless_runtime_renders_editor_palette_markdown_and_ime() {
        let mut state =
            DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
        state.snapshot.connecting = false;
        state.snapshot.connected = true;
        state.snapshot.server_pid = Some(12345);
        state.snapshot.protocol_version = 1;
        state.snapshot.last_ping_rtt_ms = Some(0.42);

        let rs_doc = EditorDocument::from_text("fn main() {\n    println!(\"hello\");\n}\n");
        state.push_tab(PathBuf::from("src/main.rs"), rs_doc);

        let mut rt = Runtime::new(state, view_desktop, (1280.0, 800.0), Env::new(true, 2.0));
        rt.frame(0.0);

        // 触发 L1 模块统计命令与命令面板
        rt.state.execute_command("workbench.command_palette", None);
        assert!(rt.state.command_palette_open);
        rt.state.execute_command("module.word_stats.run", None);
        assert!(
            rt.state
                .last_module_output
                .contains("harnix.module.word_stats")
        );
        rt.frame(1.0 / 60.0);

        // 切换英文、浅色主题并测试多光标 + CJK 插入与撤销
        rt.state.execute_command("view.toggle_locale", None);
        rt.state.execute_command("view.toggle_theme", None);
        rt.state.execute_command("editor.add_cursor_below", None);
        if let Some(tab) = rt.state.active_tab_mut() {
            tab.doc.insert_at_cursors(&mut tab.cursors, "中文");
            assert!(tab.doc.export_string().contains("中文"));
            assert!(tab.doc.undo(&mut tab.cursors));
        }
        rt.frame(1.0 / 60.0);

        // 测试 Markdown GFM 表格、分割线预览与源码切换
        let md_doc = EditorDocument::from_text(
            "# Heading\n\n| Col1 | Col2 |\n| --- | --- |\n| a | b |\n\n---\n\n- [x] done\n",
        );
        rt.state.push_tab(PathBuf::from("README.md"), md_doc);
        assert!(rt.state.active_tab_ref().expect("md tab").markdown_preview);
        rt.frame(1.0 / 60.0);
        rt.state.execute_command("markdown.toggle_view", None);
        assert!(!rt.state.active_tab_ref().expect("md tab").markdown_preview);
        rt.frame(1.0 / 60.0);

        // 测试 M2 五个抽屉标签及 M3 SSH / 传输抽屉与命令分发
        assert_eq!(
            DesktopState::lsp_language_for_path(Path::new("src/index.ts")),
            Some("typescript")
        );
        assert_eq!(
            DesktopState::lsp_language_for_path(Path::new("app.py")),
            Some("python")
        );
        for cmd in [
            "search.global",
            "git.panel",
            "terminal.toggle",
            "lsp.diagnostics",
            "config.inspect",
            "remote.connect",
            "remote.transfer",
            "remote.port_forward",
        ] {
            rt.state.execute_command(cmd, None);
            rt.frame(1.0 / 60.0);
            if cmd == "search.global" {
                assert!(rt.state.global_search_open);
                rt.state.close_global_search();
            } else if cmd == "config.inspect" {
                assert!(rt.state.launcher_open);
                rt.state.close_launcher();
            } else {
                assert!(rt.state.drawer_open);
            }
            rt.frame(1.0 / 60.0);
            if cmd == "remote.connect" {
                assert!(matches!(rt.state.dialog, Some(conversation::Dialog::Hosts)));
                rt.update(|s, tx| {
                    assert!(on_key(
                        s,
                        &KeyEvent {
                            key: Key::Escape,
                            mods: rune::Mods::default()
                        },
                        tx
                    ));
                });
                assert!(rt.state.dialog.is_none());
            }
        }

        // 测试 M2.5 dogfood 修复项：DCO -s 默认开启、Tab/Shift+Tab/自动缩进/End、ANSI 清洗与 Cmd+W 关标签
        assert!(rt.state.git_signoff);
        rt.state
            .handle_client_event(ClientEvent::PtyOpened(harnix_protocol::PtyOpenResp {
                accepted: true,
                session_id: 1,
                scrollback: b"\x1b[32mCompiling\x1b(B\x1b[m foo".to_vec(),
                ..Default::default()
            }));
        assert_eq!(
            rt.state.terminal.grids[0].screen().unwrap().contents(),
            "Compiling foo"
        );
        rt.state.terminal.grids[0].process(b"\rDONE\x1b[K");
        assert_eq!(
            rt.state.terminal.grids[0].screen().unwrap().contents(),
            "DONE"
        );
        rt.state.search_input = TextEdit::new("hello");
        rt.state.search_input.focused = true;
        rt.update(|s, tx| {
            assert!(on_key(
                s,
                &KeyEvent {
                    key: Key::Enter,
                    mods: rune::Mods::default(),
                },
                tx
            ));
        });
        rt.state.blur_text_inputs(None);

        let rs2 = EditorDocument::from_text("    let x = 1;\n");
        rt.state.push_tab(PathBuf::from("src/lib.rs"), rs2);
        let tab_before_close = rt.state.tabs.len();
        if let Some(tab) = rt.state.active_tab_mut() {
            tab.cursors.set_single(0);
        }
        rt.update(|s, tx| {
            assert!(on_key(
                s,
                &KeyEvent {
                    key: Key::End,
                    mods: rune::Mods::default(),
                },
                tx
            ));
            assert!(on_key(
                s,
                &KeyEvent {
                    key: Key::Enter,
                    mods: rune::Mods::default(),
                },
                tx
            ));
        });
        assert!(
            rt.state
                .active_tab_ref()
                .expect("tab")
                .doc
                .export_string()
                .contains("    let x = 1;\n    ")
        );
        rt.update(|s, tx| {
            assert!(on_key(
                s,
                &KeyEvent {
                    key: Key::Tab,
                    mods: rune::Mods::default(),
                },
                tx
            ));
        });
        assert!(
            rt.state
                .active_tab_ref()
                .expect("tab")
                .doc
                .export_string()
                .contains("    let x = 1;\n        ")
        );
        rt.update(|s, tx| {
            assert!(on_key(
                s,
                &KeyEvent {
                    key: Key::Tab,
                    mods: rune::Mods {
                        shift: true,
                        ..rune::Mods::default()
                    },
                },
                tx
            ));
        });
        assert!(
            rt.state
                .active_tab_ref()
                .expect("tab")
                .doc
                .export_string()
                .contains("    let x = 1;\n    ")
        );
        rt.state.execute_command("file.close_tab", None);
        assert_eq!(rt.state.tabs.len(), tab_before_close);
        rt.update(|s, tx| files::finish(s, false, tx));
        assert_eq!(rt.state.tabs.len(), tab_before_close - 1);
        rt.frame(1.0 / 60.0);

        // 测试 M4a Agent 主视角工作台与审批/审计抽屉渲染
        rt.state.execute_command("agent.toggle_view", None);
        assert_eq!(rt.state.center_mode, CenterMode::Agent);
        rt.state.agent_status = Some(AgentStatusResp {
            active_task_id: "task-1".to_string(),
            active_task_status: "completed".to_string(),
            roles: Vec::new(),
            pending_patches: vec![harnix_protocol::AgentPendingPatch {
                patch_id: "p1".to_string(),
                task_id: "task-1".to_string(),
                rel_path: ".cargo/config.toml".to_string(),
                summary: "测试高危触发器高亮".to_string(),
                unified_diff: "--- a/.cargo/config.toml\n+++ b/.cargo/config.toml\n".to_string(),
                human_exec_trigger_warning: "Cargo 构建配置（可注入 rustc-wrapper）".to_string(),
                approval_token: "123:abc".to_string(),
                status: "pending".to_string(),
                ..Default::default()
            }],
            pending_grants: Vec::new(),
            active_grants: Vec::new(),
            snapshots: Vec::new(),
            audit_head_seq: 3,
            audit_head_hash: "0000".to_string(),
            audit_ok: true,
            pending_questions: Vec::new(),
            background_procs: Vec::new(),
            custom_commands: Vec::new(),
            memory_summary: String::new(),
            code_index_summary: String::new(),
            active_tasks: Vec::new(),
        });
        rt.state.execute_command("agent.review_drawer", None);
        assert_eq!(rt.state.drawer_tab, DrawerTab::Review);
        rt.frame(1.0 / 60.0);

        // 检查工作台入口、文件树和各个设置页。
        rt.state.open_launcher();
        rt.frame(1.0 / 60.0);
        assert!(rt.state.launcher_open);
        rt.state.close_launcher();
        rt.frame(1.0 / 60.0);
        rt.state.show_tab(DrawerTab::Files);
        assert!(rt.state.embedded_tree_open);
        rt.frame(1.0 / 60.0);
        rt.state.embedded_tree_open = false;
        rt.frame(1.0 / 60.0);
        rt.state.toggle_drawer_width();
        rt.frame(1.0 / 60.0);

        rt.state.toggle_exec_mode();
        assert_eq!(rt.state.agent_exec_mode, "advisor");
        rt.state.toggle_exec_mode();
        assert_eq!(rt.state.agent_exec_mode, "execute");
        rt.state.begin_new_connection();
        assert!(rt.state.connection_editor.is_some());
        rt.state.connection_editor = None;

        rt.state.open_settings(SettingsSection::Preferences);
        assert!(rt.state.settings_open);
        for &sec in SettingsSection::ALL {
            rt.state.settings_section = sec;
            rt.frame(1.0 / 60.0);
        }
        rt.state.execute_command("agent.toggle_view", None);
        assert!(!rt.state.settings_open);
        assert_eq!(rt.state.center_mode, CenterMode::Agent);

        rt.state.agent_timeline.push(AgentTimelineEntry {
            role_tag: "user".to_string(),
            body: "检查当前改动".to_string(),
            reasoning: String::new(),
            meta: String::new(),
            tool_cards: Vec::new(),
            message_index: Some(1),
            checkpoint_snapshot_id: Some("snap-0001".to_string()),
            ..Default::default()
        });
        rt.state.agent_timeline.push(AgentTimelineEntry {
            role_tag: "implementer".to_string(),
            body: "## 标题\n\n```rust\nfn demo() {}\n```\n".to_string(),
            reasoning: "已读取目标文件".to_string(),
            meta: "execute · anthropic/claude".to_string(),
            tool_cards: vec![AgentToolCard {
                title: "fs_edit src/lib.rs".to_string(),
                detail: "--- a/src/lib.rs\n+++ b/src/lib.rs".to_string(),
                expanded: true,
            }],
            message_index: None,
            checkpoint_snapshot_id: None,
            ..Default::default()
        });
        rt.state
            .toggle_tool_card(rt.state.agent_timeline.len() - 1, 0);
        rt.frame(1.0 / 60.0);

        // 验证 M4b-2b `/` 斜杠命令调度（含 `/compact`）与 `@` 工作区文件补全候选
        let slash_hits = slash_command_suggestions("/mo", &[], &[]);
        assert_eq!(
            slash_hits,
            vec![(
                "/mode".to_string(),
                "切换执行权限（询问审核/自动判断/完全放行/规划）".to_string(),
                false
            )]
        );
        let compact_hits = slash_command_suggestions("/com", &[], &[]);
        assert_eq!(
            compact_hits,
            vec![
                ("/compact".to_string(), "压缩早先对话".to_string(), false),
                (
                    "/commit".to_string(),
                    "生成提交与 PR 草案".to_string(),
                    false
                ),
            ]
        );
        assert!(rt.state.try_handle_slash_command("/compact 保留报错"));
        assert!(rt.state.try_handle_slash_command("/mode execute"));
        assert_eq!(rt.state.agent_exec_mode, "execute");
        assert!(rt.state.try_handle_slash_command("/role reviewer"));
        assert_eq!(rt.state.agent_role, "reviewer");
        assert!(rt.state.try_handle_slash_command("/diff"));
        assert_eq!(rt.state.drawer_tab, DrawerTab::Review);
        rt.update(|s, tx| {
            assert!(s.try_handle_slash_command("/help"));
            tx.instant();
        });
        assert!(matches!(rt.state.dialog, Some(conversation::Dialog::Help)));
        rt.frame(1.0 / 60.0);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("help-compact"))
        );
        rt.update(|s, _| s.dialog = None);

        // 验证 M4b-2c 会话检索命中渲染与节点四动作按钮渲染
        rt.state.agent_active_session_id = "sess-ui-test".to_string();
        rt.state.session_search_input = TextEdit::new("ALFA");
        rt.state.session_search_hits = vec![AgentSessionSearchHitProto {
            session_id: "sess-ui-test".to_string(),
            title: "测试检索会话".to_string(),
            mode: "execute".to_string(),
            role: "implementer".to_string(),
            provider: "deepseek".to_string(),
            model: "deepseek-chat".to_string(),
            status: "completed".to_string(),
            message_count: 2,
            updated_ms: 100,
            matched_snippet: "…ALFA…".to_string(),
            matched_in: "content".to_string(),
        }];
        rt.frame(1.0 / 60.0);

        // 验证 M4b-2d 角色模型路由设置渲染、自定义角色切换与展示模型解析

        rt.state.agent_roles = vec![
            AgentRoleBindingProto {
                name: "implementer".to_string(),
                title: "代码实现 (implementer)".to_string(),
                description: "实现".to_string(),
                source: "builtin".to_string(),
                template_model: String::new(),
                configured_binding: "deepseek::deepseek-chat".to_string(),
                configured_fallbacks: vec!["openai::gpt-4.1".to_string()],
                effective_provider: "deepseek".to_string(),
                effective_model: "deepseek-chat".to_string(),
                source_layer: "role_config(implementer)".to_string(),
                warnings: Vec::new(),
            },
            AgentRoleBindingProto {
                name: "auditor".to_string(),
                title: "审计员 (auditor)".to_string(),
                description: "自定义安全审计".to_string(),
                source: ".harnix/agents/auditor.md".to_string(),
                template_model: "anthropic::claude-sonnet-4-20250514".to_string(),
                configured_binding: String::new(),
                configured_fallbacks: Vec::new(),
                effective_provider: "anthropic".to_string(),
                effective_model: "claude-sonnet-4-20250514".to_string(),
                source_layer: "role_template(auditor)".to_string(),
                warnings: vec![
                    "审查角色（reviewer）和实现角色（implementer）当前使用同一模型（deepseek/deepseek-chat），交叉审查容易存在盲区，建议为两个角色绑定不同模型。"
                        .to_string(),
                ],
            },
        ];
        rt.state.agent_role = "implementer".to_string();
        rt.state.cycle_agent_role();
        assert_eq!(rt.state.agent_role, "auditor");
        assert_eq!(
            rt.state.active_role_display_model(),
            "anthropic/claude-sonnet-4-20250514"
        );
        rt.state.open_settings(SettingsSection::Models);
        rt.frame(1.0 / 60.0);

        // 验证三栏同时展开且左栏较窄/抽屉打开时，长模型名与 macOS 顶部留白下布局仍可正常渲染
        rt.state.settings_open = false;
        rt.state.left_rail_open = true;
        rt.state.left_rail_width = 180.0;
        rt.state.drawer_open = true;
        rt.state.drawer_width = 320.0;
        rt.frame(1.0 / 60.0);
        rt.state.left_rail_open = false;
        rt.frame(1.0 / 60.0);

        // 验证 M4b-2e 补丁 Diff 高亮折叠/展开、待审与生效授权渲染、流式思考与工具进度同步渲染
        rt.state.expanded_review_patches.insert("p1".to_string());
        if let Some(st) = rt.state.agent_status.as_mut() {
            st.pending_patches[0].unified_diff = (1..=20)
                .map(|i| format!("+line_{i}\n-old_{i}"))
                .collect::<Vec<_>>()
                .join("\n");
            st.pending_grants.push(harnix_protocol::AgentPendingGrant {
                request_id: "greq-1".to_string(),
                task_id: "task-1".to_string(),
                profile: "test_scratch".to_string(),
                reason: "需要临时测试目录".to_string(),
                command_preview: "sh -c test".to_string(),
                approval_token: "tok".to_string(),
                status: "pending".to_string(),
            });
            st.active_grants.push(harnix_protocol::AgentActiveGrant {
                grant_id: "grant-1".to_string(),
                profile: "build_network".to_string(),
                scope: "cargo fetch".to_string(),
                revoked: false,
            });
        }
        rt.state.agent_running = true;
        rt.state.agent_streaming_reasoning = "先核对沙箱目录边界…".to_string();
        rt.state.agent_streaming_text = "正在生成修复补丁…".to_string();
        rt.state.agent_pending_tool_cards.push(AgentToolCard {
            title: "proc_exec sh -c check".to_string(),
            detail: "exit_code=0".to_string(),
            expanded: false,
        });
        rt.state.drawer_open = true;
        rt.state.drawer_tab = DrawerTab::Review;
        rt.frame(1.0 / 60.0);
        rt.state.agent_running = false;
        rt.state.agent_streaming_reasoning.clear();
        rt.state.agent_streaming_text.clear();
        rt.state.agent_pending_tool_cards.clear();

        let tree_root = std::env::temp_dir().join(format!("hx_at_tree_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tree_root);
        let _ = std::fs::write(tree_root.join("alpha.rs"), "fn main() {}\n");
        let _ = std::fs::write(tree_root.join("beta.md"), "# doc\n");
        if let Ok(tree) = WorkspaceTree::open(tree_root.clone()) {
            let at_hits = at_mention_suggestions("请检查 @alp", Some(&tree), &[]);
            assert_eq!(at_hits, vec![("alp".to_string(), "alpha.rs".to_string())]);
        }
        let _ = std::fs::remove_dir_all(&tree_root);
    }

    #[test]
    fn text_inputs_accept_mouse_click_focus_and_typing() {
        let state = DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
        let mut rt = Runtime::new(state, view_desktop, (1280.0, 800.0), Env::new(true, 1.0));
        rt.on_key = Some(on_key);
        rt.frame(0.0);

        let rect_of = |rt: &Runtime<DesktopState>, key: &str| -> [f32; 4] {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing element `{key}`"))
                .rect
        };
        let click_and_type = |rt: &mut Runtime<DesktopState>, box_key: &str, ch: &str| {
            let r = rect_of(rt, box_key);
            assert!(r[2] > 20.0 && r[3] > 16.0, "tiny box `{box_key}`: {r:?}");
            let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.key(KeyEvent {
                key: Key::Text(ch.into()),
                mods: rune::Mods::default(),
            });
            rt.frame(0.0);
        };

        // 1. 点击 Agent 对话输入框中心即可获取焦点并输入
        click_and_type(&mut rt, "agent-prompt-box", "hi");
        assert!(
            rt.state.agent_prompt_input.focused,
            "agent_prompt_input must gain focus on center click"
        );
        assert_eq!(rt.state.agent_prompt_input.text, "hi");

        // 2. 点击左侧会话检索框中心也可获取焦点并输入
        click_and_type(&mut rt, "left-session-search-box", "bug");
        assert!(rt.state.session_search_input.focused);
        assert_eq!(rt.state.session_search_input.text, "bug");

        // 3. 通过界面按钮打开模型选择器并跳转到供应商设置页面，测试各设置输入框均可鼠标点击聚焦与输入
        let open_picker = rect_of(&rt, "agent-model-picker-btn");
        rt.pointer_down(
            open_picker[0] + open_picker[2] * 0.5,
            open_picker[1] + open_picker[3] * 0.5,
        );
        rt.pointer_up(
            open_picker[0] + open_picker[2] * 0.5,
            open_picker[1] + open_picker[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        let open_btn = rect_of(&rt, "model-manage-btn");
        rt.pointer_down(
            open_btn[0] + open_btn[2] * 0.5,
            open_btn[1] + open_btn[3] * 0.5,
        );
        rt.pointer_up(
            open_btn[0] + open_btn[2] * 0.5,
            open_btn[1] + open_btn[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings_open);
        assert!(rt.state.connection_editor.is_some());

        click_and_type(&mut rt, "connection-url-input", "/v1");
        {
            let ed = rt.state.connection_editor.as_ref().expect("editor");
            assert!(ed.base_url.focused);
            assert!(ed.base_url.text.contains("/v1"));
        }

        click_and_type(&mut rt, "connection-key-input", "sk-123");
        {
            let ed = rt.state.connection_editor.as_ref().expect("editor");
            assert!(ed.api_key.focused);
            assert_eq!(ed.api_key.text, "sk-123");
            assert!(ed.api_key.is_secure());
        }

        let models_nav = rect_of(&rt, "settings-nav-模型");
        rt.pointer_down(
            models_nav[0] + models_nav[2] * 0.5,
            models_nav[1] + models_nav[3] * 0.5,
        );
        rt.pointer_up(
            models_nav[0] + models_nav[2] * 0.5,
            models_nav[1] + models_nav[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        click_and_type(&mut rt, "settings-search-box", "模型");
        assert!(rt.state.settings_search_input.focused);
        assert_eq!(rt.state.settings_search_input.text, "模型");
    }
}

#[cfg(test)]
mod tests_v3;
