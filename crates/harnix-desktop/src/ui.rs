//! M1 原生编辑器与轻量/完整工作台界面（基于 `rune` + `harnix-theme` + `harnix-editor` + `harnix-workspace`）。

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use harnix_core::TextPosition;
use harnix_editor::{
    CursorSet, DocumentBackend, EditorDocument, ExternalChangeState, HighlightKind, LanguageId,
    LocalDiskBackend, MarkdownBlock, MarkdownDocument, OpenPayload, SaveError, SyntaxHighlighter,
    ViewportCache, parse_markdown,
};
use harnix_protocol::{
    AgentAuditExportReq, AgentAuditVerifyResp, AgentCancelReq, AgentGrantDecisionReq,
    AgentMcpServerInfo, AgentMcpTrustReq, AgentMcpUpsertReq, AgentPatchDecisionReq,
    AgentProvenanceReq, AgentProvenanceSummary, AgentProviderConfigReq, AgentProviderPresetProto,
    AgentRoleBindingProto, AgentRoleBindingUpdateProto, AgentRollbackReq, AgentSessionBranchReq,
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
    App, AppSpec, Color, Cx, Drag, El, GrowthSpec, Ime, Key, KeyEvent, Phase, PresentedOutcome,
    ScrollSpec, Span, TextEdit, TextHighlight, TextStyle, Tx, col, el, memo, rich, row, text,
    text_input,
};

use crate::client::{ClientEvent, ConnectionSnapshot, DaemonClientHandle};
use crate::ime::{HarnixImeEvent, PreeditState};
use crate::launch::AppMode;
use crate::remote::RemoteTarget;

const VISIBLE_COLS: usize = 160;

/// 单个打开的标签页与对应文档状态。
pub struct TabDoc {
    pub path: PathBuf,
    pub remote_rel_path: Option<String>,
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
            path,
            remote_rel_path: None,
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

    fn from_remote(rel_path: String, modified_ms: u64, doc: EditorDocument) -> Self {
        let mut tab = Self::from_loaded(PathBuf::from(&rel_path), doc);
        tab.remote_rel_path = Some(rel_path);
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

/// 独立设置页面导航分类（三组：通用 / 服务与安全 / 系统）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    Preferences,
    Appearance,
    Shortcuts,
    Providers,
    Models,
    Extensions,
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
        Self::Providers,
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
            Self::Providers => "服务商与密钥",
            Self::Models => "模型与出境",
            Self::Extensions => "扩展与 MCP",
            Self::Security => "工作区与安全",
            Self::Server => "服务端与远程",
            Self::About => "关于 Harnix",
        }
    }

    const fn subtitle(self) -> &'static str {
        match self {
            Self::Preferences => "自定义默认工作流、语言与工作台行为",
            Self::Appearance => "切换深色 / 浅色主题与面板尺寸预设",
            Self::Shortcuts => "查看核心键盘快捷键与命令面板动作",
            Self::Providers => "配置云端服务商端点与 0600 本地加密凭据",
            Self::Models => "配置默认模型、推荐模型与 D60 数据出境策略",
            Self::Extensions => "托管外部 MCP 工具服务，按指纹锁定与显式信任启停",
            Self::Security => "管理 Agent 写盘策略、D65 工作区信任与防篡改审计链",
            Self::Server => "检查 harnixd 连接延时并管理 SSH 单隧道",
            Self::About => "版本、有线协议与安全架构说明",
        }
    }
}

/// Agent 时间线内可折叠工具调用摘要卡。
#[derive(Debug, Clone)]
pub struct AgentToolCard {
    pub title: String,
    pub detail: String,
    pub expanded: bool,
}

/// Agent 会话时间线单条消息卡片。
#[derive(Debug, Clone)]
pub struct AgentTimelineEntry {
    pub role_tag: String,
    pub body: String,
    pub reasoning: String,
    pub meta: String,
    pub tool_cards: Vec<AgentToolCard>,
    pub message_index: Option<usize>,
    pub checkpoint_snapshot_id: Option<String>,
}

/// 右侧工作抽屉的功能标签页（按 UI 原型组织，保留全部 M2/M3/M4a 能力）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawerTab {
    #[default]
    Launcher,
    Files,
    Review,
    Remote,
    Transfer,
    Search,
    Git,
    Terminal,
    Lsp,
}

impl DrawerTab {
    const ALL: &'static [Self] = &[
        Self::Launcher,
        Self::Files,
        Self::Review,
        Self::Remote,
        Self::Transfer,
        Self::Search,
        Self::Git,
        Self::Terminal,
        Self::Lsp,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Launcher => "快捷入口",
            Self::Files => "文件",
            Self::Review => "Diff 与审批",
            Self::Remote => "SSH 连接",
            Self::Transfer => "SFTP 传输",
            Self::Search => "搜索",
            Self::Git => "Git",
            Self::Terminal => "终端",
            Self::Lsp => "LSP",
        }
    }
}

/// 桌面工作台核心 UI 状态。
pub struct DesktopState {
    pub theme_kind: ThemeKind,
    pub locale: Locale,
    pub mode: AppMode,
    pub workspace_root: PathBuf,
    pub left_rail_open: bool,
    pub drawer_open: bool,
    pub drawer_wide: bool,
    pub drawer_tab: DrawerTab,
    pub embedded_tree_open: bool,
    pub tree_filter_input: TextEdit,
    pub left_rail_width: f32,
    pub drawer_width: f32,
    pub workspace_tree: Option<WorkspaceTree>,
    pub tabs: Vec<TabDoc>,
    pub active_tab: usize,
    pub preedit: PreeditState,
    pub command_palette_open: bool,
    pub palette_input: TextEdit,
    pub find_open: bool,
    pub find_input: TextEdit,
    pub replace_input: TextEdit,
    pub last_find_matches: usize,
    pub commands: CommandRegistry,
    pub keymap: Keymap,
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
    pub search_results: Vec<SearchMatch>,
    pub search_elapsed_ms: u64,
    pub search_truncated: bool,
    pub git_status: Option<GitStatusResp>,
    pub git_diff: Option<GitDiffResp>,
    pub git_commit_input: TextEdit,
    pub git_message: String,
    pub git_signoff: bool,
    pub git_commits: Vec<GitCommitSummary>,
    pub git_show_log: bool,
    pub pty_session_id: Option<u64>,
    pub pty_pid: u32,
    pub pty_attached: bool,
    pub pty_allow_osc52: bool,
    pub pty_output: String,
    pub pty_cmd_input: TextEdit,
    pub pty_sessions: Vec<PtySessionInfo>,
    pub lsp_status: Option<LspEnsureResp>,
    pub lsp_hover: String,
    pub lsp_diagnostics: Vec<LspDiagnostic>,
    pub lsp_symbols: Vec<LspSymbol>,
    pub lsp_last_ms: u64,
    pub lsp_doc_version: i32,
    pub lsp_synced_tabs: HashSet<PathBuf>,
    pub config_inspect: Option<ConfigInspectResp>,
    pub remote_host_input: TextEdit,
    pub remote_ws_input: TextEdit,
    pub remote_ssh_cfg_input: TextEdit,
    pub remote_sftp_mode: bool,
    pub remote_entries: Vec<FsEntry>,
    pub remote_cur_dir: String,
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
    pub agent_role: String,
    pub agent_provider: String,
    pub agent_model: String,
    pub agent_global_default_provider: String,
    pub agent_global_default_model: String,
    pub agent_exec_mode: String,
    pub agent_egress_mode: String,
    pub agent_presets: Vec<AgentProviderPresetProto>,
    pub agent_roles: Vec<AgentRoleBindingProto>,
    pub agent_role_binding_inputs: HashMap<String, TextEdit>,
    pub agent_role_fallback_inputs: HashMap<String, TextEdit>,
    pub agent_role_empty_input: TextEdit,
    pub agent_task_max_steps_input: TextEdit,
    pub agent_task_token_budget_input: TextEdit,
    pub agent_ignore_same_model_warning: bool,
    pub agent_sessions: Vec<AgentSessionSummaryProto>,
    pub session_search_input: TextEdit,
    pub session_search_hits: Vec<AgentSessionSearchHitProto>,
    pub agent_active_session_id: String,
    pub agent_prompt_input: TextEdit,
    pub agent_model_input: TextEdit,
    pub agent_base_url_input: TextEdit,
    pub agent_api_key_input: TextEdit,
    pub agent_running: bool,
    pub agent_active_task_id: String,
    pub agent_timeline: Vec<AgentTimelineEntry>,
    pub agent_pending_tool_cards: Vec<AgentToolCard>,
    pub agent_streaming_text: String,
    pub agent_streaming_reasoning: String,
    pub agent_status: Option<AgentStatusResp>,
    pub agent_audit_report: Option<AgentAuditVerifyResp>,
    pub agent_provenance: Vec<AgentProvenanceSummary>,
    pub agent_last_warnings: Vec<String>,
    pub expanded_review_patches: HashSet<String>,
    pub mcp_servers: Vec<AgentMcpServerInfo>,
    pub mcp_draft_name: TextEdit,
    pub mcp_draft_command: TextEdit,
    pub mcp_draft_args: TextEdit,
    pub mcp_draft_scope: String,
    pub mcp_draft_capabilities: TextEdit,
    pub client: Option<DaemonClientHandle>,
    pub measure_startup: bool,
    pub startup_armed: bool,
    pub startup_exit_code: Rc<Cell<i32>>,
    pub proc_start: Instant,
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
        let drawer_open = mode == AppMode::FullWorkspace;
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
            workspace_root,
            left_rail_open,
            drawer_open,
            drawer_wide: false,
            drawer_tab: if mode == AppMode::FullWorkspace {
                DrawerTab::Launcher
            } else {
                DrawerTab::Files
            },
            embedded_tree_open: true,
            tree_filter_input: TextEdit::new(""),
            left_rail_width: theme.layout.left_rail_default,
            drawer_width: theme.layout.drawer_default,
            workspace_tree,
            tabs: Vec::new(),
            active_tab: 0,
            preedit: PreeditState::default(),
            command_palette_open: false,
            palette_input: TextEdit::new(""),
            find_open: false,
            find_input: TextEdit::new(""),
            replace_input: TextEdit::new(""),
            last_find_matches: 0,
            commands,
            keymap: Keymap::default_platform(),
            module_host,
            last_module_output: String::new(),
            status_notice: String::new(),
            conflict_prompt: None,
            snapshot,
            pending_ping: false,
            initial_sync_sent: false,
            search_input: TextEdit::new(""),
            search_regex: false,
            search_case: false,
            search_results: Vec::new(),
            search_elapsed_ms: 0,
            search_truncated: false,
            git_status: None,
            git_diff: None,
            git_commit_input: TextEdit::new(""),
            git_message: String::new(),
            git_signoff: true,
            git_commits: Vec::new(),
            git_show_log: false,
            pty_session_id: None,
            pty_pid: 0,
            pty_attached: false,
            pty_allow_osc52: false,
            pty_output: String::new(),
            pty_cmd_input: TextEdit::new(""),
            pty_sessions: Vec::new(),
            lsp_status: None,
            lsp_hover: String::new(),
            lsp_diagnostics: Vec::new(),
            lsp_symbols: Vec::new(),
            lsp_last_ms: 0,
            lsp_doc_version: 0,
            lsp_synced_tabs: HashSet::new(),
            config_inspect: None,
            remote_host_input: TextEdit::new(""),
            remote_ws_input: TextEdit::new("."),
            remote_ssh_cfg_input: TextEdit::new(""),
            remote_sftp_mode: false,
            remote_entries: Vec::new(),
            remote_cur_dir: String::new(),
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
            settings_section: SettingsSection::Preferences,
            settings_search_input: TextEdit::new(""),
            agent_role: "implementer".to_string(),
            agent_provider: "deepseek".to_string(),
            agent_model: "deepseek-chat".to_string(),
            agent_global_default_provider: "deepseek".to_string(),
            agent_global_default_model: "deepseek-chat".to_string(),
            agent_exec_mode: "advisor".to_string(),
            agent_egress_mode: "cloud_direct".to_string(),
            agent_presets: Vec::new(),
            agent_roles: Vec::new(),
            agent_role_binding_inputs: HashMap::new(),
            agent_role_fallback_inputs: HashMap::new(),
            agent_role_empty_input: TextEdit::new(""),
            agent_task_max_steps_input: TextEdit::new("16"),
            agent_task_token_budget_input: TextEdit::new("500000"),
            agent_ignore_same_model_warning: false,
            agent_sessions: Vec::new(),
            session_search_input: TextEdit::new(""),
            session_search_hits: Vec::new(),
            agent_active_session_id: String::new(),
            agent_prompt_input: TextEdit::new(""),
            agent_model_input: TextEdit::new("deepseek-chat"),
            agent_base_url_input: TextEdit::new("https://api.deepseek.com"),
            agent_api_key_input: TextEdit::new(""),
            agent_running: false,
            agent_active_task_id: String::new(),
            agent_timeline: vec![AgentTimelineEntry {
                role_tag: "advisor".to_string(),
                body: "已就绪：左侧可管理历史会话，下方可切换 DeepSeek / Claude / OpenAI / 自定义兼容模型，或随时在「顾问 / 执行」模式间切换。".to_string(),
                reasoning: String::new(),
                meta: "M4b-1 日用版 · 影子快照与高危补丁保护开启".to_string(),
                tool_cards: Vec::new(),
                message_index: None,
                checkpoint_snapshot_id: None,
            }],
            agent_pending_tool_cards: Vec::new(),
            agent_streaming_text: String::new(),
            agent_streaming_reasoning: String::new(),
            agent_status: None,
            agent_audit_report: None,
            agent_provenance: Vec::new(),
            agent_last_warnings: Vec::new(),
            expanded_review_patches: HashSet::new(),
            mcp_servers: Vec::new(),
            mcp_draft_name: TextEdit::new(""),
            mcp_draft_command: TextEdit::new(""),
            mcp_draft_args: TextEdit::new(""),
            mcp_draft_scope: "project".to_string(),
            mcp_draft_capabilities: TextEdit::new("tools.read"),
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

    fn text_inputs_focused(&self) -> bool {
        self.palette_input.focused
            || self.find_input.focused
            || self.replace_input.focused
            || self.search_input.focused
            || self.git_commit_input.focused
            || self.pty_cmd_input.focused
            || self.remote_host_input.focused
            || self.remote_ws_input.focused
            || self.remote_ssh_cfg_input.focused
            || self.transfer_local_input.focused
            || self.transfer_remote_input.focused
            || self.transfer_exclude_input.focused
            || self.pf_bind_input.focused
            || self.pf_target_input.focused
            || self.agent_prompt_input.focused
            || self.agent_model_input.focused
            || self.agent_base_url_input.focused
            || self.agent_api_key_input.focused
            || self.tree_filter_input.focused
            || self.settings_search_input.focused
            || self.session_search_input.focused
            || self.mcp_draft_name.focused
            || self.mcp_draft_command.focused
            || self.mcp_draft_args.focused
            || self.mcp_draft_capabilities.focused
            || self.agent_task_max_steps_input.focused
            || self.agent_task_token_budget_input.focused
            || self.agent_role_binding_inputs.values().any(|t| t.focused)
            || self.agent_role_fallback_inputs.values().any(|t| t.focused)
    }

    fn blur_text_inputs(&mut self, tx: Option<&mut Tx>) {
        self.palette_input.focused = false;
        self.find_input.focused = false;
        self.replace_input.focused = false;
        self.search_input.focused = false;
        self.git_commit_input.focused = false;
        self.pty_cmd_input.focused = false;
        self.remote_host_input.focused = false;
        self.remote_ws_input.focused = false;
        self.remote_ssh_cfg_input.focused = false;
        self.transfer_local_input.focused = false;
        self.transfer_remote_input.focused = false;
        self.transfer_exclude_input.focused = false;
        self.pf_bind_input.focused = false;
        self.pf_target_input.focused = false;
        self.agent_prompt_input.focused = false;
        self.agent_model_input.focused = false;
        self.agent_base_url_input.focused = false;
        self.agent_api_key_input.focused = false;
        self.tree_filter_input.focused = false;
        self.settings_search_input.focused = false;
        self.session_search_input.focused = false;
        self.mcp_draft_name.focused = false;
        self.mcp_draft_command.focused = false;
        self.mcp_draft_args.focused = false;
        self.mcp_draft_capabilities.focused = false;
        self.agent_task_max_steps_input.focused = false;
        self.agent_task_token_budget_input.focused = false;
        for te in self.agent_role_binding_inputs.values_mut() {
            te.focused = false;
        }
        for te in self.agent_role_fallback_inputs.values_mut() {
            te.focused = false;
        }
        if let Some(tx) = tx {
            tx.blur();
        }
    }

    /// 打开或切换到指定磁盘文件。
    pub fn open_file(&mut self, path: &Path) {
        let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(idx) = self.tabs.iter().position(|tab| tab.path == canon) {
            self.active_tab = idx;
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
        let tab = TabDoc::from_loaded(path, doc);
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        if self.mode == AppMode::FullWorkspace {
            self.center_mode = CenterMode::Agent;
            self.drawer_open = true;
            self.drawer_tab = DrawerTab::Files;
        } else {
            self.center_mode = CenterMode::Editor;
        }
        self.status_notice.clear();
        self.sync_active_tab_to_lsp("open");
    }

    /// 原子保存当前标签页，并在遇到磁盘外部并发修改时弹出冲突解决条（FR-A18）。
    pub fn save_active(&mut self, force_overwrite: bool) {
        let idx = self.active_tab;
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        if !tab.doc.is_stream_done() {
            self.status_notice = "大文件仍在后台加载中，暂不允许保存".to_string();
            return;
        }
        if let Some(rel) = tab.remote_rel_path.clone()
            && self.snapshot.is_remote
        {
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
                self.status_notice = format!("正在远端保存 {rel}…");
            }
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
                tab.doc.mark_saved(new_sha);
                self.conflict_prompt = None;
                self.status_notice = format!("已保存 {}", tab.title);
                self.sync_active_tab_to_lsp("save");
            }
            Err(SaveError::ExternalConflict { .. }) => {
                self.conflict_prompt = Some(ConflictPrompt {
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

    /// 检测到外部修改时重新加载磁盘版本（放弃本地未保存缓冲）。
    pub fn reload_conflict_tab(&mut self) {
        let Some(prompt) = self.conflict_prompt.take() else {
            return;
        };
        let backend = LocalDiskBackend;
        match backend.open_document(&prompt.path) {
            Ok(OpenPayload::InMemory { text, meta }) => {
                if let Some(tab) = self.tabs.get_mut(prompt.tab_idx) {
                    tab.doc = EditorDocument::from_loaded_text(&text, meta);
                    tab.cursors.set_single(0);
                    tab.sync_derived();
                    self.status_notice = format!("已重载 {}", tab.title);
                }
            }
            Ok(OpenPayload::StreamingUtf8 {
                resolved_path,
                meta,
            }) => {
                if let Ok(doc) = EditorDocument::open_streaming_utf8(&resolved_path, meta)
                    && let Some(tab) = self.tabs.get_mut(prompt.tab_idx)
                {
                    tab.doc = doc;
                    tab.cursors.set_single(0);
                    tab.sync_derived();
                    self.status_notice = format!("已重载 {}", tab.title);
                }
            }
            Err(err) => self.status_notice = format!("重载失败: {err}"),
        }
    }

    /// 检查当前 clean 文档磁盘是否已被外部静默改写；如 clean 且改写，立即自动静默重载（FR-A18）。
    pub fn poll_external_clean_reload(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if tab.doc.is_dirty() || tab.doc.disk_sha256().is_empty() || !tab.doc.is_stream_done() {
            return;
        }
        let backend = LocalDiskBackend;
        if let Ok(ExternalChangeState::CleanReload { text, meta }) =
            backend.check_external_change(&tab.path, tab.doc.disk_sha256(), false)
        {
            tab.doc = EditorDocument::from_loaded_text(&text, meta);
            tab.cursors.set_single(0);
            tab.sync_derived();
            self.status_notice = format!("已自动静默重载 {}", tab.title);
        }
    }

    /// 执行统一命令 ID（核心命令 + L1 模块命令）。
    pub fn execute_command(&mut self, cmd_id: &str, tx: Option<&mut Tx>) {
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        match cmd_id {
            "file.save" => self.save_active(false),
            "file.close_tab" => self.close_active_tab(),
            "workbench.command_palette" => {
                self.command_palette_open = !self.command_palette_open;
                if !self.command_palette_open {
                    self.blur_text_inputs(tx);
                }
            }
            "editor.find" => {
                self.find_open = !self.find_open;
                if !self.find_open {
                    self.blur_text_inputs(tx);
                }
            }
            "editor.undo" => {
                if let Some(tab) = self.active_tab_mut()
                    && tab.doc.undo(&mut tab.cursors)
                {
                    tab.sync_derived();
                    tab.ensure_caret_visible(lh, tx);
                }
            }
            "editor.redo" => {
                if let Some(tab) = self.active_tab_mut()
                    && tab.doc.redo(&mut tab.cursors)
                {
                    tab.sync_derived();
                    tab.ensure_caret_visible(lh, tx);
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
                if let Some(tab) = self.active_tab_mut()
                    && tab.highlighter.language() == LanguageId::Markdown
                {
                    tab.markdown_preview = !tab.markdown_preview;
                    tab.sync_derived();
                }
            }
            "view.toggle_left_rail" => self.left_rail_open = !self.left_rail_open,
            "view.toggle_drawer" => self.drawer_open = !self.drawer_open,
            "view.toggle_theme" => self.theme_kind = self.theme_kind.toggle(),
            "view.toggle_locale" => {
                self.locale = self.locale.toggle();
                if self.mode == AppMode::LiteSingleFile {
                    self.snapshot.status_label = t(self.locale, TextKey::ModeLite).to_string();
                }
            }
            "search.global" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Search;
                if !self.search_input.text.is_empty() {
                    self.trigger_search();
                }
            }
            "search.workspace_symbol" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Lsp;
                let query = self.search_input.text.clone();
                self.trigger_lsp_query("workspace_symbol", query);
            }
            "lsp.goto_definition" => {
                self.trigger_lsp_query("definition", String::new());
            }
            "lsp.hover" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Lsp;
                self.trigger_lsp_query("hover", String::new());
            }
            "lsp.references" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Lsp;
                self.trigger_lsp_query("references", String::new());
            }
            "lsp.diagnostics" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Lsp;
                self.trigger_lsp_query("diagnostics", String::new());
            }
            "git.panel" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Git;
                self.trigger_git_status();
            }
            "terminal.toggle" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Terminal;
                if !self.pty_attached {
                    self.trigger_pty_open_or_reattach(self.pty_session_id.unwrap_or(0));
                }
            }
            "config.inspect" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Launcher;
                self.trigger_config_inspect(None);
            }
            "remote.connect" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Remote;
                if !self.remote_host_input.text.trim().is_empty() {
                    self.trigger_remote_connect();
                }
            }
            "remote.disconnect" => {
                if let Some(client) = &self.client {
                    client.switch_local();
                    self.status_notice = "正在切回本机 harnixd…".to_string();
                }
            }
            "remote.transfer" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Transfer;
                self.trigger_remote_fs_list(self.remote_cur_dir.clone());
            }
            "remote.port_forward" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Remote;
                self.trigger_port_forward_list();
            }
            "agent.toggle_view" => {
                if self.mode == AppMode::FullWorkspace {
                    self.settings_open = false;
                    self.center_mode = CenterMode::Agent;
                    self.trigger_agent_refresh();
                }
            }
            "workbench.settings" => {
                self.open_settings(SettingsSection::Preferences);
            }
            "agent.new_task" => {
                if self.mode == AppMode::FullWorkspace {
                    self.start_new_session();
                }
            }
            "agent.review_drawer" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Review;
                self.trigger_agent_refresh();
            }
            "agent.audit_verify" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Review;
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
        let removed = self.tabs.remove(idx);
        if self.lsp_synced_tabs.remove(&removed.path)
            && self.mode == AppMode::FullWorkspace
            && self.snapshot.connected
            && let (Some(client), Some(lang)) =
                (&self.client, Self::lsp_language_for_path(&removed.path))
        {
            self.lsp_doc_version += 1;
            client.request_lsp_doc_sync(LspDocSyncReq {
                workspace_root: self.workspace_root_str(),
                language: lang.to_string(),
                file_path: removed.path.to_string_lossy().into_owned(),
                action: "close".to_string(),
                version: self.lsp_doc_version,
                text: String::new(),
            });
        }
        if let Some(prompt) = &self.conflict_prompt
            && prompt.tab_idx == idx
        {
            self.conflict_prompt = None;
        }
        if self.tabs.is_empty() {
            self.active_tab = 0;
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if idx < self.active_tab {
            self.active_tab = self.active_tab.saturating_sub(1);
        }
    }

    pub fn close_active_tab(&mut self) {
        let idx = self.active_tab;
        self.close_tab(idx);
    }

    fn set_caret_from_row_x(
        &mut self,
        tab_idx: usize,
        line_idx: usize,
        click_x: f32,
        code_style: TextStyle,
        tx: Option<&mut Tx>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return;
        };
        if line_idx >= tab.doc.line_count() {
            return;
        }
        let doc_line_start = tab.doc.line_start_byte(line_idx);
        let prefix_bytes = if tab.scroll_col == 0 {
            0
        } else {
            let (full_prefix, _) = tab.doc.line_window_chars(line_idx, 0, tab.scroll_col);
            full_prefix.len()
        };
        let (visible_text, _) = tab
            .doc
            .line_window_chars(line_idx, tab.scroll_col, VISIBLE_COLS);
        let target_x = click_x.max(0.0);
        let mut best_rel = 0usize;
        let mut prev_x = 0.0_f32;
        for (start, ch) in visible_text.char_indices() {
            let end = start + ch.len_utf8();
            let next_x = visible_text
                .get(..end)
                .map_or(prev_x, |slice| advance(slice, code_style));
            let mid = (prev_x + next_x) * 0.5;
            if target_x < mid {
                break;
            }
            best_rel = end;
            prev_x = next_x;
        }
        let target_byte = tab
            .doc
            .clamp_char_boundary(doc_line_start + prefix_bytes + best_rel);
        tab.cursors.set_single(target_byte);
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        tab.ensure_caret_visible(lh, tx);
    }

    fn workspace_root_str(&self) -> String {
        if self.snapshot.is_remote {
            let r = self.remote_ws_input.text.trim();
            if r.is_empty() {
                ".".to_string()
            } else {
                r.to_string()
            }
        } else {
            self.workspace_root.to_string_lossy().into_owned()
        }
    }

    fn remote_target(&self) -> RemoteTarget {
        let cfg_raw = self.remote_ssh_cfg_input.text.trim();
        RemoteTarget {
            host: self.remote_host_input.text.trim().to_string(),
            remote_workspace: self.workspace_root_str(),
            ssh_config: if cfg_raw.is_empty() {
                None
            } else {
                Some(PathBuf::from(cfg_raw))
            },
            remote_runtime_dir: None,
            remote_server_bin: None,
            extra_ssh_args: Vec::new(),
            connect_timeout_secs: 10,
        }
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
        if self.mode != AppMode::FullWorkspace || !self.snapshot.connected {
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(lang) = Self::lsp_language_for_path(&tab.path) else {
            return;
        };
        if action != "open" && !self.lsp_synced_tabs.contains(&tab.path) {
            self.lsp_doc_version += 1;
            self.lsp_synced_tabs.insert(tab.path.clone());
            client.request_lsp_doc_sync(LspDocSyncReq {
                workspace_root: self.workspace_root_str(),
                language: lang.to_string(),
                file_path: tab.path.to_string_lossy().into_owned(),
                action: "open".to_string(),
                version: self.lsp_doc_version,
                text: tab.doc.export_string(),
            });
            return;
        }
        if action == "open" {
            self.lsp_synced_tabs.insert(tab.path.clone());
        }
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
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.workspace_root.join(p)
        };
        self.open_file(&resolved);
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        if let Some(tab) = self.active_tab_mut() {
            let pos = TextPosition::new(line, col_utf16);
            let byte = tab
                .doc
                .pos_to_byte(pos)
                .unwrap_or_else(|| tab.doc.line_start_byte(line as usize));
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
                respect_gitignore: true,
                file_glob: String::new(),
                max_results: 300,
            });
        }
    }

    fn trigger_git_status(&self) {
        if let Some(client) = &self.client {
            let root = self.workspace_root_str();
            client.request_git_status(root.clone());
            client.request_git_diff(root, String::new(), false);
        }
    }

    fn trigger_git_diff(&self, path: String, staged: bool) {
        if let Some(client) = &self.client {
            client.request_git_diff(self.workspace_root_str(), path, staged);
        }
    }

    fn trigger_git_action(&self, action: &str, paths: Vec<String>, arg: String) {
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
        if let Some(client) = &self.client {
            client.pty_open(PtyOpenReq {
                session_id,
                workspace_root: self.workspace_root_str(),
                cols: 100,
                rows: 28,
                shell: String::new(),
            });
        }
    }

    fn trigger_pty_send_line(&mut self) {
        let cmd = self.pty_cmd_input.text.clone();
        self.pty_cmd_input = TextEdit::new("");
        if let Some(client) = &self.client {
            client.pty_send_input(format!("{cmd}\n").into_bytes());
        }
    }

    fn trigger_remote_connect(&mut self) {
        let tgt = self.remote_target();
        if tgt.host.is_empty() {
            self.status_notice = "请先填写 SSH 主机名或 ~/.ssh/config 别名".to_string();
            return;
        }
        if let Some(client) = &self.client {
            self.remote_sftp_mode = false;
            client.connect_remote(tgt);
        }
    }

    fn trigger_remote_fs_list(&self, rel_path: String) {
        let Some(client) = &self.client else { return };
        if self.remote_sftp_mode {
            let tgt = self.remote_target();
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
            client.request_agent_session_list(root);
        }
    }

    fn start_new_session(&mut self) {
        self.center_mode = CenterMode::Agent;
        self.agent_active_session_id.clear();
        self.agent_active_task_id.clear();
        self.agent_timeline.clear();
        self.agent_streaming_text.clear();
        self.agent_streaming_reasoning.clear();
        self.agent_pending_tool_cards.clear();
        self.agent_last_warnings.clear();
        self.agent_prompt_input = TextEdit::new("");
        self.agent_running = false;
        self.status_notice = "已开启新会话".to_string();
    }

    fn toggle_exec_mode(&mut self) {
        self.agent_exec_mode = if self.agent_exec_mode == "execute" {
            "advisor".to_string()
        } else {
            "execute".to_string()
        };
        self.status_notice = if self.agent_exec_mode == "execute" {
            "已切换为执行模式：普通源码写前自动拍照并直写，高危配置与脏文件仍入待审".to_string()
        } else {
            "已切换为顾问模式：所有写入均进待审补丁队列".to_string()
        };
    }

    fn select_cloud_preset(&mut self, id: &str) {
        self.agent_provider = id.to_string();
        if let Some(p) = self.agent_presets.iter().find(|p| p.id == id).cloned() {
            self.agent_model = p.default_model.clone();
            self.agent_model_input = TextEdit::new(&p.default_model);
            self.agent_base_url_input = TextEdit::new(&p.default_base_url);
            self.agent_egress_mode = if p.is_local {
                "local_only".to_string()
            } else {
                "cloud_direct".to_string()
            };
        } else {
            let (model, url, is_local) = match id {
                "deepseek" => ("deepseek-chat", "https://api.deepseek.com", false),
                "anthropic" => ("claude-sonnet-4-5", "https://api.anthropic.com", false),
                "openai" => ("gpt-4o", "https://api.openai.com", false),
                "qwen" => (
                    "qwen-plus",
                    "https://dashscope.aliyuncs.com/compatible-mode",
                    false,
                ),
                "glm" => ("glm-4-plus", "https://open.bigmodel.cn/api/paas", false),
                "kimi" => ("moonshot-v1-auto", "https://api.moonshot.cn", false),
                "custom" => ("", "", false),
                _ => ("qwen2.5-coder:7b", "http://127.0.0.1:11434/v1", true),
            };
            if !model.is_empty() {
                self.agent_model = model.to_string();
                self.agent_model_input = TextEdit::new(model);
            }
            if !url.is_empty() {
                self.agent_base_url_input = TextEdit::new(url);
            }
            self.agent_egress_mode = if is_local {
                "local_only".to_string()
            } else {
                "cloud_direct".to_string()
            };
        }
    }

    fn trigger_agent_provider_config(&mut self, save: bool) {
        if save {
            let m = self.agent_model_input.text.trim().to_string();
            if !m.is_empty() {
                self.agent_model = m;
            }
        }
        if let Some(client) = &self.client {
            client.request_agent_provider_config(AgentProviderConfigReq {
                workspace_root: self.workspace_root_str(),
                save,
                default_provider: self.agent_provider.clone(),
                default_model: self.agent_model_input.text.trim().to_string(),
                base_url: self.agent_base_url_input.text.trim().to_string(),
                egress_mode: self.agent_egress_mode.clone(),
                api_key: if save {
                    self.agent_api_key_input.text.trim().to_string()
                } else {
                    String::new()
                },
                save_roles: false,
                role_updates: Vec::new(),
                task_max_steps: 0,
                task_token_budget: 0,
                ignore_same_model_review_warning: self.agent_ignore_same_model_warning,
            });
        }
    }

    fn trigger_agent_role_routing_save(&mut self) {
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
        let max_steps = self
            .agent_task_max_steps_input
            .text
            .trim()
            .parse::<u32>()
            .unwrap_or(16)
            .clamp(1, 100);
        let token_budget = self
            .agent_task_token_budget_input
            .text
            .trim()
            .parse::<u64>()
            .unwrap_or(500_000)
            .clamp(1_000, 10_000_000);
        if let Some(client) = &self.client {
            client.request_agent_provider_config(AgentProviderConfigReq {
                workspace_root: self.workspace_root_str(),
                save: false,
                default_provider: String::new(),
                default_model: String::new(),
                base_url: String::new(),
                egress_mode: String::new(),
                api_key: String::new(),
                save_roles: true,
                role_updates: updates,
                task_max_steps: max_steps,
                task_token_budget: token_budget,
                ignore_same_model_review_warning: self.agent_ignore_same_model_warning,
            });
        }
    }

    fn open_settings(&mut self, section: SettingsSection) {
        self.settings_section = section;
        self.settings_open = true;
        self.trigger_agent_provider_config(false);
        self.trigger_config_inspect(None);
        self.trigger_agent_mcp_list();
    }

    fn trigger_agent_mcp_list(&self) {
        if let Some(client) = &self.client {
            client.request_agent_mcp_list(self.workspace_root_str());
        }
    }

    fn trigger_agent_mcp_upsert(&mut self) {
        let name = self.mcp_draft_name.text.trim().to_string();
        let command = self.mcp_draft_command.text.trim().to_string();
        if name.is_empty() || command.is_empty() {
            self.status_notice = "MCP 名称与启动命令不能为空".to_string();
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
                command,
                args,
                env_pairs: Vec::new(),
                capabilities,
                allow_network: false,
                enabled: true,
                timeout_ms: 15_000,
            });
        }
    }

    fn toggle_drawer_width(&mut self) {
        self.drawer_wide = !self.drawer_wide;
        let layout = ThemeTokens::for_kind(self.theme_kind).layout;
        self.drawer_width = if self.drawer_wide {
            760.0_f32.clamp(layout.drawer_min, layout.drawer_max)
        } else {
            layout.drawer_default
        };
    }

    fn select_session(&mut self, session_id: String) {
        self.settings_open = false;
        self.center_mode = CenterMode::Agent;
        if let Some(client) = &self.client {
            client.request_agent_session_get(self.workspace_root_str(), session_id);
        }
    }

    fn delete_session(&mut self, session_id: String) {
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

    fn trigger_agent_cancel(&mut self) {
        if let Some(client) = &self.client {
            client.request_agent_cancel(AgentCancelReq {
                workspace_root: self.workspace_root_str(),
                task_id: self.agent_active_task_id.clone(),
            });
        }
        self.status_notice = "正在中止当前任务…".to_string();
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
        self.agent_active_session_id = val["session_id"].as_str().unwrap_or_default().to_string();
        if let Some(m) = val["mode"].as_str() {
            self.agent_exec_mode = m.to_string();
        }
        if let Some(p) = val["provider"].as_str() {
            self.agent_provider = p.to_string();
        }
        if let Some(model) = val["model"].as_str() {
            self.agent_model = model.to_string();
            self.agent_model_input = TextEdit::new(model);
        }

        let mut cp_map: HashMap<usize, Option<String>> = HashMap::new();
        if let Some(cps) = val["turn_checkpoints"].as_array() {
            for cp in cps {
                if let Some(msg_idx) = cp["message_index"].as_u64() {
                    let snap = cp["pre_edit_snapshot_id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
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
                                pending_cards.push(AgentToolCard {
                                    title: format!("工具输出{err_tag}"),
                                    detail: content.to_string(),
                                    expanded: false,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                if role == "user" && !text_parts.is_empty() {
                    rebuilt.push(AgentTimelineEntry {
                        role_tag: "user".to_string(),
                        body: text_parts.join("\n"),
                        reasoning: String::new(),
                        meta: format!("{}/{}", self.agent_provider, self.agent_model),
                        tool_cards: Vec::new(),
                        message_index: Some(raw_idx),
                        checkpoint_snapshot_id: cp_map.get(&raw_idx).cloned().flatten(),
                    });
                } else if role == "assistant"
                    && (!text_parts.is_empty()
                        || !reason_parts.is_empty()
                        || !pending_cards.is_empty())
                {
                    let cards = std::mem::take(&mut pending_cards);
                    rebuilt.push(AgentTimelineEntry {
                        role_tag: self.agent_role.clone(),
                        body: text_parts.join("\n"),
                        reasoning: reason_parts.join("\n"),
                        meta: format!(
                            "{} · {}/{}",
                            self.agent_exec_mode, self.agent_provider, self.agent_model
                        ),
                        tool_cards: cards,
                        message_index: None,
                        checkpoint_snapshot_id: None,
                    });
                }
            }
        }
        self.agent_timeline = rebuilt;
        self.agent_streaming_text.clear();
        self.agent_streaming_reasoning.clear();
        self.agent_pending_tool_cards.clear();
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
                if arg.eq_ignore_ascii_case("advisor") {
                    self.agent_exec_mode = "advisor".to_string();
                    self.status_notice = "已切换为顾问模式".to_string();
                } else if arg.eq_ignore_ascii_case("execute") || arg.eq_ignore_ascii_case("exec") {
                    self.agent_exec_mode = "execute".to_string();
                    self.status_notice = "已切换为执行模式".to_string();
                } else {
                    self.toggle_exec_mode();
                }
            }
            "/role" => {
                const ROLES: &[&str] =
                    &["implementer", "designer", "diagnoser", "fixer", "reviewer"];
                if ROLES.contains(&arg) {
                    self.agent_role = arg.to_string();
                    self.status_notice = format!("已切换 Agent 角色：{arg}");
                } else {
                    self.status_notice =
                        "可用角色：implementer / designer / diagnoser / fixer / reviewer"
                            .to_string();
                }
            }
            "/diff" => {
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Review;
                self.status_notice = "已打开待审补丁与 Diff 视图".to_string();
            }
            "/undo" => {
                if let Some(snap_id) = self
                    .agent_status
                    .as_ref()
                    .and_then(|st| st.snapshots.first())
                    .map(|s| s.id.clone())
                {
                    if let Some(client) = &self.client {
                        client.request_agent_rollback(AgentRollbackReq {
                            workspace_root: self.workspace_root_str(),
                            snapshot_id: snap_id.clone(),
                            is_trusted_input: true,
                        });
                    }
                    self.status_notice = format!("正在回滚至快照 {snap_id}…");
                } else {
                    self.status_notice = "当前暂无可回滚的外部快照".to_string();
                }
            }
            "/mcp" => {
                self.open_settings(SettingsSection::Extensions);
            }
            "/compact" => {
                let hint = trimmed.strip_prefix("/compact").unwrap_or("").trim();
                self.trigger_session_compact(hint);
            }
            "/help" => {
                self.agent_timeline.push(AgentTimelineEntry {
                    role_tag: "system".to_string(),
                    body: concat!(
                        "可用斜杠命令与引用语法：\n",
                        "- `/clear` 或 `/new`：新建空白会话\n",
                        "- `/compact [重点]`：手动结构化压缩早期历史对话\n",
                        "- `/mode [advisor|execute]`：切换顾问 / 执行模式\n",
                        "- `/role <implementer|designer|diagnoser|fixer|reviewer>`：切换角色\n",
                        "- `/diff`：打开右侧待审补丁与 Diff 视图\n",
                        "- `/undo`：回滚至最近一次写前外部快照\n",
                        "- `/mcp`：打开扩展与 MCP 服务设置页\n",
                        "- `@path` 或 `@path:10-40`：在消息中附加工作区文件或行号区间上下文"
                    )
                    .to_string(),
                    reasoning: String::new(),
                    meta: "本地命令帮助".to_string(),
                    tool_cards: Vec::new(),
                    message_index: None,
                    checkpoint_snapshot_id: None,
                });
            }
            other => {
                self.status_notice = format!("未知命令 `{other}`，输入 /help 查看可用命令");
            }
        }
        true
    }

    fn trigger_agent_run(&mut self) {
        let prompt = self.agent_prompt_input.text.trim().to_string();
        if prompt.is_empty() {
            self.status_notice = "请先输入给 Agent 的指令".to_string();
            return;
        }
        if prompt.starts_with('/') {
            self.agent_prompt_input = TextEdit::new("");
            self.try_handle_slash_command(&prompt);
            return;
        }
        let edited_model = self.agent_model_input.text.trim().to_string();
        if !edited_model.is_empty() {
            self.agent_model = edited_model;
        }
        self.agent_prompt_input = TextEdit::new("");
        self.agent_timeline.push(AgentTimelineEntry {
            role_tag: "user".to_string(),
            body: prompt.clone(),
            reasoning: String::new(),
            meta: format!(
                "{} · {} · {}/{}",
                self.agent_exec_mode, self.agent_role, self.agent_provider, self.agent_model
            ),
            tool_cards: Vec::new(),
            message_index: None,
            checkpoint_snapshot_id: None,
        });
        self.agent_streaming_text.clear();
        self.agent_streaming_reasoning.clear();
        self.agent_pending_tool_cards.clear();
        self.agent_running = true;

        let active_file = self
            .active_tab_ref()
            .map(|t| t.path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let use_role_routing = self.agent_provider == self.agent_global_default_provider
            && self.agent_model == self.agent_global_default_model
            && self.agent_roles.iter().any(|r| r.name == self.agent_role);
        let (provider_override, model_override) = if use_role_routing {
            (String::new(), String::new())
        } else {
            (self.agent_provider.clone(), self.agent_model.clone())
        };
        if let Some(client) = &self.client {
            client.request_agent_session_turn(AgentSessionTurnReq {
                workspace_root: self.workspace_root_str(),
                session_id: self.agent_active_session_id.clone(),
                prompt,
                mode: self.agent_exec_mode.clone(),
                role: self.agent_role.clone(),
                active_file,
                provider_override,
                model_override,
                base_url_override: if use_role_routing {
                    String::new()
                } else {
                    self.agent_base_url_input.text.trim().to_string()
                },
                api_key_override: self.agent_api_key_input.text.trim().to_string(),
                egress_mode_override: self.agent_egress_mode.clone(),
                dirty_files: self.dirty_tab_paths(),
                max_steps: 0,
                enable_package_proxy: true,
                proxy_offline_only: true,
            });
        }
    }

    fn cycle_agent_role(&mut self) {
        if !self.agent_roles.is_empty() {
            let idx = self
                .agent_roles
                .iter()
                .position(|r| r.name == self.agent_role)
                .map_or(0, |i| (i + 1) % self.agent_roles.len());
            self.agent_role = self.agent_roles[idx].name.clone();
            return;
        }
        const ROLES: &[&str] = &["implementer", "designer", "diagnoser", "fixer", "reviewer"];
        let idx = ROLES
            .iter()
            .position(|&r| r == self.agent_role)
            .map_or(0, |i| (i + 1) % ROLES.len());
        self.agent_role = ROLES[idx].to_string();
    }

    fn active_role_display_model(&self) -> String {
        if self.agent_provider == self.agent_global_default_provider
            && self.agent_model == self.agent_global_default_model
            && let Some(r) = self.agent_roles.iter().find(|r| r.name == self.agent_role)
        {
            if r.effective_provider == self.agent_provider {
                return r.effective_model.clone();
            }
            return format!("{}/{}", r.effective_provider, r.effective_model);
        }
        self.agent_model.clone()
    }

    fn trigger_port_forward_add(&mut self) {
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
                    self.trigger_git_status();
                }
            }
            ClientEvent::LspEnsured(resp) => {
                self.lsp_status = Some(resp);
            }
            ClientEvent::LspSynced(resp) => {
                self.lsp_diagnostics = resp.diagnostics;
            }
            ClientEvent::LspQuery { kind, resp } => {
                self.lsp_last_ms = resp.elapsed_ms;
                if !resp.diagnostics.is_empty() {
                    self.lsp_diagnostics = resp.diagnostics;
                }
                match kind.as_str() {
                    "hover" => {
                        self.lsp_hover = if resp.hover_markdown.is_empty() {
                            "(无悬停文档)".to_string()
                        } else {
                            resp.hover_markdown
                        };
                    }
                    "workspace_symbol" => {
                        self.lsp_symbols = resp.symbols;
                    }
                    "definition" | "references" => {
                        if let Some(loc) = resp.locations.first() {
                            self.jump_to_file_location(
                                &loc.file_path,
                                loc.line,
                                loc.col_utf16,
                                None,
                            );
                            self.status_notice = format!(
                                "LSP {kind} -> {}:{} ({}ms)",
                                loc.file_path,
                                loc.line + 1,
                                resp.elapsed_ms
                            );
                        } else {
                            self.status_notice =
                                format!("LSP {kind} 未找到目标 ({}ms)", resp.elapsed_ms);
                        }
                    }
                    _ => {}
                }
            }
            ClientEvent::ConfigInspected(resp) => {
                self.pty_allow_osc52 = resp.allow_osc52;
                self.config_inspect = Some(resp);
            }
            ClientEvent::PtyOpened(resp) => {
                self.pty_session_id = Some(resp.session_id);
                self.pty_pid = resp.pid;
                self.pty_attached = true;
                self.pty_allow_osc52 = resp.allow_osc52;
                if resp.reattached {
                    self.pty_output.push_str("\n[已重附着远端/守护 PTY]\n");
                }
                if !resp.scrollback.is_empty() {
                    let sb = String::from_utf8_lossy(&resp.scrollback);
                    self.pty_output.push_str(&sb);
                }
                if let Some(client) = &self.client {
                    client.pty_list(self.workspace_root_str());
                }
            }
            ClientEvent::PtyOutput { session_id, bytes } => {
                if self.pty_session_id == Some(session_id) {
                    self.pty_output.push_str(&String::from_utf8_lossy(&bytes));
                    if self.pty_output.len() > 48 * 1024 {
                        let mut cut = self.pty_output.len() - 48 * 1024;
                        while cut < self.pty_output.len() && !self.pty_output.is_char_boundary(cut)
                        {
                            cut += 1;
                        }
                        self.pty_output.drain(0..cut);
                    }
                }
            }
            ClientEvent::PtyExited { session_id, code } => {
                if self.pty_session_id == Some(session_id) {
                    self.pty_attached = false;
                    self.pty_output
                        .push_str(&format!("\n[PTY 会话 #{session_id} 已退出 code={code}]\n"));
                }
            }
            ClientEvent::PtyDetached { session_id } => {
                if self.pty_session_id == Some(session_id) {
                    self.pty_attached = false;
                    self.pty_output.push_str(&format!(
                        "\n[客户端已暂时断开流，PTY #{session_id} 仍在后台存活]\n"
                    ));
                    if let Some(client) = &self.client {
                        client.pty_list(self.workspace_root_str());
                    }
                }
            }
            ClientEvent::PtyList(resp) => {
                self.pty_sessions = resp.sessions;
            }
            ClientEvent::FsListed {
                rel_path,
                entries,
                via_sftp,
            } => {
                self.remote_cur_dir = rel_path;
                self.remote_entries = entries;
                if via_sftp {
                    self.remote_sftp_mode = true;
                }
            }
            ClientEvent::FsRead { rel_path, resp } => {
                let text = String::from_utf8_lossy(&resp.content).into_owned();
                let doc = EditorDocument::from_text(&text);
                if let Some(idx) = self
                    .tabs
                    .iter()
                    .position(|t| t.remote_rel_path.as_deref() == Some(rel_path.as_str()))
                {
                    let tab = TabDoc::from_remote(rel_path.clone(), resp.modified_ms, doc);
                    self.tabs[idx] = tab;
                    self.active_tab = idx;
                } else {
                    self.tabs
                        .push(TabDoc::from_remote(rel_path.clone(), resp.modified_ms, doc));
                    self.active_tab = self.tabs.len() - 1;
                }
                self.status_notice = format!("已打开远端文件 {rel_path}");
                self.sync_active_tab_to_lsp("open");
            }
            ClientEvent::FsWritten { rel_path, resp } => {
                if resp.ok {
                    if let Some(tab) = self
                        .tabs
                        .iter_mut()
                        .find(|t| t.remote_rel_path.as_deref() == Some(rel_path.as_str()))
                    {
                        tab.remote_modified_ms = resp.modified_ms;
                        tab.doc.mark_saved(resp.sha256);
                    }
                    self.status_notice = format!("远端保存成功: {rel_path}");
                } else {
                    self.status_notice = resp.message;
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
                    self.agent_active_task_id = ev.task_id.clone();
                }
                match ev.kind.as_str() {
                    "text_delta" => self.agent_streaming_text.push_str(&ev.delta),
                    "reasoning_delta" => self.agent_streaming_reasoning.push_str(&ev.delta),
                    "patch_proposed" | "grant_requested" => {
                        self.drawer_open = true;
                        self.drawer_tab = DrawerTab::Review;
                        self.status_notice = ev.delta;
                        self.trigger_agent_refresh();
                    }
                    "grant_decided" | "grant_budget_exhausted" => {
                        self.status_notice = ev.delta;
                        self.trigger_agent_refresh();
                    }
                    "tool_call" => {
                        self.status_notice = ev.delta;
                    }
                    "tool_result" => {
                        let summary = ev.delta.clone();
                        let detail = serde_json::from_str::<serde_json::Value>(&ev.detail_json)
                            .ok()
                            .and_then(|v| {
                                v.get("output").and_then(|o| o.as_str()).map(str::to_string)
                            })
                            .unwrap_or(ev.detail_json);
                        self.agent_pending_tool_cards.push(AgentToolCard {
                            title: summary,
                            detail,
                            expanded: false,
                        });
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
                        });
                        self.status_notice = ev.delta;
                    }
                    "model_fallback" | "role_warning" | "budget_warning" => {
                        let meta_tag = match ev.kind.as_str() {
                            "model_fallback" => "备用模型自动回退 (FR-F25)",
                            "budget_warning" => "预算阈值提示 (FR-F24)",
                            _ => "角色绑定与能力校验 (D26/FR-F20)",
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
                        });
                        self.status_notice = ev.delta;
                    }
                    "task_completed" | "task_failed" | "task_cancelled" => {
                        let was_running = self.agent_running;
                        self.agent_running = false;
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
                                format!("执行中止：{}", ev.delta)
                            } else if ev.kind == "task_cancelled" {
                                "任务已由用户中止。".to_string()
                            } else {
                                ev.delta
                            };
                            self.agent_timeline.push(AgentTimelineEntry {
                                role_tag: self.agent_role.clone(),
                                body,
                                reasoning,
                                meta: format!(
                                    "{} · {}/{}",
                                    self.agent_exec_mode, self.agent_provider, self.agent_model
                                ),
                                tool_cards,
                                message_index: None,
                                checkpoint_snapshot_id: None,
                            });
                        }
                        self.trigger_agent_refresh();
                        if !self.agent_active_session_id.is_empty()
                            && let Some(client) = &self.client
                        {
                            client.request_agent_session_get(
                                self.workspace_root_str(),
                                self.agent_active_session_id.clone(),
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
                });
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentSessionList(resp) => {
                self.agent_sessions = resp.sessions;
            }
            ClientEvent::AgentSessionLoaded(resp) => {
                if !resp.ok {
                    self.status_notice = resp.message;
                    return;
                }
                self.apply_loaded_session_json(&resp.session_json);
                self.status_notice = format!("已恢复会话 {}", self.agent_active_session_id);
            }
            ClientEvent::AgentSessionTurnStarted(resp) => {
                if resp.ok {
                    self.agent_active_session_id = resp.session_id;
                    self.agent_active_task_id = resp.task_id;
                    self.agent_running = true;
                } else {
                    self.agent_running = false;
                    self.status_notice = format!("启动失败：{}", resp.message);
                }
            }
            ClientEvent::AgentProviderConfig(resp) => {
                if !resp.default_provider.is_empty() {
                    self.agent_provider = resp.default_provider.clone();
                    self.agent_global_default_provider = resp.default_provider;
                }
                if !resp.default_model.is_empty() {
                    self.agent_model = resp.default_model.clone();
                    self.agent_global_default_model = resp.default_model.clone();
                    self.agent_model_input = TextEdit::new(&resp.default_model);
                }
                if !resp.base_url.is_empty() {
                    self.agent_base_url_input = TextEdit::new(&resp.base_url);
                }
                if !resp.egress_mode.is_empty() {
                    self.agent_egress_mode = resp.egress_mode;
                }
                if resp.task_max_steps > 0 {
                    self.agent_task_max_steps_input =
                        TextEdit::new(resp.task_max_steps.to_string());
                }
                if resp.task_token_budget > 0 {
                    self.agent_task_token_budget_input =
                        TextEdit::new(resp.task_token_budget.to_string());
                }
                self.agent_ignore_same_model_warning = resp.ignore_same_model_review_warning;
                self.agent_role_binding_inputs.clear();
                self.agent_role_fallback_inputs.clear();
                for role in &resp.roles {
                    self.agent_role_binding_inputs
                        .insert(role.name.clone(), TextEdit::new(&role.configured_binding));
                    self.agent_role_fallback_inputs.insert(
                        role.name.clone(),
                        TextEdit::new(role.configured_fallbacks.join(", ")),
                    );
                }
                self.agent_roles = resp.roles;
                self.agent_presets = resp.presets;
                self.agent_api_key_input = TextEdit::new("");
                if !resp.message.is_empty() {
                    self.status_notice = resp.message;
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
                    self.mcp_draft_name = TextEdit::new("");
                    self.mcp_draft_command = TextEdit::new("");
                    self.mcp_draft_args = TextEdit::new("");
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
                    && let Some(client) = &self.client
                {
                    client.request_agent_session_get(self.workspace_root_str(), resp.session_id);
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
                    self.trigger_agent_refresh();
                    if !resp.restored_snapshot_id.is_empty() {
                        self.trigger_git_status();
                    }
                }
            }
            ClientEvent::AgentCancelled(resp) => {
                self.agent_running = false;
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentPatchDecided(resp) => {
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
                self.trigger_git_status();
            }
            ClientEvent::AgentGrantDecided(resp) => {
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
            }
            ClientEvent::AgentStatus(resp) => {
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
                self.status_notice = resp.message;
                self.trigger_agent_refresh();
                self.trigger_git_status();
            }
            ClientEvent::BackendError(err) => {
                self.agent_running = false;
                self.status_notice = format!("服务端错误: {err}");
            }
        }
    }
}

struct Palette {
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
    fn from_tokens(tokens: ThemeTokens) -> Self {
        Self {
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
            safe: c(tokens.colors.signal.safe),
            advisor: c(tokens.colors.signal.advisor),
            danger: c(tokens.colors.signal.danger),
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

fn c(rgba: Rgba) -> Color {
    Color {
        r: rgba.r,
        g: rgba.g,
        b: rgba.b,
        a: rgba.a,
    }
}

fn ui_text(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh)
}

/// 构建 M1 桌面工作台界面树。
pub fn view_desktop(s: &DesktopState, _: &mut Cx<DesktopState>) -> El {
    let tokens = ThemeTokens::for_kind(s.theme_kind);
    let p = Palette::from_tokens(tokens);
    let style_xs = ui_text(tokens.typography.ui_xs, 400.0, 16.0);
    let style_sm = ui_text(tokens.typography.ui_sm, 400.0, 18.0);
    let style_sm_med = ui_text(tokens.typography.ui_sm, 500.0, 18.0);
    let style_base = ui_text(
        tokens.typography.ui_base,
        400.0,
        tokens.typography.body_line_height,
    );
    let code_style = ui_text(
        tokens.typography.code_size,
        400.0,
        tokens.typography.code_line_height,
    );

    let mut root = col()
        .key("harnix-shell-root")
        .w_full()
        .h_full()
        .fill(p.canvas);

    if s.settings_open {
        root = root.child(build_settings_page(s, &p, style_xs, style_sm, style_sm_med));
    } else {
        let mut body = row().key("workspace-body").w_full().grow(1.0).min_h(0.0);
        if s.mode == AppMode::FullWorkspace {
            if s.left_rail_open {
                body = body
                    .child(build_left_rail(s, &p, style_xs, style_sm))
                    .child(
                        el().key("left-splitter")
                            .label("调整左侧栏宽度")
                            .w(4.0)
                            .h_full()
                            .fill(p.border_subtle)
                            .on_drag(|s: &mut DesktopState, drag: &mut Drag, _tx: &mut Tx| {
                                let layout = ThemeTokens::for_kind(s.theme_kind).layout;
                                match drag.phase {
                                    Phase::Down => drag.data = s.left_rail_width,
                                    Phase::Move => {
                                        s.left_rail_width = (drag.data + drag.dx)
                                            .clamp(layout.left_rail_min, layout.left_rail_max);
                                    }
                                    Phase::Up => {}
                                }
                            })
                            .on_double_press(|s: &mut DesktopState| {
                                s.left_rail_width =
                                    ThemeTokens::for_kind(s.theme_kind).layout.left_rail_default;
                            }),
                    );
            }
            body = body.child(build_center_agent(
                s,
                &p,
                style_xs,
                style_sm,
                style_sm_med,
                style_base,
                code_style,
            ));
            if s.drawer_open {
                body = body
                    .child(
                        el().key("right-splitter")
                            .label("调整右侧抽屉宽度")
                            .w(4.0)
                            .h_full()
                            .fill(p.border_subtle)
                            .on_drag(|s: &mut DesktopState, drag: &mut Drag, _tx: &mut Tx| {
                                let layout = ThemeTokens::for_kind(s.theme_kind).layout;
                                match drag.phase {
                                    Phase::Down => drag.data = s.drawer_width,
                                    Phase::Move => {
                                        s.drawer_width = (drag.data - drag.dx)
                                            .clamp(layout.drawer_min, layout.drawer_max);
                                    }
                                    Phase::Up => {}
                                }
                            })
                            .on_double_press(|s: &mut DesktopState| {
                                s.drawer_wide = false;
                                s.drawer_width =
                                    ThemeTokens::for_kind(s.theme_kind).layout.drawer_default;
                            }),
                    )
                    .child(build_right_drawer(
                        s,
                        &p,
                        style_xs,
                        style_sm,
                        style_sm_med,
                        style_base,
                        code_style,
                    ));
            }
        } else {
            // 轻量单文件模式：隐藏左栏与中央 Agent，编辑器主视口直出。
            body = body.child(build_center_editor(
                s,
                &p,
                style_xs,
                style_sm,
                style_sm_med,
                style_base,
                code_style,
            ));
            if s.drawer_open {
                body = body
                    .child(
                        el().key("right-splitter")
                            .label("调整右侧抽屉宽度")
                            .w(4.0)
                            .h_full()
                            .fill(p.border_subtle)
                            .on_drag(|s: &mut DesktopState, drag: &mut Drag, _tx: &mut Tx| {
                                let layout = ThemeTokens::for_kind(s.theme_kind).layout;
                                match drag.phase {
                                    Phase::Down => drag.data = s.drawer_width,
                                    Phase::Move => {
                                        s.drawer_width = (drag.data - drag.dx)
                                            .clamp(layout.drawer_min, layout.drawer_max);
                                    }
                                    Phase::Up => {}
                                }
                            })
                            .on_double_press(|s: &mut DesktopState| {
                                s.drawer_width =
                                    ThemeTokens::for_kind(s.theme_kind).layout.drawer_default;
                            }),
                    )
                    .child(build_right_drawer(
                        s,
                        &p,
                        style_xs,
                        style_sm,
                        style_sm_med,
                        style_base,
                        code_style,
                    ));
            }
        }
        let statusbar = build_statusbar(s, &p, style_xs);
        root = root.child(body).child(statusbar);
    }

    if s.command_palette_open {
        root = root.child(build_command_palette(s, &p, style_xs, style_sm));
    }

    root
}

fn build_left_rail(s: &DesktopState, p: &Palette, style_xs: TextStyle, style_sm: TextStyle) -> El {
    let mut rail_top = row()
        .key("rail-top")
        .w_full()
        .h(p.tokens.layout.topbar_height)
        .px(12.0)
        .gap(6.0)
        .justify_between()
        .center_y();
    if MACOS_TRAFFIC_LIGHTS_INSET_X > 0.0 {
        rail_top = rail_top.child(el().key("macos-rail-inset").w(MACOS_TRAFFIC_LIGHTS_INSET_X));
    }
    rail_top = rail_top
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    el().key("brand-mark")
                        .w(18.0)
                        .h(18.0)
                        .radius(4.0)
                        .fill(p.accent)
                        .center()
                        .child(text("H").font(style_xs).color(p.canvas)),
                )
                .child(text("Harnix").font(style_sm).color(p.fg_primary).truncate()),
        )
        .child(
            el().key("toggle-left-btn")
                .label(t(s.locale, TextKey::ToggleLeftRail))
                .px(6.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.panel)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.execute_command("view.toggle_left_rail", Some(tx));
                })
                .child(text("◧").font(style_xs).color(p.fg_secondary)),
        );

    let rail_nav = col()
        .key("rail-nav")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(2.0)
        .child(
            el().key("rail-nav-home")
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(if !s.settings_open && s.drawer_tab == DrawerTab::Launcher {
                    p.elevated
                } else {
                    p.panel
                })
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.settings_open = false;
                    s.drawer_open = true;
                    s.drawer_tab = DrawerTab::Launcher;
                })
                .child(text("⌂ 工作台").font(style_sm).color(p.fg_primary)),
        )
        .child(
            el().key("rail-nav-search")
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.panel)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.execute_command("workbench.command_palette", Some(tx));
                })
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(text("⌕ 搜索").font(style_sm).color(p.fg_secondary))
                        .child(
                            el().px(6.0)
                                .py(2.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_subtle)
                                .child(text("⌘K").font(style_xs).color(p.fg_muted)),
                        ),
                ),
        )
        .child(
            el().key("left-new-session-btn")
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.panel)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.start_new_session();
                })
                .child(text("+ 新建会话").font(style_sm).color(p.fg_secondary)),
        );

    let search_q_active = !s.session_search_input.text.trim().is_empty();
    let sess_search_bar = row()
        .key("left-session-search-row")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(4.0)
        .center_y()
        .child(
            el().key("left-session-search-box")
                .grow(1.0)
                .min_w(0.0)
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .child(single_line_field(
                    &s.session_search_input,
                    style_xs,
                    "left-session-search-input",
                    "检索会话/代码关键词…",
                    p,
                    |s: &mut DesktopState| &mut s.session_search_input,
                )),
        )
        .child(
            el().key("left-session-search-btn")
                .px(6.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .border(1.0, p.border_subtle)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.trigger_session_search();
                })
                .child(text("搜").font(style_xs).color(p.fg_primary)),
        );

    let mut sess_col = col()
        .key("agent-sessions-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(8.0)
        .py(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .gap(2.0);

    if search_q_active {
        if s.session_search_hits.is_empty() {
            sess_col = sess_col.child(
                el().px(8.0).py(6.0).child(
                    text("按 Enter 或点「搜」检索全部会话原文")
                        .font(style_xs)
                        .color(p.fg_muted),
                ),
            );
        } else {
            for (idx, hit) in s.session_search_hits.iter().take(30).enumerate() {
                let is_active = s.agent_active_session_id == hit.session_id;
                let sid_open = hit.session_id.clone();
                let title = if hit.title.is_empty() {
                    hit.session_id.clone()
                } else {
                    hit.title.clone()
                };
                sess_col = sess_col.child(
                    col()
                        .key(format!("sess-hit-{idx}"))
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if is_active { p.elevated } else { p.panel })
                        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.select_session(sid_open.clone());
                        })
                        .child(
                            text(title)
                                .font(style_sm)
                                .color(if is_active {
                                    p.fg_primary
                                } else {
                                    p.fg_secondary
                                })
                                .truncate(),
                        )
                        .child(
                            text(format!("[{}] {}", hit.matched_in, hit.matched_snippet))
                                .font(style_xs)
                                .color(p.accent)
                                .truncate(),
                        ),
                );
            }
        }
    } else if s.agent_sessions.is_empty() {
        sess_col = sess_col.child(
            el().px(8.0).py(6.0).child(
                text("暂无历史会话，在右侧发送指令开始")
                    .font(style_xs)
                    .color(p.fg_muted),
            ),
        );
    } else {
        for (idx, sess) in s.agent_sessions.iter().take(100).enumerate() {
            let is_active = s.agent_active_session_id == sess.session_id;
            let sid_open = sess.session_id.clone();
            let sid_del = sess.session_id.clone();
            let title = if sess.title.is_empty() {
                sess.session_id.clone()
            } else {
                sess.title.clone()
            };
            sess_col = sess_col.child(
                row()
                    .key(format!("sess-row-{idx}"))
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(6.0)
                    .center_y()
                    .radius(p.tokens.layout.radius_sm)
                    .fill(if is_active { p.elevated } else { p.panel })
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.select_session(sid_open.clone());
                            })
                            .child(
                                text(title)
                                    .font(style_sm)
                                    .color(if is_active {
                                        p.fg_primary
                                    } else {
                                        p.fg_secondary
                                    })
                                    .truncate(),
                            )
                            .child(
                                text(format!(
                                    "{}/{} · {}",
                                    sess.provider, sess.model, sess.status
                                ))
                                .font(style_xs)
                                .color(p.fg_muted)
                                .truncate(),
                            ),
                    )
                    .child(
                        el().key(format!("sess-del-{idx}"))
                            .px(5.0)
                            .py(2.0)
                            .radius(p.tokens.layout.radius_sm)
                            .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                s.delete_session(sid_del.clone());
                            })
                            .child(text("×").font(style_xs).color(p.fg_muted)),
                    ),
            );
        }
    }

    let rail_footer = col()
        .key("rail-footer")
        .w_full()
        .child(el().w_full().h(1.0).fill(p.border_subtle))
        .child(
            el().px(8.0).py(8.0).child(
                el().key("left-rail-settings-btn")
                    .label("设置")
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(if s.settings_open { p.elevated } else { p.panel })
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.open_settings(SettingsSection::Preferences);
                    })
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .center_y()
                            .child(text("⚙ 设置").font(style_sm).color(p.fg_secondary))
                            .child(text("⌘,").font(style_xs).color(p.fg_muted)),
                    ),
            ),
        );

    col()
        .key("left-rail")
        .w(s.left_rail_width)
        .h_full()
        .fill(p.panel)
        .child(rail_top)
        .child(rail_nav)
        .child(
            el().px(14.0)
                .py(4.0)
                .child(text("会话").font(style_xs).color(p.fg_muted)),
        )
        .child(sess_search_bar)
        .child(sess_col)
        .child(rail_footer)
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
    wrap.child(
        row()
            .w_full()
            .py(14.0)
            .gap(16.0)
            .justify_between()
            .center_y()
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(3.0)
                    .child(
                        text(title.to_string())
                            .font(style_sm_med)
                            .color(p.fg_primary),
                    )
                    .child(text(desc.to_string()).font(style_xs).color(p.fg_secondary)),
            )
            .child(control),
    )
}

fn setting_toggle(
    key: &str,
    on: bool,
    p: &Palette,
    on_press: impl Fn(&mut DesktopState, &mut Tx) + 'static,
) -> El {
    let pill = el()
        .key(key)
        .w(36.0)
        .h(20.0)
        .px(2.0)
        .py(2.0)
        .radius(p.tokens.layout.radius_pill)
        .fill(if on { p.accent } else { p.elevated })
        .border(1.0, if on { p.accent } else { p.border_strong })
        .on_press(on_press);
    let knob = el()
        .w(14.0)
        .h(14.0)
        .radius(p.tokens.layout.radius_pill)
        .fill(if on { p.canvas } else { p.fg_secondary });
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
    el().key(key)
        .px(10.0)
        .py(5.0)
        .radius(p.tokens.layout.radius_sm)
        .fill(p.canvas)
        .border(1.0, p.border_subtle)
        .on_press(on_press)
        .child(
            text(format!("{label} ▾"))
                .font(style_sm)
                .color(p.fg_primary),
        )
}

fn build_settings_page(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let q = s.settings_search_input.text.trim().to_ascii_lowercase();
    let groups: &[(&str, &[SettingsSection])] = &[
        (
            "通用",
            &[
                SettingsSection::Preferences,
                SettingsSection::Appearance,
                SettingsSection::Shortcuts,
            ],
        ),
        (
            "服务与安全",
            &[
                SettingsSection::Providers,
                SettingsSection::Models,
                SettingsSection::Extensions,
                SettingsSection::Security,
                SettingsSection::Server,
            ],
        ),
        ("系统", &[SettingsSection::About]),
    ];

    let mut sidebar = col()
        .key("settings-sidebar")
        .w(220.0)
        .h_full()
        .px(12.0)
        .py(14.0)
        .gap(10.0)
        .fill(p.panel);
    if MACOS_TRAFFIC_LIGHTS_INSET_Y > 0.0 {
        sidebar = sidebar.child(
            el().key("macos-settings-inset")
                .h(MACOS_TRAFFIC_LIGHTS_INSET_Y),
        );
    }
    sidebar = sidebar
        .child(
            el().key("settings-back-btn")
                .w_full()
                .px(8.0)
                .py(6.0)
                .radius(p.tokens.layout.radius_sm)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.settings_open = false;
                })
                .child(text("← 返回应用").font(style_sm_med).color(p.fg_primary)),
        )
        .child(
            el().key("settings-search-box")
                .w_full()
                .h(30.0)
                .px(10.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .child(single_line_field(
                    &s.settings_search_input,
                    style_sm,
                    "settings-search-input",
                    "🔍 搜索设置…",
                    p,
                    |s: &mut DesktopState| &mut s.settings_search_input,
                )),
        );

    let mut nav_scroll = col()
        .key("settings-nav-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for (g_idx, &(_g_name, items)) in groups.iter().enumerate() {
        let mut group_col = col()
            .key(format!("settings-nav-grp-{g_idx}"))
            .w_full()
            .gap(2.0);
        let mut any_shown = false;
        for &sec in items {
            let title = sec.title();
            let sub = sec.subtitle();
            if !q.is_empty()
                && !title.to_ascii_lowercase().contains(&q)
                && !sub.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            any_shown = true;
            let active = s.settings_section == sec;
            group_col = group_col.child(
                el().key(format!("settings-nav-{}", sec.title()))
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(if active { p.elevated } else { p.panel })
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.settings_section = sec;
                        if sec == SettingsSection::Extensions {
                            s.trigger_agent_mcp_list();
                        }
                    })
                    .child(text(title).font(style_sm).color(if active {
                        p.fg_primary
                    } else {
                        p.fg_secondary
                    })),
            );
        }
        if any_shown {
            if g_idx > 0 {
                nav_scroll = nav_scroll.child(
                    el().key(format!("settings-nav-div-{g_idx}"))
                        .w_full()
                        .h(1.0)
                        .fill(p.border_subtle),
                );
            }
            nav_scroll = nav_scroll.child(group_col);
        }
    }
    sidebar = sidebar.child(nav_scroll);

    let right_header = row()
        .key("settings-page-header")
        .w_full()
        .justify_between()
        .center_y()
        .child(
            col()
                .gap(4.0)
                .child(
                    text(s.settings_section.title())
                        .font(ui_text(20.0, 600.0, 26.0))
                        .color(p.fg_primary),
                )
                .child(
                    text(s.settings_section.subtitle())
                        .font(style_sm)
                        .color(p.fg_secondary),
                ),
        )
        .child(
            el().key("settings-open-palette-link")
                .px(8.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.execute_command("workbench.command_palette", Some(tx));
                })
                .child(text("命令面板 ⌘K ↗").font(style_xs).color(p.fg_secondary)),
        );

    let mut content = col()
        .key("settings-content-scroll")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .px(44.0)
        .py(28.0)
        .gap(18.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(right_header);

    match s.settings_section {
        SettingsSection::Preferences => {
            let is_execute = s.agent_exec_mode == "execute";
            let lang_label = match s.locale {
                Locale::ZhCn => "简体中文",
                Locale::EnUs => "English",
            };
            let card = col()
                .key("settings-pref-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "pref-lang",
                    "界面语言",
                    "切换桌面端显示语言（简体中文 / English）",
                    setting_dropdown_pill(
                        "settings-locale-pill",
                        lang_label.to_string(),
                        p,
                        style_sm,
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.execute_command("view.toggle_locale", Some(tx));
                        },
                    ),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "pref-exec-mode",
                    "默认 Agent 模式",
                    "顾问模式所有写盘进待审队列；执行模式普通源码写前自动拍照并直写",
                    setting_dropdown_pill(
                        "settings-exec-mode-pill",
                        if is_execute {
                            "执行模式"
                        } else {
                            "顾问模式"
                        }
                        .to_string(),
                        p,
                        style_sm,
                        |s: &mut DesktopState, _tx: &mut Tx| {
                            s.toggle_exec_mode();
                        },
                    ),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "pref-role",
                    "默认 Agent 角色",
                    "选择发起新对话时的默认系统角色模板",
                    setting_dropdown_pill(
                        "settings-role-pill",
                        s.agent_role.clone(),
                        p,
                        style_sm,
                        |s: &mut DesktopState, _tx: &mut Tx| {
                            s.cycle_agent_role();
                        },
                    ),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "pref-git-signoff",
                    "Git 提交默认附带 DCO 签名 (-s)",
                    "按仓库贡献规范在提交消息末尾自动加入 Signed-off-by",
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
                    "展开右侧工作区抽屉",
                    "控制返回工作台时是否展开右侧文件、Diff、SSH 与传输面板",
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

            content = content
                .child(text("通用").font(style_sm_med).color(p.fg_primary))
                .child(card);
        }
        SettingsSection::Appearance => {
            let dark_active = s.theme_kind == ThemeKind::Dark;
            let theme_cards = row()
                .gap(10.0)
                .child(
                    el().key("settings-theme-dark")
                        .w(128.0)
                        .px(10.0)
                        .py(10.0)
                        .radius(p.tokens.layout.radius_md)
                        .fill(p.canvas)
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
                            col()
                                .gap(6.0)
                                .child(
                                    row()
                                        .w_full()
                                        .justify_between()
                                        .child(
                                            el().w(72.0)
                                                .h(28.0)
                                                .radius(4.0)
                                                .fill(Color::srgba_u8(0x13, 0x16, 0x1B, 0xFF)),
                                        )
                                        .child(
                                            text(if dark_active { "●" } else { "○" })
                                                .font(style_xs)
                                                .color(if dark_active {
                                                    p.accent
                                                } else {
                                                    p.fg_muted
                                                }),
                                        ),
                                )
                                .child(text("深色 Dark").font(style_xs).color(p.fg_primary)),
                        ),
                )
                .child(
                    el().key("settings-theme-light")
                        .w(128.0)
                        .px(10.0)
                        .py(10.0)
                        .radius(p.tokens.layout.radius_md)
                        .fill(p.canvas)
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
                            col()
                                .gap(6.0)
                                .child(
                                    row()
                                        .w_full()
                                        .justify_between()
                                        .child(
                                            el().w(72.0)
                                                .h(28.0)
                                                .radius(4.0)
                                                .fill(Color::srgba_u8(0xEE, 0xF0, 0xF4, 0xFF)),
                                        )
                                        .child(
                                            text(if !dark_active { "●" } else { "○" })
                                                .font(style_xs)
                                                .color(if !dark_active {
                                                    p.accent
                                                } else {
                                                    p.fg_muted
                                                }),
                                        ),
                                )
                                .child(text("浅色 Light").font(style_xs).color(p.fg_primary)),
                        ),
                );

            let card = col()
                .key("settings-appearance-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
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
                    "将左侧会话栏（220px）与右侧工作抽屉（520px）恢复到默认比例",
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
                .child(text("外观与布局").font(style_sm_med).color(p.fg_primary))
                .child(card);
        }
        SettingsSection::Shortcuts => {
            let shortcuts: &[(&str, &str, &str)] = &[
                ("命令面板", "搜索全部工作台操作与快捷跳转", "⌘K"),
                (
                    "保存当前文件",
                    "原子落盘当前编辑器中的修改并校验外部变更",
                    "⌘S",
                ),
                ("查找与替换", "在当前文件或工作区中查找匹配内容", "⌘F"),
                ("多光标向下扩展", "在下一行同列位置追加编辑光标", "⌥↓"),
                ("关闭当前标签", "关闭右侧文件抽屉中的当前编辑标签", "⌘W"),
            ];
            let mut card = col()
                .key("settings-shortcuts-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle);
            for (idx, &(title, desc, kbd)) in shortcuts.iter().enumerate() {
                card = card.child(setting_row(
                    &format!("sc-row-{idx}"),
                    title,
                    desc,
                    el().px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .child(text(kbd).font(style_xs).color(p.fg_primary)),
                    idx > 0,
                    p,
                    style_xs,
                    style_sm_med,
                ));
            }
            content = content
                .child(text("键盘映射").font(style_sm_med).color(p.fg_primary))
                .child(card);
        }
        SettingsSection::Providers => {
            let cloud_pills: &[(&str, &str, &str)] = &[
                ("deepseek", "DeepSeek", "api.deepseek.com"),
                ("anthropic", "Anthropic (Claude)", "api.anthropic.com"),
                ("openai", "OpenAI", "api.openai.com"),
                ("qwen", "通义千问 (Qwen)", "dashscope.aliyuncs.com"),
                ("glm", "智谱 (GLM)", "open.bigmodel.cn"),
                ("kimi", "月之暗面 (Kimi)", "api.moonshot.cn"),
                ("custom", "自定义 OpenAI 兼容", "任意兼容 /v1 端点"),
            ];
            let mut provider_card = col()
                .key("settings-providers-list-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle);

            for (idx, &(pid, pname, domain)) in cloud_pills.iter().enumerate() {
                let active = s.agent_provider == pid;
                let has_cred = s
                    .agent_presets
                    .iter()
                    .find(|pr| pr.id == pid)
                    .is_some_and(|pr| pr.has_credential);
                let status_txt = if active && has_cred {
                    "当前使用 · 已就绪"
                } else if active {
                    "当前选中"
                } else if has_cred {
                    "已配置密钥"
                } else {
                    "选择"
                };
                provider_card = provider_card.child(setting_row(
                    &format!("provider-row-{pid}"),
                    pname,
                    domain,
                    el().key(format!("settings-preset-{pid}"))
                        .px(10.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if active {
                            p.accent.alpha(0.16)
                        } else {
                            p.canvas
                        })
                        .border(1.0, if active { p.accent } else { p.border_subtle })
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            s.select_cloud_preset(pid);
                        })
                        .child(text(status_txt).font(style_xs).color(if active {
                            p.accent
                        } else if has_cred {
                            p.safe
                        } else {
                            p.fg_secondary
                        })),
                    idx > 0,
                    p,
                    style_xs,
                    style_sm_med,
                ));
            }

            let active_cred_hint = s
                .agent_presets
                .iter()
                .find(|pr| pr.id == s.agent_provider)
                .map_or_else(
                    || "填写 Key 后点击保存，写入 0600 凭据库".to_string(),
                    |pr| {
                        if pr.has_credential {
                            format!("密钥已就绪（来源: {}）", pr.credential_source)
                        } else if pr.api_key_env.is_empty() {
                            "未配置密钥".to_string()
                        } else {
                            format!("未配置（可填入保存或设环境变量 {}）", pr.api_key_env)
                        }
                    },
                );

            let cred_card = col()
                .key("settings-cred-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "prov-base-url",
                    "端点 Base URL",
                    "自定义兼容接口或代理网关地址",
                    el().key("settings-base-url-box")
                        .w(320.0)
                        .h(30.0)
                        .px(10.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .child(single_line_field(
                            &s.agent_base_url_input,
                            style_sm,
                            "agent-base-url-input",
                            "https://api.deepseek.com",
                            p,
                            |s: &mut DesktopState| &mut s.agent_base_url_input,
                        )),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "prov-api-key",
                    "API Key 凭据",
                    &active_cred_hint,
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(
                            el().key("settings-api-key-box")
                                .w(220.0)
                                .h(30.0)
                                .px(10.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_subtle)
                                .child(single_line_field(
                                    &s.agent_api_key_input,
                                    style_sm,
                                    "agent-api-key-input",
                                    "留空保留现有密钥",
                                    p,
                                    |s: &mut DesktopState| &mut s.agent_api_key_input,
                                )),
                        )
                        .child(
                            el().key("settings-save-default-btn")
                                .px(12.0)
                                .py(6.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.safe)
                                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                    s.blur_text_inputs(Some(tx));
                                    s.trigger_agent_provider_config(true);
                                })
                                .child(text("保存为默认").font(style_xs).color(p.canvas)),
                        ),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(
                    text("云端与兼容服务商")
                        .font(style_sm_med)
                        .color(p.fg_primary),
                )
                .child(provider_card)
                .child(
                    text("当前端点与密钥")
                        .font(style_sm_med)
                        .color(p.fg_primary),
                )
                .child(cred_card);
        }
        SettingsSection::Models => {
            let active_preset = s
                .agent_presets
                .iter()
                .find(|pr| pr.id == s.agent_provider)
                .cloned();
            let mut sugg_row = row().gap(6.0).center_y();
            if let Some(pr) = active_preset {
                for (m_idx, m_name) in pr.suggested_models.iter().take(4).enumerate() {
                    let selected = s.agent_model_input.text.trim() == m_name;
                    let m_clone = m_name.clone();
                    sugg_row = sugg_row.child(
                        el().key(format!("settings-sugg-model-{m_idx}"))
                            .px(8.0)
                            .py(4.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(if selected { p.elevated } else { p.canvas })
                            .border(1.0, if selected { p.accent } else { p.border_subtle })
                            .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                s.agent_model = m_clone.clone();
                                s.agent_model_input = TextEdit::new(&m_clone);
                            })
                            .child(text(m_name.clone()).font(style_xs).color(if selected {
                                p.accent
                            } else {
                                p.fg_secondary
                            })),
                    );
                }
            } else {
                sugg_row =
                    sugg_row.child(text("请直接输入模型 ID").font(style_xs).color(p.fg_muted));
            }

            let egress_choices: &[(&str, &str)] = &[
                ("cloud_direct", "cloud_direct"),
                ("client_proxy", "client_proxy"),
                ("local_only", "local_only"),
            ];
            let mut egress_row = row().gap(6.0).center_y();
            for &(em_id, em_label) in egress_choices {
                let active = s.agent_egress_mode == em_id;
                egress_row = egress_row.child(
                    el().key(format!("settings-egress-{em_id}"))
                        .px(9.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if active {
                            if em_id == "local_only" {
                                p.safe.alpha(0.18)
                            } else {
                                p.advisor.alpha(0.18)
                            }
                        } else {
                            p.canvas
                        })
                        .border(
                            1.0,
                            if active {
                                if em_id == "local_only" {
                                    p.safe
                                } else {
                                    p.advisor
                                }
                            } else {
                                p.border_subtle
                            },
                        )
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            s.agent_egress_mode = em_id.to_string();
                        })
                        .child(text(em_label).font(style_xs).color(if active {
                            p.fg_primary
                        } else {
                            p.fg_muted
                        })),
                );
            }

            let card = col()
                .key("settings-models-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "mod-name",
                    "当前模型 ID",
                    &format!("所属服务商: {}", s.agent_provider),
                    el().key("settings-model-box")
                        .w(240.0)
                        .h(30.0)
                        .px(10.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .child(single_line_field(
                            &s.agent_model_input,
                            style_sm,
                            "agent-model-input",
                            "deepseek-chat",
                            p,
                            |s: &mut DesktopState| &mut s.agent_model_input,
                        )),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "mod-sugg",
                    "常用推荐模型",
                    "点击下方胶囊快速切换当前服务商的推荐模型",
                    sugg_row,
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "mod-egress",
                    "D60 数据出境策略",
                    "控制是否允许代码上下文直连云端、走客户端代理或严格仅本机",
                    egress_row,
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "mod-save",
                    "保存为全局默认配置",
                    "写入用户目录 config.toml 并立刻热更新已打开的工作区运行时",
                    el().key("settings-save-default-btn")
                        .px(12.0)
                        .py(6.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.safe)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.trigger_agent_provider_config(true);
                        })
                        .child(text("保存为默认").font(style_xs).color(p.canvas)),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            let mut role_card = col()
                .key("settings-role-routing-card")
                .w_full()
                .px(18.0)
                .py(8.0)
                .gap(10.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle);

            if s.agent_roles.is_empty() {
                role_card = role_card.child(
                    text("角色模型路由将在连接 harnixd 并加载设置后显示（支持 .harnix/agents/*.md 自定义角色）。")
                        .font(style_xs)
                        .color(p.fg_muted),
                );
            } else {
                for role in &s.agent_roles {
                    let r_name = role.name.clone();
                    let r_name_bind = r_name.clone();
                    let r_name_fb = r_name.clone();
                    let bind_te = s
                        .agent_role_binding_inputs
                        .get(&r_name)
                        .unwrap_or(&s.agent_role_empty_input);
                    let fb_te = s
                        .agent_role_fallback_inputs
                        .get(&r_name)
                        .unwrap_or(&s.agent_role_empty_input);
                    let source_tag = if role.source == "builtin" {
                        "内建角色".to_string()
                    } else {
                        format!("模板: {}", role.source)
                    };
                    let mut role_block = col()
                        .key(format!("role-route-row-{r_name}"))
                        .w_full()
                        .py(8.0)
                        .gap(6.0)
                        .child(
                            row()
                                .w_full()
                                .justify_between()
                                .center_y()
                                .child(
                                    col()
                                        .gap(2.0)
                                        .child(
                                            text(format!("{}  [{}]", role.title, source_tag))
                                                .font(style_sm_med)
                                                .color(p.fg_primary),
                                        )
                                        .child(
                                            text(role.description.clone())
                                                .font(style_xs)
                                                .color(p.fg_muted),
                                        ),
                                )
                                .child(
                                    el().px(8.0)
                                        .py(3.0)
                                        .radius(p.tokens.layout.radius_sm)
                                        .fill(p.canvas)
                                        .border(1.0, p.border_subtle)
                                        .child(
                                            text(format!(
                                                "{}/{} · {}",
                                                role.effective_provider,
                                                role.effective_model,
                                                role.source_layer
                                            ))
                                            .font(style_xs)
                                            .color(p.accent),
                                        ),
                                ),
                        )
                        .child(
                            row()
                                .w_full()
                                .gap(10.0)
                                .center_y()
                                .child(
                                    el().key(format!("role-bind-box-{r_name}"))
                                        .grow(1.0)
                                        .h(28.0)
                                        .px(8.0)
                                        .radius(p.tokens.layout.radius_sm)
                                        .fill(p.canvas)
                                        .border(1.0, p.border_subtle)
                                        .child(single_line_field(
                                            bind_te,
                                            style_xs,
                                            format!("role-bind-input-{r_name}"),
                                            "绑定模型 (provider::model，留空回退)",
                                            p,
                                            move |s: &mut DesktopState| {
                                                s.agent_role_binding_inputs
                                                    .entry(r_name_bind.clone())
                                                    .or_insert_with(|| TextEdit::new(""))
                                            },
                                        )),
                                )
                                .child(
                                    el().key(format!("role-fb-box-{r_name}"))
                                        .grow(1.0)
                                        .h(28.0)
                                        .px(8.0)
                                        .radius(p.tokens.layout.radius_sm)
                                        .fill(p.canvas)
                                        .border(1.0, p.border_subtle)
                                        .child(single_line_field(
                                            fb_te,
                                            style_xs,
                                            format!("role-fb-input-{r_name}"),
                                            "备用模型链 (逗号分隔 provider::model)",
                                            p,
                                            move |s: &mut DesktopState| {
                                                s.agent_role_fallback_inputs
                                                    .entry(r_name_fb.clone())
                                                    .or_insert_with(|| TextEdit::new(""))
                                            },
                                        )),
                                ),
                        );
                    if !role.warnings.is_empty() {
                        role_block = role_block.child(
                            text(role.warnings.join("；"))
                                .font(style_xs)
                                .color(p.advisor),
                        );
                    }
                    role_block = role_block.child(el().w_full().h(1.0).fill(p.border_subtle));
                    role_card = role_card.child(role_block);
                }
            }

            role_card = role_card
                .child(setting_row(
                    "mod-role-budget",
                    "单任务步数与 Token 预算上限（FR-F24）",
                    "达到 80% 触发温和预算提示，超限触发单任务熔断",
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(
                            el().key("settings-max-steps-box")
                                .w(76.0)
                                .h(28.0)
                                .px(8.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_subtle)
                                .child(single_line_field(
                                    &s.agent_task_max_steps_input,
                                    style_xs,
                                    "settings-max-steps-input",
                                    "16",
                                    p,
                                    |s: &mut DesktopState| &mut s.agent_task_max_steps_input,
                                )),
                        )
                        .child(text("步 /").font(style_xs).color(p.fg_muted))
                        .child(
                            el().key("settings-token-budget-box")
                                .w(110.0)
                                .h(28.0)
                                .px(8.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_subtle)
                                .child(single_line_field(
                                    &s.agent_task_token_budget_input,
                                    style_xs,
                                    "settings-token-budget-input",
                                    "500000",
                                    p,
                                    |s: &mut DesktopState| &mut s.agent_task_token_budget_input,
                                )),
                        )
                        .child(text("tokens").font(style_xs).color(p.fg_muted)),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "mod-same-model-warn",
                    "隐藏 reviewer 与 implementer 同模型提示（FR-F26）",
                    "关闭后保留软提示但不阻断同模型交叉审查",
                    setting_toggle(
                        "settings-ignore-same-model-warn",
                        s.agent_ignore_same_model_warning,
                        p,
                        |s: &mut DesktopState, _tx: &mut Tx| {
                            s.agent_ignore_same_model_warning = !s.agent_ignore_same_model_warning;
                        },
                    ),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "mod-save-roles",
                    "保存角色模型路由与预算配置",
                    "写入用户目录 config.toml，支持跨模型备用链（FR-F25）与同模型提醒",
                    el().key("settings-save-roles-btn")
                        .px(12.0)
                        .py(6.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.trigger_agent_role_routing_save();
                        })
                        .child(text("保存角色路由").font(style_xs).color(p.canvas)),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(
                    text("模型与网络策略")
                        .font(style_sm_med)
                        .color(p.fg_primary),
                )
                .child(card)
                .child(
                    text("角色模型路由（D26 / .harnix/agents/*.md）")
                        .font(style_sm_med)
                        .color(p.fg_primary),
                )
                .child(role_card);
        }
        SettingsSection::Extensions => {
            let header_row = row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text(format!("已配置 {} 个 MCP 服务", s.mcp_servers.len()))
                        .font(style_sm_med)
                        .color(p.fg_primary),
                )
                .child(
                    el().key("mcp-refresh-btn")
                        .px(10.0)
                        .py(6.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.trigger_agent_mcp_list();
                        })
                        .child(text("刷新列表").font(style_xs).color(p.fg_primary)),
                );
            content = content.child(header_row);

            if s.mcp_servers.is_empty() {
                content = content.child(
                    el().key("mcp-empty-card")
                        .w_full()
                        .px(18.0)
                        .py(16.0)
                        .radius(p.tokens.layout.radius_md)
                        .fill(p.panel)
                        .border(1.0, p.border_subtle)
                        .child(
                            text("尚未配置 MCP 服务。可在下方新增，或编辑工作区 `.harnix/mcp.json` / 用户级 `mcp.json`。")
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

                    let mut actions = row().gap(8.0);
                    if !srv.trusted
                        || srv.status == "fingerprint_changed"
                        || srv.status == "circuit_open"
                    {
                        actions = actions.child(
                            el().key(format!("mcp-trust-{}", srv.name))
                                .px(10.0)
                                .py(6.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.safe)
                                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                    s.blur_text_inputs(Some(tx));
                                    if let Some(client) = &s.client {
                                        client.request_agent_mcp_trust(AgentMcpTrustReq {
                                            workspace_root: s.workspace_root_str(),
                                            name: srv_name_trust.clone(),
                                            trusted: true,
                                            enabled: true,
                                            is_trusted_input: true,
                                        });
                                    }
                                })
                                .child(text("信任并启用").font(style_xs).color(p.canvas)),
                        );
                    } else {
                        actions = actions
                            .child(
                                el().key(format!("mcp-toggle-{}", srv.name))
                                    .px(10.0)
                                    .py(6.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.elevated)
                                    .border(1.0, p.border_subtle)
                                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                        s.blur_text_inputs(Some(tx));
                                        if let Some(client) = &s.client {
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
                                    .px(10.0)
                                    .py(6.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.elevated)
                                    .border(1.0, p.border_subtle)
                                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                        s.blur_text_inputs(Some(tx));
                                        if let Some(client) = &s.client {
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
                    actions = actions.child(
                        el().key(format!("mcp-del-{}", srv.name))
                            .px(10.0)
                            .py(6.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.elevated)
                            .border(1.0, p.border_subtle)
                            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                if let Some(client) = &s.client {
                                    client.request_agent_mcp_delete(
                                        s.workspace_root_str(),
                                        srv_scope_del.clone(),
                                        srv_name_del.clone(),
                                    );
                                }
                            })
                            .child(text("删除").font(style_xs).color(p.danger)),
                    );

                    let mut card = col()
                        .key(format!("mcp-card-{}", srv.name))
                        .w_full()
                        .px(18.0)
                        .py(14.0)
                        .gap(8.0)
                        .radius(p.tokens.layout.radius_md)
                        .fill(p.panel)
                        .border(1.0, p.border_subtle)
                        .child(
                            row()
                                .w_full()
                                .justify_between()
                                .center_y()
                                .child(
                                    row()
                                        .gap(8.0)
                                        .center_y()
                                        .child(
                                            text(srv.name.clone())
                                                .font(style_sm_med)
                                                .color(p.fg_primary),
                                        )
                                        .child(
                                            el().px(8.0)
                                                .py(3.0)
                                                .radius(p.tokens.layout.radius_sm)
                                                .fill(p.elevated)
                                                .child(
                                                    text(srv.scope.clone())
                                                        .font(style_xs)
                                                        .color(p.fg_secondary),
                                                ),
                                        )
                                        .child(
                                            el().px(8.0)
                                                .py(3.0)
                                                .radius(p.tokens.layout.radius_sm)
                                                .fill(p.elevated)
                                                .child(
                                                    text(srv.status.clone())
                                                        .font(style_xs)
                                                        .color(badge_color),
                                                ),
                                        ),
                                )
                                .child(actions),
                        )
                        .child(
                            text(format!("命令: {}", srv.command_preview))
                                .font(style_xs)
                                .color(p.fg_secondary),
                        )
                        .child(
                            text(format!(
                                "指纹: {fp_short} · 网络: {} · 能力: {} · 工具: {}",
                                if srv.allow_network {
                                    "声明允许"
                                } else {
                                    "默认无网"
                                },
                                if srv.capabilities.is_empty() {
                                    "未声明".to_string()
                                } else {
                                    srv.capabilities.join(", ")
                                },
                                srv.tools.len()
                            ))
                            .font(style_xs)
                            .color(p.fg_muted),
                        );

                    if !srv.last_error.is_empty() {
                        card = card.child(
                            text(format!("最近异常: {}", srv.last_error))
                                .font(style_xs)
                                .color(p.danger),
                        );
                    }
                    if !srv.tools.is_empty() {
                        let tool_summary = srv
                            .tools
                            .iter()
                            .map(|t| t.namespaced_name.as_str())
                            .collect::<Vec<_>>()
                            .join(" · ");
                        card = card.child(
                            el().w_full()
                                .px(10.0)
                                .py(8.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_subtle)
                                .child(
                                    text(format!("暴露工具: {tool_summary}"))
                                        .font(style_xs)
                                        .color(p.fg_primary),
                                ),
                        );
                    }
                    content = content.child(card);
                }
            }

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
                        .child(
                            text("项目级 (.harnix/mcp.json)")
                                .font(style_xs)
                                .color(p.fg_primary),
                        ),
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
                        .child(text("用户级 (mcp.json)").font(style_xs).color(p.fg_primary)),
                );

            let add_card = col()
                .key("mcp-add-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "mcp-draft-scope",
                    "配置作用域",
                    "项目级仅对当前工作区生效并覆盖同名用户级配置",
                    scope_row,
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "mcp-draft-name-row",
                    "服务名称",
                    "用于生成工具前缀 mcp__<name>__<tool>",
                    el().w(240.0)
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
                ))
                .child(setting_row(
                    "mcp-draft-cmd-row",
                    "启动命令",
                    "stdio 可执行程序路径或命令名（默认脱敏环境变量）",
                    el().w(280.0)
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
                    "空格分隔的参数列表",
                    el().w(280.0)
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
                ))
                .child(setting_row(
                    "mcp-draft-caps-row",
                    "能力声明",
                    "逗号分隔（供首次授信前核对，新增后需点击「信任并启用」）",
                    el().w(240.0)
                        .h(30.0)
                        .px(10.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .child(single_line_field(
                            &s.mcp_draft_capabilities,
                            style_sm,
                            "mcp-draft-caps-input",
                            "tools.read",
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
                    "添加并锁定指纹",
                    "写入对应 mcp.json；未点击信任前不会自动拉起子进程",
                    el().key("mcp-draft-save-btn")
                        .px(12.0)
                        .py(6.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.trigger_agent_mcp_upsert();
                        })
                        .child(text("保存服务配置").font(style_xs).color(p.canvas)),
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
        SettingsSection::Security => {
            let (trusted, bs, pm, src_summary) = if let Some(cfg) = &s.config_inspect {
                (
                    cfg.trusted,
                    cfg.allow_build_scripts,
                    cfg.allow_proc_macros,
                    if cfg.sources.is_empty() {
                        "内置默认 (未加载外部覆盖)".to_string()
                    } else {
                        cfg.sources.join(" | ")
                    },
                )
            } else {
                (false, false, false, "待同步三级配置…".to_string())
            };

            let card = col()
                .key("settings-security-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "sec-trust",
                    "D65 信任当前工作区",
                    &format!("当前 buildScripts={bs}, procMacro={pm} · 来源: {src_summary}"),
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
                    "校验防篡改加密审计链",
                    "验证本地加密日志链条与外部检查点完整性（D67）",
                    el().key("settings-audit-verify-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_strong)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.settings_open = false;
                            s.execute_command("agent.audit_verify", None);
                        })
                        .child(text("立即校验").font(style_xs).color(p.fg_primary)),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(
                    text("工作区信任与审计")
                        .font(style_sm_med)
                        .color(p.fg_primary),
                )
                .child(card);
        }
        SettingsSection::Server => {
            let pid_str = s
                .snapshot
                .server_pid
                .map_or_else(|| "-".to_string(), |pid| pid.to_string());
            let rtt_str = s
                .snapshot
                .last_ping_rtt_ms
                .map_or_else(|| "-".to_string(), |ms| format!("{ms:.2} ms"));
            let card = col()
                .key("settings-server-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "srv-ping",
                    "harnixd 无头服务端状态",
                    &format!(
                        "{} · PID {pid_str} · RTT {rtt_str}",
                        s.snapshot.status_label
                    ),
                    el().key("settings-ping-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            if let Some(client) = &s.client {
                                s.pending_ping = true;
                                client.request_ping();
                                tx.wake_after(Duration::from_millis(20));
                            }
                        })
                        .child(text("Ping 探测").font(style_xs).color(p.canvas)),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "srv-ssh",
                    "SSH 单隧道与远程节点",
                    "前往右侧 SSH 连接工作区管理远端宿主机、端口转发与保活终端",
                    el().key("settings-goto-ssh-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_strong)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.settings_open = false;
                            s.drawer_open = true;
                            s.drawer_tab = DrawerTab::Remote;
                            s.trigger_port_forward_list();
                        })
                        .child(text("打开 SSH 工作区").font(style_xs).color(p.fg_primary)),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(text("连接与隧道").font(style_sm_med).color(p.fg_primary))
                .child(card);
        }
        SettingsSection::About => {
            let card = col()
                .key("settings-about-card")
                .w_full()
                .px(18.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(setting_row(
                    "abt-ver",
                    "Harnix 跨平台 IDE",
                    "无头服务端 (harnixd) + 原生 Rust/rune 瘦桌面端",
                    text(format!("Proto v{}", s.snapshot.protocol_version))
                        .font(style_xs)
                        .color(p.fg_muted),
                    false,
                    p,
                    style_xs,
                    style_sm_med,
                ))
                .child(setting_row(
                    "abt-sec",
                    "安全与隔离架构",
                    "核心 crate unsafe_code = forbid · OS 沙箱 · 外部 GIT_DIR 影子快照 · 防篡改审计",
                    text("M4b-1").font(style_xs).color(p.safe),
                    true,
                    p,
                    style_xs,
                    style_sm_med,
                ));

            content = content
                .child(text("关于项目").font(style_sm_med).color(p.fg_primary))
                .child(card);
        }
    }

    row()
        .key("settings-page-root")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.canvas)
        .child(sidebar)
        .child(el().w(1.0).h_full().fill(p.border_subtle))
        .child(content)
}

#[allow(clippy::too_many_arguments)]
fn render_agent_markdown(
    key_prefix: &str,
    body: &str,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
) -> El {
    let md = parse_markdown(body);
    let mut box_col = col().w_full().gap(6.0);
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
            }
            MarkdownBlock::CodeBlock { lang, code } => col()
                .key(format!("{key_prefix}-c-{b_idx}"))
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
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
                .child(text(code.clone()).font(code_style).color(p.fg_primary)),
            MarkdownBlock::TaskItem { checked, text: it } => {
                text(format!("{} {it}", if *checked { "[x]" } else { "[ ]" }))
                    .key(format!("{key_prefix}-t-{b_idx}"))
                    .font(style_base)
                    .color(if *checked { p.safe } else { p.fg_primary })
            }
            MarkdownBlock::BulletItem(it) => text(format!("• {it}"))
                .key(format!("{key_prefix}-li-{b_idx}"))
                .font(style_base)
                .color(p.fg_primary),
            MarkdownBlock::Quote(q) => el()
                .key(format!("{key_prefix}-q-{b_idx}"))
                .w_full()
                .px(10.0)
                .py(4.0)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .child(text(q.clone()).font(style_sm).color(p.fg_secondary)),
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
                            .grow(1.0),
                    );
                }
                tbl = tbl.child(hr);
                for cells in rows.iter().take(20) {
                    let mut rr = row().w_full().px(6.0).py(3.0).gap(8.0);
                    for c in cells {
                        rr = rr.child(
                            text(c.clone())
                                .font(style_sm)
                                .color(p.fg_secondary)
                                .grow(1.0),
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
            MarkdownBlock::Paragraph(txt) => text(txt.clone())
                .key(format!("{key_prefix}-p-{b_idx}"))
                .font(style_base)
                .color(p.fg_primary),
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
    let pending_count = s.agent_status.as_ref().map_or(0, |st| {
        st.pending_patches
            .iter()
            .filter(|x| x.status == "pending")
            .count()
            + st.pending_grants
                .iter()
                .filter(|x| x.status == "pending")
                .count()
    });
    let first_pending = s.agent_status.as_ref().and_then(|st| {
        st.pending_patches
            .iter()
            .find(|x| x.status == "pending")
            .cloned()
    });
    let first_pending_grant = s.agent_status.as_ref().and_then(|st| {
        st.pending_grants
            .iter()
            .find(|g| g.status == "pending")
            .cloned()
    });

    let ws_name = s
        .workspace_root
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("workspace");
    let session_title = s
        .agent_sessions
        .iter()
        .find(|sess| sess.session_id == s.agent_active_session_id)
        .map(|sess| sess.title.as_str())
        .filter(|t| !t.is_empty())
        .unwrap_or("新会话");

    let mut top_left = row().grow(1.0).min_w(0.0).gap(8.0).center_y();
    if !s.left_rail_open {
        if MACOS_TRAFFIC_LIGHTS_INSET_X > 0.0 {
            top_left = top_left.child(
                el().key("macos-stage-inset")
                    .w(MACOS_TRAFFIC_LIGHTS_INSET_X),
            );
        }
        top_left = top_left.child(
            el().key("stage-show-left-btn")
                .px(6.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.execute_command("view.toggle_left_rail", Some(tx));
                })
                .child(text("◧").font(style_xs).color(p.fg_secondary)),
        );
    }
    top_left = top_left
        .child(
            text(format!("{ws_name} /"))
                .font(style_sm)
                .color(p.fg_muted),
        )
        .child(
            text(session_title.to_string())
                .font(style_sm_med)
                .color(p.fg_primary)
                .truncate(),
        );

    let mut top_right = row().gap(8.0).center_y();
    if pending_count > 0 {
        top_right = top_right.child(
            el().key("agent-open-review-btn")
                .px(8.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.advisor.alpha(0.18))
                .border(1.0, p.advisor)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.execute_command("agent.review_drawer", None);
                })
                .child(
                    text(format!("待审 ({pending_count})"))
                        .font(style_xs)
                        .color(p.advisor),
                ),
        );
    }
    top_right = top_right.child(
        el().key("drawer-toggle-btn")
            .label(if s.drawer_open {
                "收起工作区"
            } else {
                "展开工作区"
            })
            .px(6.0)
            .py(3.0)
            .radius(p.tokens.layout.radius_sm)
            .fill(if s.drawer_open { p.elevated } else { p.panel })
            .border(1.0, p.border_subtle)
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.execute_command("view.toggle_drawer", Some(tx));
            })
            .child(text("◨").font(style_xs).color(if s.drawer_open {
                p.fg_primary
            } else {
                p.fg_secondary
            })),
    );

    let header = col()
        .key("agent-center-header")
        .w_full()
        .child(
            row()
                .w_full()
                .h(p.tokens.layout.topbar_height)
                .px(16.0)
                .gap(10.0)
                .center_y()
                .justify_between()
                .child(top_left)
                .child(top_right),
        )
        .child(el().w_full().h(1.0).fill(p.border_subtle));

    let mut timeline = col()
        .key("agent-timeline-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(32.0)
        .py(20.0)
        .gap(16.0)
        .scroll(ScrollSpec { stick_bottom: true });

    for (idx, item) in s.agent_timeline.iter().enumerate() {
        let is_user = item.role_tag == "user";
        if is_user {
            let mut bubble_col = col()
                .key(format!("agent-msg-{idx}"))
                .w_full()
                .gap(4.0)
                .child(
                    row().w_full().child(el().grow(1.0)).child(
                        col()
                            .px(13.0)
                            .py(9.0)
                            .radius(p.tokens.layout.radius_md)
                            .fill(p.elevated)
                            .child(text(item.body.clone()).font(style_base).color(p.fg_primary)),
                    ),
                );
            if let Some(msg_idx) = item.message_index
                && !s.agent_active_session_id.is_empty()
            {
                let mut action_row = row().w_full().gap(6.0).child(el().grow(1.0));
                action_row = action_row
                    .child(
                        el().key(format!("msg-fork-{idx}"))
                            .px(7.0)
                            .py(2.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.panel)
                            .border(1.0, p.border_subtle)
                            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.trigger_session_branch(msg_idx, "fork");
                            })
                            .child(text("分叉").font(style_xs).color(p.fg_secondary)),
                    )
                    .child(
                        el().key(format!("msg-rewind-chat-{idx}"))
                            .px(7.0)
                            .py(2.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.panel)
                            .border(1.0, p.border_subtle)
                            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.trigger_session_branch(msg_idx, "rewind_conversation");
                            })
                            .child(text("仅回退对话").font(style_xs).color(p.fg_secondary)),
                    );
                if item.checkpoint_snapshot_id.is_some() {
                    action_row = action_row
                        .child(
                            el().key(format!("msg-restore-code-{idx}"))
                                .px(7.0)
                                .py(2.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.panel)
                                .border(1.0, p.border_subtle)
                                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                    s.blur_text_inputs(Some(tx));
                                    s.trigger_session_branch(msg_idx, "restore_code_only");
                                })
                                .child(text("仅恢复代码").font(style_xs).color(p.advisor)),
                        )
                        .child(
                            el().key(format!("msg-rewind-both-{idx}"))
                                .px(7.0)
                                .py(2.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.panel)
                                .border(1.0, p.border_subtle)
                                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                    s.blur_text_inputs(Some(tx));
                                    s.trigger_session_branch(msg_idx, "rewind_both");
                                })
                                .child(text("回退并恢复文件").font(style_xs).color(p.danger)),
                        );
                }
                bubble_col = bubble_col.child(action_row);
            }
            timeline = timeline.child(bubble_col);
            continue;
        }

        let mut turn = col().key(format!("agent-msg-{idx}")).w_full().gap(8.0);
        if !item.reasoning.is_empty() {
            turn = turn.child(
                text(format!("思考摘要：{}", item.reasoning))
                    .font(style_xs)
                    .color(p.fg_muted),
            );
        }
        turn = turn.child(render_agent_markdown(
            &format!("ag-md-{idx}"),
            &item.body,
            p,
            style_xs,
            style_sm,
            style_sm_med,
            style_base,
            code_style,
        ));
        if !item.tool_cards.is_empty() {
            let mut summary_row = row().w_full().gap(6.0).center_y();
            for (c_idx, tc) in item.tool_cards.iter().enumerate() {
                let prefix = if tc.expanded { "▾" } else { "▸" };
                summary_row = summary_row.child(
                    el().key(format!("agent-tool-{idx}-{c_idx}"))
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if tc.expanded { p.elevated } else { p.canvas })
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            s.toggle_tool_card(idx, c_idx);
                        })
                        .child(
                            text(format!("{prefix} {}", tc.title))
                                .font(style_xs)
                                .color(p.fg_secondary),
                        ),
                );
            }
            turn = turn.child(summary_row);
            for (c_idx, tc) in item.tool_cards.iter().enumerate() {
                if tc.expanded && !tc.detail.is_empty() {
                    let preview: String = tc.detail.chars().take(1200).collect();
                    turn = turn.child(
                        el().key(format!("agent-tool-detail-{idx}-{c_idx}"))
                            .w_full()
                            .px(10.0)
                            .py(6.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.panel)
                            .border(1.0, p.border_subtle)
                            .child(text(preview).font(code_style).color(p.fg_secondary)),
                    );
                }
            }
        }
        timeline = timeline.child(turn);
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

    if s.agent_running
        || !s.agent_streaming_text.is_empty()
        || !s.agent_streaming_reasoning.is_empty()
        || !s.agent_pending_tool_cards.is_empty()
    {
        let status_label = if s.agent_running {
            if s.agent_pending_tool_cards.is_empty() {
                "正在执行中…".to_string()
            } else {
                format!(
                    "正在执行中 · 已执行 {} 个工具",
                    s.agent_pending_tool_cards.len()
                )
            }
        } else {
            "流式输出".to_string()
        };
        let mut streaming_card = col()
            .key("agent-streaming-card")
            .w_full()
            .gap(8.0)
            .child(text(status_label).font(style_xs).color(p.accent));

        if !s.agent_streaming_reasoning.is_empty() {
            streaming_card = streaming_card.child(
                col()
                    .key("agent-streaming-thinking")
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .gap(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.panel)
                    .border(1.0, p.border_subtle)
                    .child(text("思考过程").font(style_xs).color(p.fg_muted))
                    .child(
                        text(s.agent_streaming_reasoning.clone())
                            .font(style_xs)
                            .color(p.fg_secondary),
                    ),
            );
        }

        if !s.agent_pending_tool_cards.is_empty() {
            let mut tools_col = col().key("agent-streaming-tools").w_full().gap(4.0);
            for (t_idx, tc) in s.agent_pending_tool_cards.iter().enumerate() {
                tools_col = tools_col.child(
                    row()
                        .key(format!("stream-tool-{t_idx}"))
                        .w_full()
                        .px(8.0)
                        .py(4.0)
                        .gap(6.0)
                        .center_y()
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .child(text("⚙").font(style_xs).color(p.accent))
                        .child(
                            text(tc.title.clone())
                                .font(style_xs)
                                .color(p.fg_secondary)
                                .truncate(),
                        ),
                );
            }
            streaming_card = streaming_card.child(tools_col);
        }

        if !s.agent_streaming_text.is_empty() {
            streaming_card = streaming_card.child(
                text(s.agent_streaming_text.clone())
                    .font(style_sm)
                    .color(p.fg_primary),
            );
        }

        timeline = timeline.child(streaming_card);
    }

    let is_execute = s.agent_exec_mode == "execute";
    let is_remote = s.snapshot.is_remote;
    let host_label = if is_remote {
        let h = if s.snapshot.remote_host.is_empty() {
            "remote"
        } else {
            s.snapshot.remote_host.as_str()
        };
        let state_txt = if s.snapshot.connected {
            "已连接"
        } else {
            "已断开"
        };
        format!("ssh:{h} · {state_txt}")
    } else {
        "本机".to_string()
    };
    let host_color = if is_remote {
        if s.snapshot.connected {
            c(p.tokens.colors.signal.remote)
        } else {
            p.danger
        }
    } else {
        p.fg_secondary
    };
    let lease_writable = s.mode == AppMode::LiteSingleFile || s.snapshot.connected;

    let mut composer_dock = col()
        .key("agent-composer-box")
        .w_full()
        .px(32.0)
        .py(14.0)
        .gap(8.0);
    if let Some(patch) = first_pending {
        let high_risk = !patch.human_exec_trigger_warning.is_empty();
        let strip_color = if high_risk { p.danger } else { p.advisor };
        composer_dock = composer_dock.child(
            row()
                .key("agent-approval-strip")
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(p.tokens.layout.radius_md)
                .fill(strip_color.alpha(0.12))
                .border(1.0, strip_color.alpha(0.45))
                .justify_between()
                .center_y()
                .child(
                    text(format!(
                        "{} · {}",
                        if high_risk {
                            "需审批 · 触发器写入"
                        } else {
                            "待审补丁"
                        },
                        patch.rel_path
                    ))
                    .font(style_xs)
                    .color(strip_color)
                    .truncate(),
                )
                .child(
                    el().key("strip-review-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_strong)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.execute_command("agent.review_drawer", None);
                        })
                        .child(text("核查 Diff").font(style_xs).color(p.fg_primary)),
                ),
        );
    } else if let Some(grant) = first_pending_grant {
        let rid = grant.request_id.clone();
        let tok = grant.approval_token.clone();
        composer_dock = composer_dock.child(
            row()
                .key("agent-grant-strip")
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.advisor.alpha(0.14))
                .border(1.0, p.advisor.alpha(0.5))
                .justify_between()
                .center_y()
                .child(
                    text(format!("沙箱升级 [{}] · {}", grant.profile, grant.reason))
                        .font(style_xs)
                        .color(p.advisor)
                        .truncate(),
                )
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(
                            el().key("strip-grant-approve-btn")
                                .px(8.0)
                                .py(3.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.accent)
                                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                    if let Some(client) = &s.client {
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
                                .child(text("批准画像").font(style_xs).color(p.canvas)),
                        )
                        .child(
                            el().key("strip-grant-review-btn")
                                .px(8.0)
                                .py(3.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_strong)
                                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                    s.execute_command("agent.review_drawer", None);
                                })
                                .child(text("详情").font(style_xs).color(p.fg_primary)),
                        ),
                ),
        );
    }

    let slash_sugg = slash_command_suggestions(&s.agent_prompt_input.text);
    if !slash_sugg.is_empty() {
        let mut sugg_row = row()
            .key("agent-slash-suggestions")
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(6.0)
            .radius(p.tokens.layout.radius_sm)
            .fill(p.panel)
            .border(1.0, p.border_subtle);
        for (cmd, desc) in slash_sugg {
            let cmd_owned = cmd.to_string();
            sugg_row = sugg_row.child(
                el().key(format!("slash-opt-{cmd}"))
                    .px(8.0)
                    .py(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .border(1.0, p.border_subtle)
                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                        if cmd_owned == "/role" {
                            s.agent_prompt_input = TextEdit::new("/role ");
                            s.agent_prompt_input.focused = true;
                        } else {
                            s.agent_prompt_input = TextEdit::new("");
                            s.try_handle_slash_command(&cmd_owned);
                        }
                    })
                    .child(
                        text(format!("{cmd} {desc}"))
                            .font(style_xs)
                            .color(p.fg_primary),
                    ),
            );
        }
        composer_dock = composer_dock.child(sugg_row);
    } else {
        let at_sugg = at_mention_suggestions(&s.agent_prompt_input.text, s.workspace_tree.as_ref());
        if !at_sugg.is_empty() {
            let mut sugg_row = row()
                .key("agent-at-suggestions")
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(6.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.panel)
                .border(1.0, p.border_subtle);
            for (prefix, rel_path) in at_sugg {
                let pfx = prefix.clone();
                let target = rel_path.clone();
                sugg_row = sugg_row.child(
                    el().key(format!("at-opt-{rel_path}"))
                        .px(8.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            let cur = s.agent_prompt_input.text.clone();
                            let needle = format!("@{pfx}");
                            if let Some(pos) = cur.rfind(&needle) {
                                let mut next = String::with_capacity(cur.len() + target.len() + 2);
                                next.push_str(&cur[..pos]);
                                next.push('@');
                                next.push_str(&target);
                                next.push(' ');
                                next.push_str(&cur[pos + needle.len()..]);
                                s.agent_prompt_input = TextEdit::new(&next);
                                s.agent_prompt_input.focused = true;
                            }
                        })
                        .child(text(format!("@{rel_path}")).font(style_xs).color(p.accent)),
                );
            }
            composer_dock = composer_dock.child(sugg_row);
        }
    }

    let composer_card =
        col()
            .w_full()
            .radius(p.tokens.layout.radius_md)
            .fill(p.panel)
            .border(1.0, p.border_strong)
            .child(
                row()
                    .key("composer-top-controls")
                    .w_full()
                    .px(12.0)
                    .py(7.0)
                    .justify_between()
                    .center_y()
                    .child(
                        row()
                            .gap(10.0)
                            .center_y()
                            .child(
                                el().key("composer-host-pill")
                                    .px(6.0)
                                    .py(2.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        if s.snapshot.is_remote {
                                            s.drawer_open = true;
                                            s.drawer_tab = DrawerTab::Remote;
                                        } else {
                                            s.open_settings(SettingsSection::Server);
                                        }
                                    })
                                    .child(
                                        row()
                                            .gap(5.0)
                                            .center_y()
                                            .child(
                                                el().w(6.0)
                                                    .h(6.0)
                                                    .radius(p.tokens.layout.radius_pill)
                                                    .fill(host_color),
                                            )
                                            .child(
                                                text(host_label).font(style_xs).color(host_color),
                                            ),
                                    ),
                            )
                            .child(
                                text(format!("📁 {ws_name}"))
                                    .font(style_xs)
                                    .color(p.fg_secondary),
                            ),
                    )
                    .child(
                        el().key("composer-lease-pill")
                            .px(7.0)
                            .py(2.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(if lease_writable {
                                p.accent.alpha(0.12)
                            } else {
                                p.advisor.alpha(0.12)
                            })
                            .child(
                                text(if lease_writable {
                                    "● 控制权: 可写"
                                } else {
                                    "● 只读旁观"
                                })
                                .font(style_xs)
                                .color(if lease_writable {
                                    p.accent
                                } else {
                                    p.advisor
                                }),
                            ),
                    ),
            )
            .child(el().w_full().h(1.0).fill(p.border_subtle))
            .child({
                let prompt_hint = if is_execute {
                    "执行模式：输入指令，@ 引用文件，/ 执行快捷动作，Enter 发送…"
                } else {
                    "输入指令，@ 引用文件，/ 执行快捷动作，Enter 发送…"
                };
                el().key("agent-prompt-box").w_full().min_h(52.0).child(
                    text_input(&s.agent_prompt_input, style_base)
                        .key("agent-prompt-input")
                        .w_full()
                        .min_h(52.0)
                        .px(14.0)
                        .py(10.0)
                        .label(prompt_hint)
                        .placeholder(prompt_hint, p.fg_muted)
                        .color(p.fg_primary)
                        .caret_color(p.accent)
                        .on_edit(|s: &mut DesktopState| &mut s.agent_prompt_input)
                        .on_input_key(|s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx| {
                            if matches!(ev.key, Key::Enter) && !ev.mods.shift {
                                s.blur_text_inputs(Some(tx));
                                s.trigger_agent_run();
                                return true;
                            }
                            false
                        }),
                )
            })
            .child(
                row()
                    .key("composer-bottom-controls")
                    .w_full()
                    .px(12.0)
                    .py(8.0)
                    .gap(8.0)
                    .justify_between()
                    .center_y()
                    .child(
                        row()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(6.0)
                            .center_y()
                            .child(
                                el().key("composer-quick-plus")
                                    .px(6.0)
                                    .py(2.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.drawer_open = true;
                                        s.drawer_tab = DrawerTab::Launcher;
                                    })
                                    .child(text("+").font(style_sm).color(p.fg_secondary)),
                            )
                            .child(
                                el().key("agent-mode-toggle-btn")
                                    .px(6.0)
                                    .py(2.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.toggle_exec_mode();
                                    })
                                    .child(
                                        text(if is_execute {
                                            "执行 ▾"
                                        } else {
                                            "顾问 ▾"
                                        })
                                        .font(style_xs)
                                        .color(if is_execute { p.accent } else { p.fg_secondary }),
                                    ),
                            )
                            .child(
                                el().key("agent-role-cycle-btn")
                                    .min_w(0.0)
                                    .px(6.0)
                                    .py(2.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.cycle_agent_role();
                                    })
                                    .child(
                                        text(format!(
                                            "{} · {} ▾",
                                            s.agent_role,
                                            s.active_role_display_model()
                                        ))
                                        .font(style_xs)
                                        .color(p.fg_secondary)
                                        .truncate(),
                                    ),
                            ),
                    )
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(
                                el().key("agent-open-model-settings-btn")
                                    .px(6.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                        s.blur_text_inputs(Some(tx));
                                        s.open_settings(SettingsSection::Providers);
                                    })
                                    .child(
                                        text(match s.agent_egress_mode.as_str() {
                                            "cloud_direct" => "🛡 云端",
                                            "client_proxy" => "🛡 代理",
                                            _ => "🛡 本机",
                                        })
                                        .font(style_xs)
                                        .color(p.safe),
                                    ),
                            )
                            .child(if s.agent_running {
                                el().key("agent-cancel-btn")
                                    .w(28.0)
                                    .h(28.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.danger)
                                    .center()
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.trigger_agent_cancel();
                                    })
                                    .child(text("■").font(style_xs).color(p.canvas))
                            } else {
                                el().key("agent-send-btn")
                                    .w(28.0)
                                    .h(28.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.accent)
                                    .center()
                                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                        s.blur_text_inputs(Some(tx));
                                        s.trigger_agent_run();
                                    })
                                    .child(text("↑").font(style_sm).color(p.canvas))
                            }),
                    ),
            );

    composer_dock = composer_dock.child(composer_card);

    col()
        .key("center-stage")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(p.canvas)
        .child(header)
        .child(timeline)
        .child(composer_dock)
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
    let mut tab_strip = row()
        .key("editor-tab-strip")
        .w_full()
        .h(34.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .fill(p.panel)
        .border(1.0, p.border_subtle);

    if s.mode == AppMode::LiteSingleFile && MACOS_TRAFFIC_LIGHTS_INSET_X > 0.0 {
        tab_strip = tab_strip.child(
            el().key("macos-lite-inset")
                .w(MACOS_TRAFFIC_LIGHTS_INSET_X + 8.0),
        );
    }

    if s.mode == AppMode::FullWorkspace {
        tab_strip = tab_strip.child(
            el().key("toggle-embedded-tree-btn")
                .px(8.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(if s.embedded_tree_open {
                    p.elevated
                } else {
                    p.panel
                })
                .border(1.0, p.border_subtle)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.embedded_tree_open = !s.embedded_tree_open;
                })
                .child(text("📁 目录树").font(style_xs).color(p.fg_secondary)),
        );
    }

    for (idx, tab) in s.tabs.iter().enumerate() {
        let active = idx == s.active_tab;
        let dirty_mark = if tab.doc.is_dirty() { " ●" } else { "" };
        tab_strip = tab_strip.child(
            row()
                .key(format!("tab-{idx}"))
                .px(8.0)
                .py(4.0)
                .gap(6.0)
                .center_y()
                .radius(p.tokens.layout.radius_sm)
                .fill(if active { p.elevated } else { p.panel })
                .border(
                    1.0,
                    if active {
                        p.border_strong
                    } else {
                        p.border_subtle
                    },
                )
                .child(
                    el().key(format!("tab-sel-{idx}"))
                        .label(tab.title.clone())
                        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.active_tab = idx;
                            s.sync_active_tab_to_lsp("open");
                        })
                        .child(
                            text(format!("{}{dirty_mark}", tab.title))
                                .font(style_xs)
                                .color(if active { p.fg_primary } else { p.fg_secondary }),
                        ),
                )
                .child(
                    el().key(format!("tab-close-{idx}"))
                        .label("关闭标签")
                        .px(4.0)
                        .py(1.0)
                        .radius(p.tokens.layout.radius_sm)
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            s.close_tab(idx);
                        })
                        .child(text("×").font(style_xs).color(p.fg_muted)),
                ),
        );
    }

    if let Some(tab) = s.active_tab_ref() {
        tab_strip = tab_strip.child(el().key("tab-spacer").grow(1.0));
        if tab.highlighter.language() == LanguageId::Markdown {
            let toggle_text = if tab.markdown_preview {
                t(s.locale, TextKey::SourceLabel)
            } else {
                t(s.locale, TextKey::PreviewLabel)
            };
            tab_strip = tab_strip.child(
                el().key("md-toggle-btn")
                    .label(t(s.locale, TextKey::ToggleMarkdownView))
                    .px(8.0)
                    .py(3.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .border(1.0, p.border_subtle)
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.execute_command("markdown.toggle_view", Some(tx));
                    })
                    .child(text(toggle_text).font(style_xs).color(p.accent)),
            );
        }
        tab_strip = tab_strip
            .child(
                el().key("find-btn")
                    .label(t(s.locale, TextKey::FindToggle))
                    .px(8.0)
                    .py(3.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .border(1.0, p.border_subtle)
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.execute_command("editor.find", Some(tx));
                    })
                    .child(
                        text(t(s.locale, TextKey::FindToggle))
                            .font(style_xs)
                            .color(p.fg_secondary),
                    ),
            )
            .child(
                el().key("save-btn")
                    .label(t(s.locale, TextKey::SaveFile))
                    .px(10.0)
                    .py(3.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.accent)
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.execute_command("file.save", Some(tx));
                    })
                    .child(
                        text(t(s.locale, TextKey::SaveFile))
                            .font(style_xs)
                            .color(p.canvas),
                    ),
            );
    }

    let mut stage = col()
        .key("center-stage")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(p.canvas)
        .child(tab_strip);

    if let Some(prompt) = &s.conflict_prompt {
        stage = stage.child(build_conflict_banner(s, prompt, p, style_xs));
    }

    if s.find_open {
        stage = stage.child(build_find_bar(s, p, style_xs, style_sm));
    }

    let body = if let Some(tab) = s.active_tab_ref() {
        if tab.markdown_preview {
            build_markdown_preview(tab, p, style_sm, style_sm_med, style_base, code_style)
        } else {
            build_code_viewport(s, tab, p, code_style)
        }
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

fn build_conflict_banner(
    s: &DesktopState,
    prompt: &ConflictPrompt,
    p: &Palette,
    style_xs: TextStyle,
) -> El {
    row()
        .key("conflict-banner")
        .w_full()
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .fill(p.advisor.alpha(0.16))
        .border(1.0, p.advisor)
        .child(
            text(format!(
                "{} {}",
                t(s.locale, TextKey::ConflictBannerTitle),
                prompt.path.display()
            ))
            .font(style_xs)
            .color(p.fg_primary)
            .grow(1.0)
            .truncate(),
        )
        .child(
            el().key("conflict-reload-btn")
                .label(t(s.locale, TextKey::ConflictReload))
                .px(8.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| s.reload_conflict_tab())
                .child(
                    text(t(s.locale, TextKey::ConflictReload))
                        .font(style_xs)
                        .color(p.fg_primary),
                ),
        )
        .child(
            el().key("conflict-overwrite-btn")
                .label(t(s.locale, TextKey::ConflictOverwrite))
                .px(8.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.danger)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| s.save_active(true))
                .child(
                    text(t(s.locale, TextKey::ConflictOverwrite))
                        .font(style_xs)
                        .color(p.canvas),
                ),
        )
        .child(
            el().key("conflict-cancel-btn")
                .label(t(s.locale, TextKey::ConflictCancel))
                .px(8.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| s.conflict_prompt = None)
                .child(
                    text(t(s.locale, TextKey::ConflictCancel))
                        .font(style_xs)
                        .color(p.fg_secondary),
                ),
        )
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
) -> El {
    let rev = tab.doc.revision();
    let theme_kind = p.tokens.kind;
    let md_snapshot = tab.cached_markdown.clone();

    memo("md-preview-memo", (rev, theme_kind as u8), move || {
        let p_local = Palette::from_tokens(ThemeTokens::for_kind(theme_kind));
        let mut doc_col = col()
            .key("markdown-preview-viewport")
            .label("Markdown 预览区")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(28.0)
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
                        .radius(p_local.tokens.layout.radius_sm)
                        .fill(p_local.panel)
                        .border(1.0, p_local.border_subtle)
                        .child(
                            text(lang.clone())
                                .font(style_sm_med)
                                .color(p_local.fg_muted),
                        )
                        .child(
                            text(code.clone())
                                .font(code_style)
                                .color(p_local.fg_primary),
                        ),
                    MarkdownBlock::TaskItem {
                        checked,
                        text: item,
                    } => text(format!("{} {item}", if *checked { "[x]" } else { "[ ]" }))
                        .key(format!("md-task-{idx}"))
                        .font(style_base)
                        .color(if *checked {
                            p_local.safe
                        } else {
                            p_local.fg_primary
                        }),
                    MarkdownBlock::BulletItem(item) => text(format!("• {item}"))
                        .key(format!("md-li-{idx}"))
                        .font(style_base)
                        .color(p_local.fg_primary),
                    MarkdownBlock::Quote(q) => el()
                        .key(format!("md-q-{idx}"))
                        .w_full()
                        .px(12.0)
                        .py(6.0)
                        .fill(p_local.panel)
                        .border(1.0, p_local.border_subtle)
                        .child(text(q.clone()).font(style_base).color(p_local.fg_secondary)),
                    MarkdownBlock::ImageBlocked { alt, url } => {
                        text(format!("[已拦截外网图片: {alt} ({url})]"))
                            .key(format!("md-img-blk-{idx}"))
                            .font(style_sm)
                            .color(p_local.advisor)
                    }
                    MarkdownBlock::LocalImage { alt, path } => {
                        text(format!("[本地图片: {alt} -> {path}]"))
                            .key(format!("md-img-loc-{idx}"))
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
                    MarkdownBlock::Paragraph(txt) => text(txt.clone())
                        .key(format!("md-p-{idx}"))
                        .font(style_base)
                        .color(p_local.fg_primary),
                };
                doc_col = doc_col.child(block_el);
            }
        }
        doc_col
    })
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
            active_tab_idx,
            structure_rev,
            tab.doc.line_version(caret_line),
            scroll_col,
            caret_line,
            tab.cursors.primary(),
            tab.cursors.all().len(),
            editor_has_ime,
            s.preedit.active_events,
            theme_kind as u8,
        ));

    col()
        .key("editor-viewport")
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
    let p = Palette::from_tokens(ThemeTokens::for_kind(theme_kind));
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
        tab_idx,
        structure_rev,
        line_ver,
        scroll_col,
        is_primary_line,
        caret_key,
        cursors.all().len(),
        theme_kind as u8,
    );

    memo(format!("row-memo-{line_idx}"), memo_ver, move || {
        let (visible_text, full_line_bytes) =
            tab.doc
                .line_window_chars(line_idx, scroll_col, VISIBLE_COLS);
        let line_num = format!("{:>5} ", line_idx + 1);
        let doc_line_start = tab.doc.line_start_byte(line_idx);
        let prefix_bytes_before_window = if scroll_col == 0 {
            0
        } else {
            let (full_prefix, _) = tab.doc.line_window_chars(line_idx, 0, scroll_col);
            full_prefix.len()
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

                el().key("caret-line-box")
                    .grow(1.0)
                    .h(line_height)
                    .on_drag(move |s: &mut DesktopState, drag: &mut Drag, tx: &mut Tx| {
                        if drag.phase == Phase::Down {
                            s.blur_text_inputs(Some(tx));
                            s.set_caret_from_row_x(tab_idx, line_idx, drag.x, code_style, Some(tx));
                        }
                    })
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
                let text_el = rich(visible_text, rune_spans)
                    .font(code_style)
                    .color(p.fg_primary)
                    .text_highlight(
                        TextHighlight::caret(caret_byte_in_text, caret_color).caret_width(2.0),
                    );

                el().key("caret-line-box")
                    .grow(1.0)
                    .h(line_height)
                    .on_drag(move |s: &mut DesktopState, drag: &mut Drag, tx: &mut Tx| {
                        if drag.phase == Phase::Down {
                            s.blur_text_inputs(Some(tx));
                            s.set_caret_from_row_x(tab_idx, line_idx, drag.x, code_style, Some(tx));
                        }
                    })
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
                el().key(format!("sec-caret-box-{line_idx}"))
                    .grow(1.0)
                    .h(line_height)
                    .on_drag(move |s: &mut DesktopState, drag: &mut Drag, tx: &mut Tx| {
                        if drag.phase == Phase::Down {
                            s.blur_text_inputs(Some(tx));
                            s.set_caret_from_row_x(tab_idx, line_idx, drag.x, code_style, Some(tx));
                        }
                    })
                    .child(
                        rich(visible_text, rune_spans)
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
                el().key(format!("line-box-{line_idx}"))
                    .grow(1.0)
                    .h(line_height)
                    .on_drag(move |s: &mut DesktopState, drag: &mut Drag, tx: &mut Tx| {
                        if drag.phase == Phase::Down {
                            s.blur_text_inputs(Some(tx));
                            s.set_caret_from_row_x(tab_idx, line_idx, drag.x, code_style, Some(tx));
                        }
                    })
                    .child(
                        rich(visible_text, rune_spans)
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
                p.elevated
            } else {
                p.canvas
            })
            .child(text(line_num).font(code_style).color(p.fg_muted))
            .child(content_el)
    })
}

#[allow(clippy::too_many_arguments)]
fn build_right_drawer(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
) -> El {
    let mut drawer = col()
        .key("right-drawer")
        .w(s.drawer_width)
        .h_full()
        .fill(p.canvas);

    if s.mode == AppMode::FullWorkspace {
        let mut tab_strip = row()
            .key("drawer-tab-strip")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .center_y()
            .gap(4.0);
        for &tab_kind in DrawerTab::ALL {
            let active = s.drawer_tab == tab_kind;
            tab_strip = tab_strip.child(
                el().key(format!("drawer-tab-{}", tab_kind.label()))
                    .label(tab_kind.label())
                    .px(10.0)
                    .py(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(if active { p.canvas } else { p.panel })
                    .border(1.0, if active { p.accent } else { p.border_subtle })
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.drawer_tab = tab_kind;
                        match tab_kind {
                            DrawerTab::Launcher => s.trigger_config_inspect(None),
                            DrawerTab::Files => {}
                            DrawerTab::Review => s.trigger_agent_refresh(),
                            DrawerTab::Git => s.trigger_git_status(),
                            DrawerTab::Terminal => {
                                if !s.pty_attached {
                                    s.trigger_pty_open_or_reattach(s.pty_session_id.unwrap_or(0));
                                }
                            }
                            DrawerTab::Lsp => s.trigger_lsp_query("diagnostics", String::new()),
                            DrawerTab::Search => {}
                            DrawerTab::Remote => {
                                s.trigger_port_forward_list();
                                if let Some(client) = &s.client {
                                    client.request_event_poll(s.snapshot.event_cursor);
                                }
                            }
                            DrawerTab::Transfer => {
                                s.trigger_remote_fs_list(s.remote_cur_dir.clone());
                            }
                        }
                    })
                    .child(text(tab_kind.label()).font(style_xs).color(if active {
                        p.fg_primary
                    } else {
                        p.fg_secondary
                    })),
            );
        }

        let header = col()
            .key("drawer-header")
            .w_full()
            .fill(p.panel)
            .child(
                row()
                    .w_full()
                    .h(p.tokens.layout.topbar_height)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .justify_between()
                    .child(tab_strip)
                    .child(
                        row()
                            .gap(4.0)
                            .center_y()
                            .child(
                                el().key("drawer-plus-btn")
                                    .px(6.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.drawer_tab = DrawerTab::Launcher;
                                    })
                                    .child(text("+").font(style_sm).color(p.fg_secondary)),
                            )
                            .child(
                                el().key("drawer-width-btn")
                                    .px(6.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.toggle_drawer_width();
                                    })
                                    .child(text("↔").font(style_xs).color(p.fg_secondary)),
                            )
                            .child(
                                el().key("drawer-close-btn")
                                    .px(6.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                        s.blur_text_inputs(Some(tx));
                                        s.drawer_open = false;
                                    })
                                    .child(text("×").font(style_sm).color(p.fg_secondary)),
                            ),
                    ),
            )
            .child(el().w_full().h(1.0).fill(p.border_subtle));

        drawer = drawer.child(header);

        let inner = match s.drawer_tab {
            DrawerTab::Launcher => build_drawer_launcher(s, p, style_xs, style_sm_med),
            DrawerTab::Files => build_drawer_files(
                s,
                p,
                style_xs,
                style_sm,
                style_sm_med,
                style_base,
                code_style,
            ),
            DrawerTab::Review => {
                el().w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .px(12.0)
                    .py(12.0)
                    .child(build_drawer_review(
                        s,
                        p,
                        style_xs,
                        style_sm_med,
                        code_style,
                    ))
            }
            DrawerTab::Search => el()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .py(12.0)
                .child(build_drawer_search(s, p, style_xs, style_sm_med)),
            DrawerTab::Git => el()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .py(12.0)
                .child(build_drawer_git(s, p, style_xs, style_sm_med)),
            DrawerTab::Terminal => el()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .py(12.0)
                .child(build_drawer_terminal(s, p, style_xs, style_sm_med)),
            DrawerTab::Lsp => el()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .py(12.0)
                .child(build_drawer_lsp(s, p, style_xs, style_sm_med)),
            DrawerTab::Remote => el()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .py(12.0)
                .child(build_drawer_remote(s, p, style_xs, style_sm_med)),
            DrawerTab::Transfer => el()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .py(12.0)
                .child(build_drawer_transfer(s, p, style_xs, style_sm_med)),
        };
        drawer.child(inner)
    } else {
        drawer = drawer
            .px(12.0)
            .py(12.0)
            .gap(10.0)
            .fill(p.panel)
            .border(1.0, p.border_subtle)
            .child(
                text(t(s.locale, TextKey::DrawerTitleOutline))
                    .font(style_sm_med)
                    .color(p.fg_primary),
            );
        append_outline_and_module_cards(drawer, s, p, style_xs)
    }
}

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
                    .px(indent)
                    .py(3.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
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

fn build_drawer_launcher(
    _s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let cards: &[(DrawerTab, &str, &str, &str, &str)] = &[
        (
            DrawerTab::Files,
            "launcher-files",
            "打开文件与目录树",
            "可折叠目录树 · Filter files · crop::Rope 编辑",
            "⌃⌘P",
        ),
        (
            DrawerTab::Review,
            "launcher-review",
            "Diff 与高危审批",
            "补丁队列 · 触发器警示与 HMAC 审批",
            "⌃⌘R",
        ),
        (
            DrawerTab::Remote,
            "launcher-ssh",
            "SSH 连接与保活终端",
            "单隧道 UDS 0600 · ProxyJump · 断线保活 PTY",
            "⌃⌥T",
        ),
        (
            DrawerTab::Transfer,
            "launcher-sftp",
            "远程文件树传输 (SFTP)",
            "双栏目录树 · 分片续传 · SHA-256 原子校验",
            "⌃⌥F",
        ),
        (
            DrawerTab::Search,
            "launcher-search",
            "全文检索 (ripgrep)",
            "工作区高速全文搜索与跳转",
            "⌃⌘F",
        ),
    ];

    let mut panel = col()
        .key("drawer-launcher")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(20.0)
        .py(22.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for &(tab, key, title, sub, kbd) in cards {
        panel = panel.child(
            el().key(key)
                .w_full()
                .px(14.0)
                .py(12.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.drawer_tab = tab;
                    if tab == DrawerTab::Review {
                        s.trigger_agent_refresh();
                    } else if tab == DrawerTab::Remote {
                        s.trigger_port_forward_list();
                    } else if tab == DrawerTab::Transfer {
                        s.trigger_remote_fs_list(s.remote_cur_dir.clone());
                    }
                })
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            col()
                                .gap(2.0)
                                .child(text(title).font(style_sm_med).color(p.fg_primary))
                                .child(text(sub).font(style_xs).color(p.fg_muted)),
                        )
                        .child(
                            el().px(6.0)
                                .py(2.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.canvas)
                                .border(1.0, p.border_subtle)
                                .child(text(kbd).font(style_xs).color(p.fg_muted)),
                        ),
                ),
        );
    }

    panel.child(
        row()
            .w_full()
            .gap(8.0)
            .py(4.0)
            .child(
                el().key("launcher-git")
                    .grow(1.0)
                    .px(12.0)
                    .py(10.0)
                    .radius(p.tokens.layout.radius_md)
                    .fill(p.panel)
                    .border(1.0, p.border_subtle)
                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                        s.drawer_tab = DrawerTab::Git;
                        s.trigger_git_status();
                    })
                    .child(text("Git 状态与提交").font(style_xs).color(p.fg_secondary)),
            )
            .child(
                el().key("launcher-lsp")
                    .grow(1.0)
                    .px(12.0)
                    .py(10.0)
                    .radius(p.tokens.layout.radius_md)
                    .fill(p.panel)
                    .border(1.0, p.border_subtle)
                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                        s.drawer_tab = DrawerTab::Lsp;
                        s.trigger_lsp_query("diagnostics", String::new());
                    })
                    .child(text("LSP 诊断与符号").font(style_xs).color(p.fg_secondary)),
            )
            .child(
                el().key("launcher-terminal")
                    .grow(1.0)
                    .px(12.0)
                    .py(10.0)
                    .radius(p.tokens.layout.radius_md)
                    .fill(p.panel)
                    .border(1.0, p.border_subtle)
                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                        s.drawer_tab = DrawerTab::Terminal;
                        if !s.pty_attached {
                            s.trigger_pty_open_or_reattach(s.pty_session_id.unwrap_or(0));
                        }
                    })
                    .child(text("持久化终端").font(style_xs).color(p.fg_secondary)),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_drawer_files(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
) -> El {
    let mut split = row()
        .key("drawer-files-split")
        .w_full()
        .grow(1.0)
        .min_h(0.0);

    if s.embedded_tree_open {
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

        if let Some(tree) = &s.workspace_tree {
            for (idx, row_item) in tree.visible_rows().iter().take(250).enumerate() {
                if !filter_q.is_empty()
                    && !row_item.is_dir
                    && !row_item.name.to_ascii_lowercase().contains(&filter_q)
                {
                    continue;
                }
                let indent = (row_item.depth as f32) * 10.0 + 8.0;
                let prefix = if row_item.is_dir {
                    if row_item.expanded { "▾ " } else { "▸ " }
                } else {
                    "  "
                };
                let path = row_item.path.clone();
                let is_dir = row_item.is_dir;
                let is_active = s
                    .active_tab_ref()
                    .is_some_and(|tab| tab.path == row_item.path);
                tree_list = tree_list.child(
                    el().key(format!("tree-row-{idx}"))
                        .label(row_item.name.clone())
                        .w_full()
                        .px(indent)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if is_active {
                            p.accent.alpha(0.14)
                        } else {
                            p.panel
                        })
                        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            if is_dir {
                                if let Some(tree) = &mut s.workspace_tree {
                                    let _ = tree.toggle_dir(&path);
                                }
                            } else {
                                s.open_file(&path);
                            }
                        })
                        .child(
                            text(format!("{prefix}{}", row_item.name))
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

        let tree_pane = col()
            .key("embedded-tree")
            .w(196.0)
            .h_full()
            .fill(p.panel)
            .child(
                el().px(8.0).py(8.0).child(
                    el().w_full()
                        .h(26.0)
                        .px(8.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .child(single_line_field(
                            &s.tree_filter_input,
                            style_xs,
                            "tree-filter-input",
                            "Filter files...",
                            p,
                            |s: &mut DesktopState| &mut s.tree_filter_input,
                        )),
                ),
            )
            .child(el().w_full().h(1.0).fill(p.border_subtle))
            .child(tree_list);

        split = split
            .child(tree_pane)
            .child(el().w(1.0).h_full().fill(p.border_subtle));
    }

    split.child(
        col()
            .grow(1.0)
            .min_w(0.0)
            .h_full()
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

fn render_highlighted_diff(
    key_prefix: &str,
    patch_id: &str,
    unified_diff: &str,
    expanded: bool,
    p: &Palette,
    code_style: TextStyle,
    style_xs: TextStyle,
) -> (El, usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    let all_lines: Vec<&str> = unified_diff.lines().collect();
    for &line in &all_lines {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }

    let limit = if expanded { 160 } else { 16 };
    let mut diff_col = col()
        .key(format!("{key_prefix}-diff-box"))
        .w_full()
        .px(6.0)
        .py(5.0)
        .gap(1.0)
        .radius(p.tokens.layout.radius_sm)
        .fill(p.canvas)
        .border(1.0, p.border_subtle);

    for (l_idx, &line) in all_lines.iter().take(limit).enumerate() {
        let (fg, bg_opt) = if line.starts_with("+++") || line.starts_with("---") {
            (p.fg_muted, None)
        } else if line.starts_with("@@") {
            (p.accent, Some(p.accent.alpha(0.10)))
        } else if line.starts_with('+') {
            (p.safe, Some(p.safe.alpha(0.14)))
        } else if line.starts_with('-') {
            (p.danger, Some(p.danger.alpha(0.14)))
        } else {
            (p.fg_secondary, None)
        };
        let mut line_el = el()
            .key(format!("{key_prefix}-dl-{l_idx}"))
            .w_full()
            .px(4.0)
            .py(1.0);
        if let Some(bg) = bg_opt {
            line_el = line_el.fill(bg);
        }
        line_el = line_el.child(text(line.to_string()).font(code_style).color(fg));
        diff_col = diff_col.child(line_el);
    }

    if all_lines.len() > 16 {
        let pid_toggle = patch_id.to_string();
        let total = all_lines.len();
        diff_col = diff_col.child(
            el().key(format!("{key_prefix}-diff-toggle"))
                .pt(4.0)
                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                    if !s.expanded_review_patches.remove(&pid_toggle) {
                        s.expanded_review_patches.insert(pid_toggle.clone());
                    }
                })
                .child(
                    text(if expanded {
                        "收起 Diff".to_string()
                    } else {
                        format!("展开完整 Diff (共 {total} 行)")
                    })
                    .font(style_xs)
                    .color(p.accent),
                ),
        );
    }

    (diff_col, added, removed)
}

fn build_drawer_review(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
    code_style: TextStyle,
) -> El {
    let mut panel = col()
        .key("drawer-review")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("补丁审批、授权、回滚与审计")
                        .font(style_sm_med)
                        .color(p.fg_primary),
                )
                .child(
                    el().key("review-refresh-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.trigger_agent_refresh();
                        })
                        .child(text("刷新").font(style_xs).color(p.fg_primary)),
                ),
        );

    if let Some(st) = &s.agent_status {
        if st.pending_patches.is_empty() {
            panel = panel.child(text("暂无待审代码补丁").font(style_xs).color(p.fg_muted));
        }
        for (idx, patch) in st.pending_patches.iter().enumerate() {
            let has_trigger = !patch.human_exec_trigger_warning.is_empty();
            let pid = patch.patch_id.clone();
            let pid_rej = patch.patch_id.clone();
            let tok = patch.approval_token.clone();
            let tok_rej = patch.approval_token.clone();
            let is_pending = patch.status == "pending";
            let expanded = s.expanded_review_patches.contains(&patch.patch_id);
            let (diff_el, added, removed) = render_highlighted_diff(
                &format!("patch-{idx}"),
                &patch.patch_id,
                &patch.unified_diff,
                expanded,
                p,
                code_style,
                style_xs,
            );

            let mut card = col()
                .key(format!("review-patch-{idx}"))
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(if has_trigger {
                    p.danger.alpha(0.12)
                } else {
                    p.elevated
                })
                .border(
                    1.0,
                    if has_trigger {
                        p.danger
                    } else {
                        p.border_subtle
                    },
                )
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .gap(6.0)
                        .child(
                            text(format!("{} [{}]", patch.rel_path, patch.status))
                                .font(style_xs)
                                .color(if has_trigger { p.danger } else { p.fg_primary })
                                .truncate(),
                        )
                        .child(
                            row()
                                .gap(4.0)
                                .child(text(format!("+{added}")).font(style_xs).color(p.safe))
                                .child(text(format!("-{removed}")).font(style_xs).color(p.danger)),
                        ),
                );
            if has_trigger {
                card = card.child(
                    text(format!(
                        "高危触发器警示：{}",
                        patch.human_exec_trigger_warning
                    ))
                    .font(style_xs)
                    .color(p.danger),
                );
            }
            card = card.child(diff_el);
            if is_pending {
                card = card.child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .child(
                            el().key(format!("patch-approve-{idx}"))
                                .px(8.0)
                                .py(3.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.safe)
                                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                    let dirty = s.dirty_tab_paths();
                                    if let Some(client) = &s.client {
                                        client.request_agent_patch_decision(
                                            AgentPatchDecisionReq {
                                                workspace_root: s.workspace_root_str(),
                                                patch_id: pid.clone(),
                                                approved: true,
                                                is_trusted_input: true,
                                                approval_token: tok.clone(),
                                                dirty_files: dirty,
                                            },
                                        );
                                    }
                                })
                                .child(text("批准并落地").font(style_xs).color(p.canvas)),
                        )
                        .child(
                            el().key(format!("patch-reject-{idx}"))
                                .px(8.0)
                                .py(3.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.elevated)
                                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                    if let Some(client) = &s.client {
                                        client.request_agent_patch_decision(
                                            AgentPatchDecisionReq {
                                                workspace_root: s.workspace_root_str(),
                                                patch_id: pid_rej.clone(),
                                                approved: false,
                                                is_trusted_input: true,
                                                approval_token: tok_rej.clone(),
                                                dirty_files: Vec::new(),
                                            },
                                        );
                                    }
                                })
                                .child(text("拒绝").font(style_xs).color(p.fg_secondary)),
                        ),
                );
            }
            panel = panel.child(card);
        }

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
                        text(format!("授权申请 [{}]: {}", grant.profile, grant.reason))
                            .font(style_xs)
                            .color(p.fg_primary),
                    )
                    .child(
                        row()
                            .gap(6.0)
                            .child(
                                el().key(format!("grant-approve-{idx}"))
                                    .px(8.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.accent)
                                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                        if let Some(client) = &s.client {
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
                                    .child(text("批准画像").font(style_xs).color(p.canvas)),
                            )
                            .child(
                                el().key(format!("grant-reject-{idx}"))
                                    .px(8.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.elevated)
                                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                        if let Some(client) = &s.client {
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
                                    .child(text("拒绝").font(style_xs).color(p.fg_secondary)),
                            ),
                    ),
            );
        }

        let active_grants: Vec<_> = st.active_grants.iter().filter(|g| !g.revoked).collect();
        if !active_grants.is_empty() {
            panel = panel.child(
                text(format!("生效中授权画像 ({})", active_grants.len()))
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
                                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                    if let Some(client) = &s.client {
                                        client.request_agent_rollback(AgentRollbackReq {
                                            workspace_root: s.workspace_root_str(),
                                            snapshot_id: sid.clone(),
                                            is_trusted_input: true,
                                        });
                                    }
                                })
                                .child(text("回滚").font(style_xs).color(p.advisor)),
                        ),
                );
            }
        }
    }

    let audit_summary = s
        .agent_audit_report
        .as_ref()
        .map_or_else(|| "尚未校验审计链".to_string(), |r| r.summary.clone());
    let audit_ok = s.agent_audit_report.as_ref().is_some_and(|r| r.ok);
    panel = panel.child(
        col()
            .key("review-audit-card")
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(6.0)
            .radius(p.tokens.layout.radius_sm)
            .fill(p.elevated)
            .border(1.0, if audit_ok { p.safe } else { p.border_subtle })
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
                            .px(8.0)
                            .py(3.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.accent)
                            .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                if let Some(client) = &s.client {
                                    client.request_agent_audit_verify(s.workspace_root_str());
                                }
                            })
                            .child(text("校验审计链").font(style_xs).color(p.canvas)),
                    )
                    .child(
                        el().key("audit-export-btn")
                            .px(8.0)
                            .py(3.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.canvas)
                            .border(1.0, p.border_strong)
                            .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                if let Some(client) = &s.client {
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
                            .child(text("水印导出 JSONL").font(style_xs).color(p.fg_primary)),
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

fn build_drawer_search(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let panel = col()
        .key("drawer-search")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(
            text("全局检索 (ripgrep)")
                .font(style_sm_med)
                .color(p.fg_primary),
        )
        .child(
            row()
                .key("search-bar-row")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    el().key("global-search-box")
                        .grow(1.0)
                        .h(26.0)
                        .px(8.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_strong)
                        .child(single_line_field(
                            &s.search_input,
                            style_xs,
                            "global-search-input",
                            "全局搜索框",
                            p,
                            |s: &mut DesktopState| &mut s.search_input,
                        )),
                )
                .child(
                    el().key("global-search-run-btn")
                        .label("搜索")
                        .px(8.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| s.trigger_search())
                        .child(text("搜索").font(style_xs).color(p.canvas)),
                ),
        )
        .child(
            row()
                .key("search-opts-row")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    el().key("search-regex-btn")
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if s.search_regex { p.accent } else { p.elevated })
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.search_regex = !s.search_regex;
                        })
                        .child(text(".* 正则").font(style_xs).color(p.fg_primary)),
                )
                .child(
                    el().key("search-case-btn")
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if s.search_case { p.accent } else { p.elevated })
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.search_case = !s.search_case;
                        })
                        .child(text("Aa 大小写").font(style_xs).color(p.fg_primary)),
                )
                .child(
                    text(format!(
                        "{} 命中{} ({}ms)",
                        s.search_results.len(),
                        if s.search_truncated { "+" } else { "" },
                        s.search_elapsed_ms
                    ))
                    .font(style_xs)
                    .color(p.fg_muted),
                ),
        );

    let mut list = col()
        .key("search-results-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (idx, m) in s.search_results.iter().take(120).enumerate() {
        let file = m.file.clone();
        let line = m.line;
        let col_u16 = m.col_utf16;
        list = list.child(
            el().key(format!("sr-{idx}"))
                .w_full()
                .px(8.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.jump_to_file_location(&file, line, col_u16, Some(tx));
                })
                .child(
                    col()
                        .gap(2.0)
                        .child(
                            text(format!("{}:{}:{}", m.file, m.line + 1, m.col_utf16 + 1))
                                .font(style_xs)
                                .color(p.accent)
                                .truncate(),
                        )
                        .child(
                            text(m.text.clone())
                                .font(style_xs)
                                .color(p.fg_secondary)
                                .truncate(),
                        ),
                ),
        );
    }
    panel.child(list)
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
        )
        .child(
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
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            let msg = s.git_commit_input.text.clone();
                            let action = if s.git_signoff {
                                "commit_signed"
                            } else {
                                "commit"
                            };
                            s.trigger_git_action(action, Vec::new(), msg);
                        })
                        .child(text("提交").font(style_xs).color(p.canvas)),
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
            for h in &f.hunks {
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
                        .key(format!("diff-l-{li}"))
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

fn build_drawer_terminal(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let hdr = match s.pty_session_id {
        Some(sid) => format!(
            "PTY #{sid} · PID {} · {} (OSC52={})",
            s.pty_pid,
            if s.pty_attached {
                "已附着"
            } else {
                "后台保活"
            },
            if s.pty_allow_osc52 {
                "开"
            } else {
                "默认拦截"
            }
        ),
        None => "本地集成终端 (由 harnixd 托管保活)".to_string(),
    };

    col()
        .key("drawer-terminal")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(text(hdr).font(style_sm_med).color(p.fg_primary))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    el().key("pty-open-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            let sid = if s.pty_attached {
                                0
                            } else {
                                s.pty_session_id.unwrap_or(0)
                            };
                            s.trigger_pty_open_or_reattach(sid);
                        })
                        .child(
                            text(if !s.pty_attached && s.pty_session_id.is_some() {
                                "重连会话"
                            } else {
                                "新建终端"
                            })
                            .font(style_xs)
                            .color(p.canvas),
                        ),
                )
                .child(
                    el().key("pty-detach-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            if let Some(client) = &s.client {
                                client.pty_detach();
                            }
                        })
                        .child(text("断开流(保活)").font(style_xs).color(p.fg_primary)),
                )
                .child(
                    el().key("pty-resize-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            if let Some(client) = &s.client {
                                client.pty_resize(120, 36);
                            }
                        })
                        .child(text("120x36").font(style_xs).color(p.fg_secondary)),
                )
                .child(
                    el().key("pty-ctrlc-btn")
                        .px(6.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            if let Some(client) = &s.client {
                                client.pty_send_input(vec![0x03]);
                            }
                        })
                        .child(text("Ctrl+C").font(style_xs).color(p.advisor)),
                )
                .child(
                    el().key("pty-clear-btn")
                        .px(6.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| s.pty_output.clear())
                        .child(text("清屏").font(style_xs).color(p.fg_secondary)),
                )
                .child(
                    el().key("pty-kill-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.danger)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            if let Some(sid) = s.pty_session_id.take()
                                && let Some(client) = &s.client
                            {
                                client.pty_kill(sid);
                                s.pty_attached = false;
                            }
                        })
                        .child(text("关闭").font(style_xs).color(p.canvas)),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    el().key("pty-cmd-box")
                        .grow(1.0)
                        .h(26.0)
                        .px(8.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_strong)
                        .child(single_line_field(
                            &s.pty_cmd_input,
                            style_xs,
                            "pty-cmd-input",
                            "终端命令输入框",
                            p,
                            |s: &mut DesktopState| &mut s.pty_cmd_input,
                        )),
                )
                .child(
                    el().key("pty-send-btn")
                        .px(8.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| s.trigger_pty_send_line())
                        .child(text("执行").font(style_xs).color(p.canvas)),
                ),
        )
        .child(
            col()
                .key("pty-output-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(8.0)
                .py(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(
                    text(if s.pty_output.is_empty() {
                        format!(
                            "活跃会话数: {} (点击新建或重连启动 shell)",
                            s.pty_sessions.len()
                        )
                    } else {
                        sanitize_pty_display(&s.pty_output)
                    })
                    .font(style_xs)
                    .color(p.fg_primary),
                ),
        )
}

/// 清洗 PTY 输出中的 ANSI CSI/OSC 控制转义并模拟 `\r` 覆盖，保证终端视图可读。
pub fn sanitize_pty_display(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                i += 2;
                while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            } else if i + 1 < bytes.len() && matches!(bytes[i + 1], b'(' | b')' | b'*' | b'+') {
                i += 3.min(bytes.len() - i);
                continue;
            } else {
                i += 2.min(bytes.len() - i);
                continue;
            }
        }
        if b == b'\r' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 1;
                continue;
            }
            if let Some(last_nl) = out.rfind('\n') {
                out.truncate(last_nl + 1);
            } else {
                out.clear();
            }
            i += 1;
            continue;
        }
        if b == 0x08 {
            out.pop();
            i += 1;
            continue;
        }
        if let Some(ch) = raw.get(i..).and_then(|s| s.chars().next()) {
            if ch == '\n' || ch == '\t' || !ch.is_control() {
                out.push(ch);
            }
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }
    out
}

fn build_drawer_lsp(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let status_line = s.lsp_status.as_ref().map_or_else(
        || "LSP：按工作区隔离托管 Rust/Go".to_string(),
        |st| {
            format!(
                "LSP {} · PID {} · trusted={} · buildScripts={} · 重启{}次 ({}ms)",
                st.language,
                st.pid,
                st.trusted,
                st.build_scripts_enabled,
                st.restarted_count,
                s.lsp_last_ms
            )
        },
    );

    let mut panel = col()
        .key("drawer-lsp")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(text(status_line).font(style_sm_med).color(p.fg_primary))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    el().key("lsp-def-btn")
                        .px(6.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.trigger_lsp_query("definition", String::new());
                        })
                        .child(text("定义 F12").font(style_xs).color(p.canvas)),
                )
                .child(
                    el().key("lsp-hover-btn")
                        .px(6.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.trigger_lsp_query("hover", String::new());
                        })
                        .child(text("悬停").font(style_xs).color(p.fg_primary)),
                )
                .child(
                    el().key("lsp-sym-btn")
                        .px(6.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            let q = s.search_input.text.clone();
                            s.trigger_lsp_query("workspace_symbol", q);
                        })
                        .child(text("工作区符号").font(style_xs).color(p.fg_primary)),
                ),
        );

    if !s.lsp_hover.is_empty() {
        panel = panel.child(
            col()
                .key("lsp-hover-box")
                .w_full()
                .px(8.0)
                .py(6.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .child(
                    text(s.lsp_hover.clone())
                        .font(style_xs)
                        .color(p.fg_secondary),
                ),
        );
    }

    let mut list = col()
        .key("lsp-diag-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (idx, d) in s.lsp_diagnostics.iter().take(60).enumerate() {
        let file = d.file_path.clone();
        let line = d.line;
        let col_u16 = d.col_utf16;
        list = list.child(
            el().key(format!("diag-{idx}"))
                .w_full()
                .px(8.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.jump_to_file_location(&file, line, col_u16, Some(tx));
                })
                .child(
                    text(format!(
                        "[{}] {}:{} - {}",
                        d.severity,
                        d.line + 1,
                        d.col_utf16 + 1,
                        d.message
                    ))
                    .font(style_xs)
                    .color(if d.severity == "error" {
                        p.danger
                    } else {
                        p.advisor
                    })
                    .truncate(),
                ),
        );
    }
    for (idx, sym) in s.lsp_symbols.iter().take(40).enumerate() {
        if let Some(loc) = &sym.location {
            let file = loc.file_path.clone();
            let line = loc.line;
            let col_u16 = loc.col_utf16;
            list = list.child(
                el().key(format!("sym-{idx}"))
                    .w_full()
                    .px(8.0)
                    .py(3.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.jump_to_file_location(&file, line, col_u16, Some(tx));
                    })
                    .child(
                        text(format!("{} · {}:{}", sym.name, loc.file_path, loc.line + 1))
                            .font(style_xs)
                            .color(p.accent)
                            .truncate(),
                    ),
            );
        }
    }
    panel.child(list)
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
            el().key("remote-host-box")
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .child(single_line_field(
                    &s.remote_host_input,
                    style_xs,
                    "remote-host-input",
                    "SSH 主机 / ~/.ssh/config 别名 (如 gpu-dev-01)",
                    p,
                    |s: &mut DesktopState| &mut s.remote_host_input,
                )),
        )
        .child(
            el().key("remote-ws-box")
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .child(single_line_field(
                    &s.remote_ws_input,
                    style_xs,
                    "remote-ws-input",
                    "远端工作区路径 (默认 .)",
                    p,
                    |s: &mut DesktopState| &mut s.remote_ws_input,
                )),
        )
        .child(
            el().key("remote-cfg-box")
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .child(single_line_field(
                    &s.remote_ssh_cfg_input,
                    style_xs,
                    "remote-ssh-cfg-input",
                    "可选 ssh_config 路径",
                    p,
                    |s: &mut DesktopState| &mut s.remote_ssh_cfg_input,
                )),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    el().key("remote-connect-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.trigger_remote_connect();
                        })
                        .child(text("SSH 连接").font(style_xs).color(p.canvas)),
                )
                .child(
                    el().key("remote-reconnect-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            if let Some(client) = &s.client {
                                client.reconnect();
                            }
                        })
                        .child(text("重连").font(style_xs).color(p.fg_primary)),
                )
                .child(
                    el().key("remote-local-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            if let Some(client) = &s.client {
                                client.switch_local();
                            }
                        })
                        .child(text("切回本机").font(style_xs).color(p.fg_primary)),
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
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.trigger_port_forward_add();
                        })
                        .child(text("添加").font(style_xs).color(p.canvas)),
                ),
        );

    let mut list = col()
        .key("remote-pf-and-events")
        .w_full()
        .grow(1.0)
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
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.panel)
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            if let Some(client) = &s.client {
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

fn build_drawer_transfer(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let mode_badge = if s.remote_sftp_mode {
        t(s.locale, TextKey::SftpStandaloneBadge)
    } else {
        "harnixd 统一分片传输流 (64KB 分片 / 断点续传 / SHA-256)"
    };

    let body = col()
        .key("drawer-transfer")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(
            text(t(s.locale, TextKey::TransferPanelTitle))
                .font(style_sm_med)
                .color(p.fg_primary),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text(mode_badge)
                        .font(style_xs)
                        .color(if s.remote_sftp_mode {
                            p.advisor
                        } else {
                            p.safe
                        })
                        .truncate(),
                )
                .child(
                    el().key("xfer-mode-toggle")
                        .px(6.0)
                        .py(2.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.remote_sftp_mode = !s.remote_sftp_mode;
                        })
                        .child(text("切换 SFTP/Mux").font(style_xs).color(p.fg_primary)),
                ),
        )
        .child(
            el().key("xfer-local-box")
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .child(single_line_field(
                    &s.transfer_local_input,
                    style_xs,
                    "xfer-local-input",
                    "本地文件路径 (上传源 / 下载落盘位置)",
                    p,
                    |s: &mut DesktopState| &mut s.transfer_local_input,
                )),
        )
        .child(
            el().key("xfer-remote-box")
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .child(single_line_field(
                    &s.transfer_remote_input,
                    style_xs,
                    "xfer-remote-input",
                    "远端相对路径 (或目录)",
                    p,
                    |s: &mut DesktopState| &mut s.transfer_remote_input,
                )),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    el().key("xfer-list-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            let dir = s.transfer_remote_input.text.trim().to_string();
                            s.trigger_remote_fs_list(dir);
                        })
                        .child(text("刷新目录").font(style_xs).color(p.fg_primary)),
                )
                .child(
                    el().key("xfer-up-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            let local = PathBuf::from(s.transfer_local_input.text.trim());
                            let rel = s.transfer_remote_input.text.trim().to_string();
                            if let Some(client) = &s.client {
                                if s.remote_sftp_mode {
                                    client.request_sftp_upload(s.remote_target(), local, rel);
                                } else {
                                    client.request_transfer_upload(
                                        local,
                                        s.workspace_root_str(),
                                        rel,
                                    );
                                }
                            }
                        })
                        .child(text("上传").font(style_xs).color(p.canvas)),
                )
                .child(
                    el().key("xfer-dl-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            let local = PathBuf::from(s.transfer_local_input.text.trim());
                            let rel = s.transfer_remote_input.text.trim().to_string();
                            if let Some(client) = &s.client {
                                if s.remote_sftp_mode {
                                    client.request_sftp_download(s.remote_target(), rel, local);
                                } else {
                                    client.request_transfer_download(
                                        s.workspace_root_str(),
                                        rel,
                                        local,
                                    );
                                }
                            }
                        })
                        .child(text("下载").font(style_xs).color(p.fg_primary)),
                ),
        );

    let mut list = col()
        .key("xfer-entries-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(3.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for (idx, ent) in s.remote_entries.iter().take(120).enumerate() {
        let rel = ent.rel_path.clone();
        let is_dir = ent.is_dir;
        list = list.child(
            el().key(format!("xfer-ent-{idx}"))
                .w_full()
                .px(8.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                    if is_dir {
                        s.transfer_remote_input = TextEdit::new(&rel);
                        s.trigger_remote_fs_list(rel.clone());
                    } else {
                        s.transfer_remote_input = TextEdit::new(&rel);
                        if !s.remote_sftp_mode
                            && let Some(client) = &s.client
                        {
                            client.request_fs_read(FsReadReq {
                                workspace_root: s.workspace_root_str(),
                                rel_path: rel.clone(),
                                max_bytes: 0,
                            });
                        }
                    }
                })
                .child(
                    text(if ent.is_dir {
                        format!("▸ {}/", ent.name)
                    } else {
                        format!("  {} ({} B)", ent.name, ent.size_bytes)
                    })
                    .font(style_xs)
                    .color(if ent.is_dir { p.accent } else { p.fg_primary })
                    .truncate(),
                ),
        );
    }

    for (idx, item) in s.transfer_history.iter().rev().take(8).enumerate() {
        list = list.child(
            text(item.clone())
                .key(format!("xfer-log-{idx}"))
                .font(style_xs)
                .color(p.safe)
                .truncate(),
        );
    }

    body.child(list)
}

fn build_statusbar(s: &DesktopState, p: &Palette, style_xs: TextStyle) -> El {
    let status_dot = if s.mode == AppMode::LiteSingleFile || s.snapshot.connected {
        p.safe
    } else if s.snapshot.connecting || s.snapshot.reconnecting {
        p.advisor
    } else {
        p.danger
    };

    let cursor_summary = if let Some(tab) = s.active_tab_ref() {
        let pos = tab.caret_pos();
        let hl_flag = if tab.highlighter.is_degraded() {
            format!(" | {}", t(s.locale, TextKey::HighlightDegraded))
        } else {
            String::new()
        };
        let multi = if tab.cursors.all().len() > 1 {
            format!(" ({} cursors)", tab.cursors.all().len())
        } else {
            String::new()
        };
        format!(
            "Ln {}, Col {}{multi}{hl_flag}",
            pos.line + 1,
            pos.column_utf16 + 1
        )
    } else {
        "-".to_string()
    };

    let right_note = if !s.status_notice.is_empty() {
        s.status_notice.clone()
    } else {
        format!(
            "{} | {} | {}",
            cursor_summary,
            s.theme_kind.label(),
            if s.snapshot.connected {
                t(s.locale, TextKey::ControlWritable)
            } else {
                t(s.locale, TextKey::ControlStandby)
            }
        )
    };

    let mut left_row = row().key("statusbar-left").gap(8.0).center_y().child(
        el().key("status-conn-pill")
            .px(6.0)
            .py(1.0)
            .radius(p.tokens.layout.radius_sm)
            .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                if s.mode == AppMode::FullWorkspace {
                    s.drawer_open = true;
                    s.drawer_tab = DrawerTab::Remote;
                }
            })
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        el().key("status-dot")
                            .w(7.0)
                            .h(7.0)
                            .radius(p.tokens.layout.radius_pill)
                            .fill(status_dot),
                    )
                    .child(
                        text(format!(
                            "{} · {}",
                            s.snapshot.status_label, s.snapshot.endpoint_label
                        ))
                        .font(style_xs)
                        .color(p.fg_secondary),
                    ),
            ),
    );

    if let Some(st) = &s.git_status
        && st.is_repo
    {
        left_row = left_row.child(
            el().key("status-git-branch")
                .px(6.0)
                .py(1.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.drawer_open = true;
                    s.drawer_tab = DrawerTab::Git;
                    s.trigger_git_status();
                })
                .child(
                    text(format!("git:{}", st.branch))
                        .font(style_xs)
                        .color(p.fg_primary),
                ),
        );
    }
    if s.mode == AppMode::FullWorkspace {
        let err_cnt = s
            .lsp_diagnostics
            .iter()
            .filter(|d| d.severity == "error")
            .count();
        let warn_cnt = s
            .lsp_diagnostics
            .iter()
            .filter(|d| d.severity == "warning")
            .count();
        left_row = left_row.child(
            el().key("status-lsp-diags")
                .px(6.0)
                .py(1.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.drawer_open = true;
                    s.drawer_tab = DrawerTab::Lsp;
                })
                .child(
                    text(format!("E:{err_cnt} W:{warn_cnt}"))
                        .font(style_xs)
                        .color(if err_cnt > 0 {
                            p.danger
                        } else {
                            p.fg_secondary
                        }),
                ),
        );
    }

    row()
        .key("statusbar")
        .w_full()
        .h(p.tokens.layout.statusbar_height)
        .px(12.0)
        .justify_between()
        .center_y()
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .child(left_row)
        .child(text(right_note).font(style_xs).color(p.fg_muted))
}

fn build_command_palette(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
) -> El {
    let query = &s.palette_input.text;
    let matches = s.commands.search(query, s.locale);

    let mut list_col = col().key("palette-results").w_full().gap(4.0);
    for (idx, cmd) in matches.into_iter().take(10).enumerate() {
        let cmd_id = cmd.id;
        let title = t(s.locale, cmd.title_key).to_string();
        let hint = cmd.shortcut_hint;
        list_col = list_col.child(
            el().key(format!("palette-cmd-{idx}"))
                .label(title.clone())
                .w_full()
                .px(10.0)
                .py(6.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.command_palette_open = false;
                    s.blur_text_inputs(Some(tx));
                    s.execute_command(cmd_id, Some(tx));
                })
                .child(
                    row()
                        .key(format!("palette-row-{idx}"))
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(text(title).font(style_sm).color(p.fg_primary))
                        .child(text(hint).font(style_xs).color(p.fg_muted)),
                ),
        );
    }

    el().key("command-palette-backdrop")
        .w_full()
        .h_full()
        .absolute(0.0, 0.0)
        .px(240.0)
        .py(80.0)
        .fill(p.canvas.alpha(0.55))
        .child(
            col()
                .key("command-palette-modal")
                .w_full()
                .px(14.0)
                .py(14.0)
                .gap(10.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.overlay)
                .border(1.0, p.border_strong)
                .child(
                    el().key("palette-input-box")
                        .w_full()
                        .h(32.0)
                        .px(10.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.accent)
                        .child(single_line_field(
                            &s.palette_input,
                            style_sm,
                            "palette-input",
                            t(s.locale, TextKey::CommandPalettePlaceholder),
                            p,
                            |s: &mut DesktopState| &mut s.palette_input,
                        )),
                )
                .child(list_col),
        )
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
        Key::Function(12) => KeyCode::F12,
        _ => return None,
    };
    Some(KeyChord { mods, key })
}

fn on_key(s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(ev.key, Key::Escape) && (s.command_palette_open || s.find_open) {
        s.command_palette_open = false;
        s.find_open = false;
        s.blur_text_inputs(Some(tx));
        return true;
    }

    if let Some(chord) = key_to_chord(ev)
        && let Some(cmd_id) = s.keymap.lookup(&chord)
    {
        s.execute_command(cmd_id, Some(tx));
        return true;
    }

    if s.text_inputs_focused() {
        if matches!(ev.key, Key::Enter) {
            if s.command_palette_open && s.palette_input.focused {
                let first_id = s
                    .commands
                    .search(&s.palette_input.text, s.locale)
                    .first()
                    .map(|c| c.id);
                if let Some(cmd_id) = first_id {
                    s.command_palette_open = false;
                    s.blur_text_inputs(Some(tx));
                    s.execute_command(cmd_id, Some(tx));
                    return true;
                }
            } else if s.find_input.focused {
                s.find_next_in_active(Some(tx));
                return true;
            } else if s.search_input.focused {
                s.trigger_search();
                return true;
            } else if s.pty_cmd_input.focused {
                s.trigger_pty_send_line();
                return true;
            } else if s.agent_prompt_input.focused {
                s.trigger_agent_run();
                return true;
            } else if s.session_search_input.focused {
                s.trigger_session_search();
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

    if matches!(ev.key, Key::Escape) && s.preedit.is_active() {
        s.preedit.clear();
        return true;
    }

    let lh = ThemeTokens::for_kind(s.theme_kind)
        .typography
        .code_line_height;
    let edited = {
        let Some(tab) = s.active_tab_mut() else {
            return false;
        };
        if tab.markdown_preview {
            return false;
        }

        match &ev.key {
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
                let next = tab.doc.prev_char_boundary(tab.cursors.primary());
                tab.cursors.set_single(next);
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::Right => {
                let next = tab.doc.next_char_boundary(tab.cursors.primary());
                tab.cursors.set_single(next);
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
                    tab.cursors.set_single(byte);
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
                    tab.cursors.set_single(byte);
                    tab.ensure_caret_visible(lh, Some(tx));
                }
                return true;
            }
            Key::Home => {
                let line = tab.caret_pos().line as usize;
                tab.cursors.set_single(tab.doc.line_start_byte(line));
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::End => {
                let line = tab.caret_pos().line as usize;
                tab.cursors.set_single(tab.doc.line_content_end_byte(line));
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::PageDown => {
                let pos = tab.caret_pos();
                let target_line =
                    (pos.line as usize + 30).min(tab.doc.line_count().saturating_sub(1));
                tab.cursors.set_single(tab.doc.line_start_byte(target_line));
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::PageUp => {
                let pos = tab.caret_pos();
                let target_line = (pos.line as usize).saturating_sub(30);
                tab.cursors.set_single(tab.doc.line_start_byte(target_line));
                tab.ensure_caret_visible(lh, Some(tx));
                return true;
            }
            Key::Escape if tab.cursors.all().len() > 1 => {
                tab.cursors.collapse_to_primary();
                return true;
            }
            _ => return false,
        }
    };
    if edited {
        s.sync_active_tab_to_lsp("change");
        return true;
    }
    false
}

fn on_ime(s: &mut DesktopState, ime: &Ime, tx: &mut Tx) -> bool {
    if s.text_inputs_focused() {
        return false;
    }
    let lh = ThemeTokens::for_kind(s.theme_kind)
        .typography
        .code_line_height;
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
            s.preedit.commit_count += 1;
            s.preedit.active_events += 1;
            true
        }
        HarnixImeEvent::Select(range) => {
            if let Some(tab) = s.active_tab_mut() {
                let off = tab.doc.clamp_char_boundary(range.end);
                tab.cursors.set_single(off);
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

fn arm_startup_probe(tx: &mut Tx, attempt: u32) {
    tx.after_presented::<DesktopState>(move |app, outcome, tx| {
        tx.live_only();
        let presented = matches!(outcome, PresentedOutcome::Presented(_));
        let ready = if app.mode == AppMode::LiteSingleFile {
            presented
        } else {
            presented && !app.snapshot.connecting
        };
        if ready || attempt >= 8 {
            let ms = app.proc_start.elapsed().as_secs_f64() * 1000.0;
            println!(
                "STARTUP_MS={ms:.2} MODE={:?} ATTEMPT={attempt} CONNECTED={} PID={} RTT_MS={:.2} OUTCOME={outcome:?}",
                app.mode,
                app.snapshot.connected,
                app.snapshot.server_pid.unwrap_or(0),
                app.snapshot.last_ping_rtt_ms.unwrap_or(-1.0),
            );
            let exit_ok = if app.mode == AppMode::LiteSingleFile {
                presented
            } else {
                presented && app.snapshot.connected
            };
            app.startup_exit_code.set(if exit_ok { 0 } else { 1 });
            tx.quit();
            return;
        }
        if app.mode != AppMode::LiteSingleFile && app.snapshot.connecting {
            tx.wake_after(Duration::from_millis(15));
        } else {
            tx.wake_after(Duration::ZERO);
        }
        arm_startup_probe(tx, attempt + 1);
    });
}

fn poll_desktop(s: &mut DesktopState, _t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(tab) = s.active_tab_mut()
        && tab.doc.pump_stream()
    {
        tab.sync_derived();
        changed = true;
    }

    if let Some(client) = &s.client {
        if let Some(latest) = client.drain_latest() {
            s.snapshot = latest;
            s.pending_ping = false;
            changed = true;
        }
        let events = client.drain_events();
        if !events.is_empty() {
            for ev in events {
                s.handle_client_event(ev);
            }
            changed = true;
        }
    }

    if s.mode == AppMode::FullWorkspace && s.snapshot.connected && !s.initial_sync_sent {
        s.initial_sync_sent = true;
        s.trigger_config_inspect(None);
        s.trigger_git_status();
        s.sync_active_tab_to_lsp("open");
        if let Some(client) = &s.client {
            client.request_agent_subscribe(s.workspace_root_str());
        }
        s.trigger_agent_provider_config(false);
        s.trigger_agent_refresh();
    }

    if s.measure_startup && !s.startup_armed {
        s.startup_armed = true;
        tx.live_only();
        arm_startup_probe(tx, 1);
    }

    if s.snapshot.connecting || s.pending_ping || s.pty_attached || s.agent_running {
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

/// macOS 无边框融合标题栏左上角红黄绿系统按钮的安全留白（其它平台无需留白）。
const MACOS_TRAFFIC_LIGHTS_INSET_X: f32 = if cfg!(target_os = "macos") { 68.0 } else { 0.0 };
const MACOS_TRAFFIC_LIGHTS_INSET_Y: f32 = if cfg!(target_os = "macos") { 26.0 } else { 0.0 };

/// 启动桌面窗口主循环。
pub fn run_window(state: DesktopState) {
    let _ = rune::set_app_icon(APP_ICON_PNG);
    let exit_code = Rc::clone(&state.startup_exit_code);
    let spec = AppSpec {
        poll: Some(poll_desktop),
        on_key: Some(on_key),
        ..AppSpec::without_init("Harnix", (1280.0, 800.0), view_desktop)
    };
    App::new(spec)
        .with_state(state)
        .args(Vec::new())
        .on_ime(on_ime)
        .run();
    if exit_code.get() != 0 {
        std::process::exit(exit_code.get());
    }
}

fn slash_command_suggestions(input: &str) -> Vec<(&'static str, &'static str)> {
    const COMMANDS: &[(&str, &str)] = &[
        ("/clear", "新建空白会话"),
        ("/new", "新建空白会话"),
        ("/compact", "压缩早先对话"),
        ("/mode", "切换顾问/执行模式"),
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
    COMMANDS
        .iter()
        .copied()
        .filter(|(cmd, _)| cmd.starts_with(&q))
        .take(6)
        .collect()
}

fn at_mention_suggestions(input: &str, tree: Option<&WorkspaceTree>) -> Vec<(String, String)> {
    let Some(tree) = tree else {
        return Vec::new();
    };
    let last_token = input.split_whitespace().last().unwrap_or("");
    let Some(prefix_raw) = last_token.strip_prefix('@') else {
        return Vec::new();
    };
    // 跳过邮箱等已带非引用语境或空树
    if prefix_raw.contains(':') {
        return Vec::new();
    }
    let needle = prefix_raw.to_ascii_lowercase();
    let root = tree.root();
    let mut out = Vec::new();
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
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn app_icon_png_is_valid_and_accepted_by_rune() {
        assert!(APP_ICON_PNG.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(APP_ICON_PNG.len() > 24);
        assert_eq!(&APP_ICON_PNG[12..16], b"IHDR");
        let width = u32::from_be_bytes([
            APP_ICON_PNG[16],
            APP_ICON_PNG[17],
            APP_ICON_PNG[18],
            APP_ICON_PNG[19],
        ]);
        let height = u32::from_be_bytes([
            APP_ICON_PNG[20],
            APP_ICON_PNG[21],
            APP_ICON_PNG[22],
            APP_ICON_PNG[23],
        ]);
        assert_eq!((width, height), (512, 512));
        assert!(rune::set_app_icon(APP_ICON_PNG).is_ok());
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
            assert!(rt.state.drawer_open);
            rt.frame(1.0 / 60.0);
        }

        // 测试 M2.5 dogfood 修复项：DCO -s 默认开启、Tab/Shift+Tab/自动缩进/End、ANSI 清洗与 Cmd+W 关标签
        assert!(rt.state.git_signoff);
        assert_eq!(
            sanitize_pty_display("\x1b[32mCompiling\x1b(B\x1b[m foo\rDONE  "),
            "DONE  "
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
            }],
            pending_grants: Vec::new(),
            active_grants: Vec::new(),
            snapshots: Vec::new(),
            audit_head_seq: 3,
            audit_head_hash: "0000".to_string(),
            audit_ok: true,
        });
        rt.state.execute_command("agent.review_drawer", None);
        assert_eq!(rt.state.drawer_tab, DrawerTab::Review);
        rt.frame(1.0 / 60.0);

        // 测试严格对齐 ui-prototype.html 的工作台抽屉（快捷入口 / 文件+目录树）及全窗双栏设置页全分类渲染
        rt.state.drawer_tab = DrawerTab::Launcher;
        rt.frame(1.0 / 60.0);
        rt.state.drawer_tab = DrawerTab::Files;
        assert!(rt.state.embedded_tree_open);
        rt.frame(1.0 / 60.0);
        rt.state.embedded_tree_open = false;
        rt.frame(1.0 / 60.0);
        rt.state.toggle_drawer_width();
        rt.frame(1.0 / 60.0);

        rt.state.toggle_exec_mode();
        assert_eq!(rt.state.agent_exec_mode, "execute");
        rt.state.select_cloud_preset("anthropic");
        assert_eq!(rt.state.agent_provider, "anthropic");
        assert_eq!(rt.state.agent_egress_mode, "cloud_direct");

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
        });
        rt.state
            .toggle_tool_card(rt.state.agent_timeline.len() - 1, 0);
        rt.frame(1.0 / 60.0);

        // 验证 M4b-2b `/` 斜杠命令调度（含 `/compact`）与 `@` 工作区文件补全候选
        let slash_hits = slash_command_suggestions("/mo");
        assert_eq!(slash_hits, vec![("/mode", "切换顾问/执行模式")]);
        let compact_hits = slash_command_suggestions("/com");
        assert_eq!(compact_hits, vec![("/compact", "压缩早先对话")]);
        assert!(rt.state.try_handle_slash_command("/compact 保留报错"));
        assert!(rt.state.try_handle_slash_command("/mode execute"));
        assert_eq!(rt.state.agent_exec_mode, "execute");
        assert!(rt.state.try_handle_slash_command("/role reviewer"));
        assert_eq!(rt.state.agent_role, "reviewer");
        assert!(rt.state.try_handle_slash_command("/diff"));
        assert_eq!(rt.state.drawer_tab, DrawerTab::Review);
        assert!(rt.state.try_handle_slash_command("/help"));
        assert!(
            rt.state
                .agent_timeline
                .last()
                .is_some_and(|e| e.body.contains("/compact"))
        );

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
        rt.state.agent_provider = "deepseek".to_string();
        rt.state.agent_model = "deepseek-chat".to_string();
        rt.state.agent_global_default_provider = "deepseek".to_string();
        rt.state.agent_global_default_model = "deepseek-chat".to_string();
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
                warnings: vec!["提示（FR-F26）：测试告警渲染".to_string()],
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
            let at_hits = at_mention_suggestions("请检查 @alp", Some(&tree));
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

        // 3. 通过界面按钮打开设置页面（Providers），测试各设置输入框均可鼠标点击聚焦与输入
        let open_btn = rect_of(&rt, "agent-open-model-settings-btn");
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

        click_and_type(&mut rt, "settings-base-url-box", "/v1");
        assert!(rt.state.agent_base_url_input.focused);
        assert!(rt.state.agent_base_url_input.text.contains("/v1"));

        click_and_type(&mut rt, "settings-api-key-box", "sk-123");
        assert!(rt.state.agent_api_key_input.focused);
        assert_eq!(rt.state.agent_api_key_input.text, "sk-123");

        let models_nav = rect_of(&rt, "settings-nav-模型与出境");
        rt.pointer_down(
            models_nav[0] + models_nav[2] * 0.5,
            models_nav[1] + models_nav[3] * 0.5,
        );
        rt.pointer_up(
            models_nav[0] + models_nav[2] * 0.5,
            models_nav[1] + models_nav[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);

        click_and_type(&mut rt, "settings-model-box", "-pro");
        assert!(rt.state.agent_model_input.focused);
        assert!(rt.state.agent_model_input.text.contains("-pro"));

        click_and_type(&mut rt, "settings-search-box", "D60");
        assert!(rt.state.settings_search_input.focused);
        assert_eq!(rt.state.settings_search_input.text, "D60");
    }
}
