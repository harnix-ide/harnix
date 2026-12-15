//! M1 原生编辑器与轻量/完整工作台界面（基于 `rune` + `harnix-theme` + `harnix-editor` + `harnix-workspace`）。

use std::cell::Cell;
use std::collections::HashSet;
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
    AgentPatchDecisionReq, AgentProvenanceReq, AgentProvenanceSummary, AgentProviderConfigReq,
    AgentProviderPresetProto, AgentRollbackReq, AgentSessionSummaryProto, AgentSessionTurnReq,
    AgentStatusResp, ConfigInspectReq, ConfigInspectResp, FsEntry, FsListReq, FsReadReq,
    FsWriteReq, GitActionReq, GitCommitSummary, GitDiffResp, GitStatusResp, LspDiagnostic,
    LspDocSyncReq, LspEnsureResp, LspQueryReq, LspSymbol, PortForwardReq, PortForwardSpec,
    PtyOpenReq, PtySessionInfo, SearchMatch, SearchReq, SessionEvent,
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
/// 主视口工作模式：M4a 起完整工作台支持在 Agent 顾问与代码编辑器间切换。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CenterMode {
    #[default]
    Agent,
    Editor,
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
}

/// 左侧边栏视图切换。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LeftRailTab {
    #[default]
    Sessions,
    Files,
}

/// 右侧工作抽屉的功能标签页（M2 完整工作台扩展 + M4a 审批与审计）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawerTab {
    #[default]
    Overview,
    Review,
    Search,
    Git,
    Terminal,
    Lsp,
    Remote,
    Transfer,
}

impl DrawerTab {
    const ALL: &'static [Self] = &[
        Self::Overview,
        Self::Review,
        Self::Search,
        Self::Git,
        Self::Terminal,
        Self::Lsp,
        Self::Remote,
        Self::Transfer,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Overview => "概览",
            Self::Review => "审批",
            Self::Search => "搜索",
            Self::Git => "Git",
            Self::Terminal => "终端",
            Self::Lsp => "LSP",
            Self::Remote => "SSH",
            Self::Transfer => "传输",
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
    pub left_rail_tab: LeftRailTab,
    pub drawer_open: bool,
    pub drawer_tab: DrawerTab,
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
    pub agent_role: String,
    pub agent_provider: String,
    pub agent_model: String,
    pub agent_exec_mode: String,
    pub agent_egress_mode: String,
    pub agent_config_open: bool,
    pub agent_presets: Vec<AgentProviderPresetProto>,
    pub agent_sessions: Vec<AgentSessionSummaryProto>,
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
            left_rail_tab: LeftRailTab::Sessions,
            drawer_open,
            drawer_tab: DrawerTab::Overview,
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
            agent_role: "implementer".to_string(),
            agent_provider: "deepseek".to_string(),
            agent_model: "deepseek-chat".to_string(),
            agent_exec_mode: "advisor".to_string(),
            agent_egress_mode: "cloud_direct".to_string(),
            agent_config_open: false,
            agent_presets: Vec::new(),
            agent_sessions: Vec::new(),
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
            }],
            agent_pending_tool_cards: Vec::new(),
            agent_streaming_text: String::new(),
            agent_streaming_reasoning: String::new(),
            agent_status: None,
            agent_audit_report: None,
            agent_provenance: Vec::new(),
            agent_last_warnings: Vec::new(),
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
        self.center_mode = CenterMode::Editor;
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
                self.drawer_tab = DrawerTab::Overview;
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
                    self.center_mode = match self.center_mode {
                        CenterMode::Agent => CenterMode::Editor,
                        CenterMode::Editor => CenterMode::Agent,
                    };
                    if self.center_mode == CenterMode::Agent {
                        self.trigger_agent_refresh();
                    }
                }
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
            });
        }
    }

    fn select_session(&mut self, session_id: String) {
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

    fn trigger_agent_run(&mut self) {
        let prompt = self.agent_prompt_input.text.trim().to_string();
        if prompt.is_empty() {
            self.status_notice = "请先输入给 Agent 的指令".to_string();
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
        });
        self.agent_streaming_text.clear();
        self.agent_streaming_reasoning.clear();
        self.agent_pending_tool_cards.clear();
        self.agent_running = true;

        let active_file = self
            .active_tab_ref()
            .map(|t| t.path.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(client) = &self.client {
            client.request_agent_session_turn(AgentSessionTurnReq {
                workspace_root: self.workspace_root_str(),
                session_id: self.agent_active_session_id.clone(),
                prompt,
                mode: self.agent_exec_mode.clone(),
                role: self.agent_role.clone(),
                active_file,
                provider_override: self.agent_provider.clone(),
                model_override: self.agent_model.clone(),
                base_url_override: self.agent_base_url_input.text.trim().to_string(),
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
        const ROLES: &[&str] = &["implementer", "designer", "diagnoser", "fixer", "reviewer"];
        let idx = ROLES
            .iter()
            .position(|&r| r == self.agent_role)
            .map_or(0, |i| (i + 1) % ROLES.len());
        self.agent_role = ROLES[idx].to_string();
    }

    fn cycle_agent_egress(&mut self) {
        const MODES: &[&str] = &["local_only", "client_proxy", "cloud_direct"];
        let idx = MODES
            .iter()
            .position(|&m| m == self.agent_egress_mode)
            .map_or(0, |i| (i + 1) % MODES.len());
        self.agent_egress_mode = MODES[idx].to_string();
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
                            });
                        }
                        self.trigger_agent_refresh();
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
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&resp.session_json) {
                    self.agent_active_session_id =
                        val["session_id"].as_str().unwrap_or_default().to_string();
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
                    let mut rebuilt = Vec::new();
                    let mut pending_cards: Vec<AgentToolCard> = Vec::new();
                    if let Some(msgs) = val["messages"].as_array() {
                        for m in msgs {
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
                                            let err_tag =
                                                if b["is_error"].as_bool().unwrap_or(false) {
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
                                });
                            }
                        }
                    }
                    self.agent_timeline = rebuilt;
                    self.agent_streaming_text.clear();
                    self.agent_streaming_reasoning.clear();
                    self.agent_pending_tool_cards.clear();
                    self.status_notice = format!("已恢复会话 {}", self.agent_active_session_id);
                }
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
                    self.agent_provider = resp.default_provider;
                }
                if !resp.default_model.is_empty() {
                    self.agent_model = resp.default_model.clone();
                    self.agent_model_input = TextEdit::new(&resp.default_model);
                }
                if !resp.base_url.is_empty() {
                    self.agent_base_url_input = TextEdit::new(&resp.base_url);
                }
                if !resp.egress_mode.is_empty() {
                    self.agent_egress_mode = resp.egress_mode;
                }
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
    let style_title = ui_text(tokens.typography.ui_title, 600.0, 20.0);
    let code_style = ui_text(
        tokens.typography.code_size,
        400.0,
        tokens.typography.code_line_height,
    );

    let topbar = build_topbar(s, &p, style_xs, style_title);

    let mut body = row().key("workspace-body").w_full().grow(1.0).min_h(0.0);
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
    body = body.child(build_center_stage(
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
                        s.drawer_width = ThemeTokens::for_kind(s.theme_kind).layout.drawer_default;
                    }),
            )
            .child(build_right_drawer(s, &p, style_xs, style_sm_med));
    }

    let statusbar = build_statusbar(s, &p, style_xs);

    let mut root = col()
        .key("harnix-shell-root")
        .w_full()
        .h_full()
        .fill(p.canvas)
        .child(topbar)
        .child(body)
        .child(statusbar);

    if s.command_palette_open {
        root = root.child(build_command_palette(s, &p, style_xs, style_sm));
    }

    root
}

fn build_topbar(s: &DesktopState, p: &Palette, style_xs: TextStyle, style_title: TextStyle) -> El {
    let loc = s.locale;
    let mode_tag = match s.mode {
        AppMode::FullWorkspace => t(loc, TextKey::ModeFull),
        AppMode::LiteSingleFile => t(loc, TextKey::ModeLite),
    };

    row()
        .key("topbar")
        .w_full()
        .h(p.tokens.layout.topbar_height)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .justify_between()
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .child(
            row()
                .key("topbar-left")
                .gap(8.0)
                .center_y()
                .child(
                    el().key("toggle-left-btn")
                        .label(t(loc, TextKey::ToggleLeftRail))
                        .px(8.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.execute_command("view.toggle_left_rail", Some(tx));
                        })
                        .child(
                            text(if s.left_rail_open { "◧" } else { "▢" })
                                .font(style_xs)
                                .color(p.fg_secondary),
                        ),
                )
                .child(
                    text(format!("{} · {mode_tag}", t(loc, TextKey::AppTitle)))
                        .font(style_title)
                        .color(p.fg_primary),
                ),
        )
        .child(
            row()
                .key("topbar-right")
                .gap(6.0)
                .center_y()
                .child(
                    el().key("cmd-palette-btn")
                        .label(t(loc, TextKey::OpenCommandPalette))
                        .px(8.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.execute_command("workbench.command_palette", Some(tx));
                        })
                        .child(
                            text(t(loc, TextKey::OpenCommandPalette))
                                .font(style_xs)
                                .color(p.fg_secondary),
                        ),
                )
                .child(
                    el().key("locale-toggle-btn")
                        .label(t(loc, TextKey::ToggleLocale))
                        .px(8.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.execute_command("view.toggle_locale", Some(tx));
                        })
                        .child(text(loc.short_label()).font(style_xs).color(p.fg_secondary)),
                )
                .child(
                    el().key("theme-toggle-btn")
                        .label(t(loc, TextKey::ToggleTheme))
                        .px(8.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_pill)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.execute_command("view.toggle_theme", Some(tx));
                        })
                        .child(
                            text(s.theme_kind.label())
                                .font(style_xs)
                                .color(p.fg_secondary),
                        ),
                )
                .child(
                    el().key("drawer-toggle-btn")
                        .label(t(loc, TextKey::ToggleDrawer))
                        .px(8.0)
                        .py(4.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if s.drawer_open {
                            p.accent.alpha(0.18)
                        } else {
                            p.elevated
                        })
                        .border(
                            1.0,
                            if s.drawer_open {
                                p.accent
                            } else {
                                p.border_subtle
                            },
                        )
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.execute_command("view.toggle_drawer", Some(tx));
                        })
                        .child(text("◨").font(style_xs).color(p.fg_primary)),
                ),
        )
}

fn build_left_rail(s: &DesktopState, p: &Palette, style_xs: TextStyle, style_sm: TextStyle) -> El {
    let tab_bar = row()
        .key("left-rail-tabs")
        .w_full()
        .gap(4.0)
        .child(
            el().key("left-tab-sessions")
                .grow(1.0)
                .px(8.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(if s.left_rail_tab == LeftRailTab::Sessions {
                    p.elevated
                } else {
                    p.canvas
                })
                .border(
                    1.0,
                    if s.left_rail_tab == LeftRailTab::Sessions {
                        p.accent
                    } else {
                        p.border_subtle
                    },
                )
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.left_rail_tab = LeftRailTab::Sessions;
                })
                .child(text("会话").font(style_xs).color(
                    if s.left_rail_tab == LeftRailTab::Sessions {
                        p.fg_primary
                    } else {
                        p.fg_muted
                    },
                )),
        )
        .child(
            el().key("left-tab-files")
                .grow(1.0)
                .px(8.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(if s.left_rail_tab == LeftRailTab::Files {
                    p.elevated
                } else {
                    p.canvas
                })
                .border(
                    1.0,
                    if s.left_rail_tab == LeftRailTab::Files {
                        p.accent
                    } else {
                        p.border_subtle
                    },
                )
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.left_rail_tab = LeftRailTab::Files;
                })
                .child(text("文件").font(style_xs).color(
                    if s.left_rail_tab == LeftRailTab::Files {
                        p.fg_primary
                    } else {
                        p.fg_muted
                    },
                )),
        );

    let body = if s.left_rail_tab == LeftRailTab::Sessions {
        let mut sess_col = col()
            .key("agent-sessions-list")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .gap(4.0)
            .child(
                el().key("left-new-session-btn")
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.accent.alpha(0.16))
                    .border(1.0, p.accent)
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.start_new_session();
                    })
                    .child(text("+ 新建会话").font(style_sm).color(p.accent)),
            );

        if s.agent_sessions.is_empty() {
            sess_col = sess_col.child(
                text("暂无历史会话，在右侧发送指令即可开始。")
                    .font(style_xs)
                    .color(p.fg_muted),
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
                        .fill(if is_active { p.elevated } else { p.canvas })
                        .border(1.0, if is_active { p.accent } else { p.border_subtle })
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
                                .fill(p.panel)
                                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                    s.delete_session(sid_del.clone());
                                })
                                .child(text("×").font(style_xs).color(p.fg_muted)),
                        ),
                );
            }
        }
        sess_col
    } else {
        let mut tree_col = col()
            .key("workspace-tree-list")
            .label(t(s.locale, TextKey::WorkspaceTreeLabel))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .gap(2.0);

        if let Some(tree) = &s.workspace_tree {
            for (idx, row_item) in tree.visible_rows().iter().take(200).enumerate() {
                let indent = (row_item.depth as f32) * 12.0 + 6.0;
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
                let label = format!("{prefix}{}", row_item.name);

                tree_col = tree_col.child(
                    el().key(format!("tree-row-{idx}"))
                        .label(row_item.name.clone())
                        .w_full()
                        .px(indent)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if is_active { p.elevated } else { p.panel })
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
                            text(label)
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
        } else {
            tree_col = tree_col.child(
                text(t(s.locale, TextKey::ModeLite))
                    .font(style_xs)
                    .color(p.fg_muted),
            );
        }
        tree_col
    };

    col()
        .key("left-rail")
        .w(s.left_rail_width)
        .h_full()
        .px(10.0)
        .py(10.0)
        .gap(8.0)
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .child(tab_bar)
        .child(body)
}

#[allow(clippy::too_many_arguments)]
fn build_center_stage(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
    style_base: TextStyle,
    code_style: TextStyle,
) -> El {
    if s.mode == AppMode::FullWorkspace && s.center_mode == CenterMode::Agent {
        build_center_agent(
            s,
            p,
            style_xs,
            style_sm,
            style_sm_med,
            style_base,
            code_style,
        )
    } else {
        build_center_editor(
            s,
            p,
            style_xs,
            style_sm,
            style_sm_med,
            style_base,
            code_style,
        )
    }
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

    let header = row()
        .key("agent-center-header")
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .justify_between()
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    el().key("center-mode-agent-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.accent.alpha(0.18))
                        .border(1.0, p.accent)
                        .child(text("Agent 顾问").font(style_xs).color(p.accent)),
                )
                .child(
                    el().key("center-mode-editor-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.center_mode = CenterMode::Editor;
                        })
                        .child(
                            text(format!("编辑器 ({})", s.tabs.len()))
                                .font(style_xs)
                                .color(p.fg_secondary),
                        ),
                )
                .child(
                    text(format!("{} · {}", s.workspace_root_str(), s.agent_role))
                        .font(style_xs)
                        .color(p.fg_muted)
                        .truncate(),
                ),
        )
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    el().key("agent-open-review-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(if pending_count > 0 {
                            p.advisor.alpha(0.22)
                        } else {
                            p.elevated
                        })
                        .border(
                            1.0,
                            if pending_count > 0 {
                                p.advisor
                            } else {
                                p.border_subtle
                            },
                        )
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.execute_command("agent.review_drawer", None);
                        })
                        .child(
                            text(format!("待审队列 ({pending_count})"))
                                .font(style_xs)
                                .color(if pending_count > 0 {
                                    p.advisor
                                } else {
                                    p.fg_secondary
                                }),
                        ),
                )
                .child(
                    el().key("agent-new-task-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.execute_command("agent.new_task", Some(tx));
                        })
                        .child(text("新建任务").font(style_xs).color(p.fg_secondary)),
                ),
        );

    let mut timeline = col()
        .key("agent-timeline-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(24.0)
        .py(16.0)
        .gap(12.0)
        .scroll(ScrollSpec { stick_bottom: true });

    for (idx, item) in s.agent_timeline.iter().enumerate() {
        let is_user = item.role_tag == "user";
        let mut card = col()
            .key(format!("agent-msg-{idx}"))
            .w_full()
            .px(14.0)
            .py(10.0)
            .gap(6.0)
            .radius(p.tokens.layout.radius_md)
            .fill(if is_user { p.elevated } else { p.panel })
            .border(
                1.0,
                if is_user {
                    p.border_strong
                } else {
                    p.border_subtle
                },
            )
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .child(
                        text(item.role_tag.clone())
                            .font(style_sm_med)
                            .color(if is_user { p.accent } else { p.safe }),
                    )
                    .child(text(item.meta.clone()).font(style_xs).color(p.fg_muted)),
            );

        if !item.reasoning.is_empty() {
            card = card.child(
                col()
                    .w_full()
                    .px(10.0)
                    .py(6.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.canvas)
                    .child(
                        text(format!("思考摘要：{}", item.reasoning))
                            .font(style_xs)
                            .color(p.fg_muted),
                    ),
            );
        }
        if !item.tool_cards.is_empty() {
            for (c_idx, tc) in item.tool_cards.iter().enumerate() {
                let prefix = if tc.expanded { "▾" } else { "▸" };
                let mut tbox = col()
                    .key(format!("agent-tool-{idx}-{c_idx}"))
                    .w_full()
                    .px(10.0)
                    .py(5.0)
                    .gap(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.canvas)
                    .border(1.0, p.border_subtle)
                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                        s.toggle_tool_card(idx, c_idx);
                    })
                    .child(
                        text(format!("{prefix} {}", tc.title))
                            .font(style_xs)
                            .color(p.accent),
                    );
                if tc.expanded && !tc.detail.is_empty() {
                    let preview: String = tc.detail.chars().take(1200).collect();
                    tbox = tbox.child(text(preview).font(code_style).color(p.fg_secondary));
                }
                card = card.child(tbox);
            }
        }
        if is_user {
            card = card.child(text(item.body.clone()).font(style_base).color(p.fg_primary));
        } else {
            card = card.child(render_agent_markdown(
                &format!("ag-md-{idx}"),
                &item.body,
                p,
                style_xs,
                style_sm,
                style_sm_med,
                style_base,
                code_style,
            ));
        }
        timeline = timeline.child(card);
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
    {
        timeline = timeline.child(
            col()
                .key("agent-streaming-card")
                .w_full()
                .px(14.0)
                .py(10.0)
                .gap(6.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.panel)
                .border(1.0, p.accent)
                .child(
                    text(if s.agent_running {
                        "正在沙箱与模型间执行中…"
                    } else {
                        "流式输出"
                    })
                    .font(style_xs)
                    .color(p.accent),
                )
                .child(
                    text(if s.agent_streaming_text.is_empty() {
                        s.agent_streaming_reasoning.clone()
                    } else {
                        s.agent_streaming_text.clone()
                    })
                    .font(style_sm)
                    .color(p.fg_primary),
                ),
        );
    }

    let is_execute = s.agent_exec_mode == "execute";
    let cloud_pills: &[(&str, &str)] = &[
        ("deepseek", "DeepSeek"),
        ("anthropic", "Claude"),
        ("openai", "OpenAI"),
        ("qwen", "Qwen"),
        ("glm", "GLM"),
        ("kimi", "Kimi"),
        ("custom", "自定义"),
    ];
    let mut preset_row = row()
        .key("agent-cloud-presets")
        .w_full()
        .gap(6.0)
        .center_y();
    for &(pid, pname) in cloud_pills {
        let active = s.agent_provider == pid;
        let has_cred = s
            .agent_presets
            .iter()
            .find(|pr| pr.id == pid)
            .is_some_and(|pr| pr.has_credential);
        let pill_text = if has_cred {
            format!("● {pname}")
        } else {
            pname.to_string()
        };
        preset_row = preset_row.child(
            el().key(format!("agent-preset-{pid}"))
                .px(8.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(if active {
                    p.accent.alpha(0.18)
                } else {
                    p.canvas
                })
                .border(1.0, if active { p.accent } else { p.border_subtle })
                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                    s.select_cloud_preset(pid);
                })
                .child(text(pill_text).font(style_xs).color(if active {
                    p.accent
                } else if has_cred {
                    p.safe
                } else {
                    p.fg_secondary
                })),
        );
    }

    let active_cred_hint = s
        .agent_presets
        .iter()
        .find(|pr| pr.id == s.agent_provider)
        .map_or_else(
            || "未保存密钥（可填下方后保存默认）".to_string(),
            |pr| {
                if pr.has_credential {
                    format!("密钥已就绪 ({})", pr.credential_source)
                } else if pr.api_key_env.is_empty() {
                    "未配置密钥".to_string()
                } else {
                    format!("未配置（或设环境变量 {}）", pr.api_key_env)
                }
            },
        );

    let mut composer_box =
        col()
            .w_full()
            .px(12.0)
            .py(10.0)
            .gap(8.0)
            .radius(p.tokens.layout.radius_md)
            .fill(p.panel)
            .border(1.0, p.border_strong)
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .justify_between()
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(
                                el().key("agent-mode-toggle-btn")
                                    .px(8.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(if is_execute {
                                        p.accent.alpha(0.18)
                                    } else {
                                        p.advisor.alpha(0.18)
                                    })
                                    .border(1.0, if is_execute { p.accent } else { p.advisor })
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.toggle_exec_mode();
                                    })
                                    .child(
                                        text(if is_execute {
                                            "执行模式 · 快照直写"
                                        } else {
                                            "顾问模式 · 补丁待审"
                                        })
                                        .font(style_xs)
                                        .color(if is_execute { p.accent } else { p.advisor }),
                                    ),
                            )
                            .child(
                                el().key("agent-role-cycle-btn")
                                    .px(8.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(p.elevated)
                                    .border(1.0, p.border_subtle)
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.cycle_agent_role();
                                    })
                                    .child(
                                        text(format!("角色: {}", s.agent_role))
                                            .font(style_xs)
                                            .color(p.fg_primary),
                                    ),
                            )
                            .child(
                                el().key("agent-egress-cycle-btn")
                                    .px(8.0)
                                    .py(3.0)
                                    .radius(p.tokens.layout.radius_sm)
                                    .fill(if s.agent_egress_mode == "local_only" {
                                        p.safe.alpha(0.18)
                                    } else {
                                        p.advisor.alpha(0.18)
                                    })
                                    .border(
                                        1.0,
                                        if s.agent_egress_mode == "local_only" {
                                            p.safe
                                        } else {
                                            p.advisor
                                        },
                                    )
                                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                        s.cycle_agent_egress();
                                    })
                                    .child(
                                        text(format!("出境: {}", s.agent_egress_mode))
                                            .font(style_xs)
                                            .color(p.fg_primary),
                                    ),
                            )
                            .child(
                                text(format!("{} / {}", s.agent_provider, s.agent_model))
                                    .font(style_xs)
                                    .color(p.fg_muted),
                            ),
                    )
                    .child(
                        el().key("agent-config-toggle-btn")
                            .px(8.0)
                            .py(3.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(if s.agent_config_open {
                                p.elevated
                            } else {
                                p.canvas
                            })
                            .border(1.0, p.border_subtle)
                            .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                s.agent_config_open = !s.agent_config_open;
                            })
                            .child(
                                text(if s.agent_config_open {
                                    "收起配置/密钥"
                                } else {
                                    "配置/密钥"
                                })
                                .font(style_xs)
                                .color(p.fg_secondary),
                            ),
                    ),
            )
            .child(preset_row);

    if s.agent_config_open {
        composer_box = composer_box
            .child(
                row()
                    .key("agent-config-panel-row1")
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        el().key("agent-model-box")
                            .w(180.0)
                            .h(26.0)
                            .px(8.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.canvas)
                            .border(1.0, p.border_subtle)
                            .center_y()
                            .child(
                                text_input(&s.agent_model_input, style_xs)
                                    .key("agent-model-input")
                                    .label("模型名")
                                    .color(p.fg_primary)
                                    .on_edit(|s: &mut DesktopState| &mut s.agent_model_input),
                            ),
                    )
                    .child(
                        el().key("agent-base-url-box")
                            .grow(1.0)
                            .h(26.0)
                            .px(8.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.canvas)
                            .border(1.0, p.border_subtle)
                            .center_y()
                            .child(
                                text_input(&s.agent_base_url_input, style_xs)
                                    .key("agent-base-url-input")
                                    .label("端点 Base URL")
                                    .color(p.fg_secondary)
                                    .on_edit(|s: &mut DesktopState| &mut s.agent_base_url_input),
                            ),
                    ),
            )
            .child(
                row()
                    .key("agent-config-panel-row2")
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        el().key("agent-api-key-box")
                            .grow(1.0)
                            .h(26.0)
                            .px(8.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.canvas)
                            .border(1.0, p.border_subtle)
                            .center_y()
                            .child(
                                text_input(&s.agent_api_key_input, style_xs)
                                    .key("agent-api-key-input")
                                    .label("输入 API Key（保存写入 0600 凭据库）")
                                    .color(p.fg_secondary)
                                    .on_edit(|s: &mut DesktopState| &mut s.agent_api_key_input),
                            ),
                    )
                    .child(text(active_cred_hint).font(style_xs).color(p.fg_muted))
                    .child(
                        el().key("agent-save-default-btn")
                            .px(10.0)
                            .py(5.0)
                            .radius(p.tokens.layout.radius_sm)
                            .fill(p.safe)
                            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                s.blur_text_inputs(Some(tx));
                                s.trigger_agent_provider_config(true);
                            })
                            .child(text("保存为默认").font(style_xs).color(p.canvas)),
                    ),
            );
    }

    composer_box = composer_box.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                el().key("agent-prompt-box")
                    .grow(1.0)
                    .h(34.0)
                    .px(10.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.canvas)
                    .border(1.0, p.border_strong)
                    .center_y()
                    .child(
                        text_input(&s.agent_prompt_input, style_sm)
                            .key("agent-prompt-input")
                            .label(if is_execute {
                                "以执行模式发送指令，Enter 执行…"
                            } else {
                                "以顾问模式发送指令，Enter 执行…"
                            })
                            .color(p.fg_primary)
                            .on_edit(|s: &mut DesktopState| &mut s.agent_prompt_input),
                    ),
            )
            .child(if s.agent_running {
                el().key("agent-cancel-btn")
                    .px(14.0)
                    .py(7.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.danger)
                    .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                        s.trigger_agent_cancel();
                    })
                    .child(text("停止").font(style_xs).color(p.canvas))
            } else {
                el().key("agent-send-btn")
                    .px(14.0)
                    .py(7.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.accent)
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.trigger_agent_run();
                    })
                    .child(text("发送").font(style_xs).color(p.canvas))
            }),
    );

    let composer = col()
        .key("agent-composer-box")
        .w_full()
        .px(24.0)
        .py(12.0)
        .child(composer_box);

    col()
        .key("center-stage")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(p.canvas)
        .child(header)
        .child(timeline)
        .child(composer)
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

    if s.mode == AppMode::FullWorkspace {
        tab_strip = tab_strip.child(
            el().key("back-to-agent-btn")
                .px(8.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .border(1.0, p.accent.alpha(0.6))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.execute_command("agent.toggle_view", None);
                })
                .child(text("Agent 顾问").font(style_xs).color(p.accent)),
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
                        .px(3.0)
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
                .center_y()
                .child(
                    text_input(&s.find_input, style_sm)
                        .key("find-input")
                        .label("查找输入框")
                        .color(p.fg_primary)
                        .on_edit(|s: &mut DesktopState| &mut s.find_input),
                ),
        )
        .child(
            el().key("replace-box")
                .w(200.0)
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_strong)
                .center_y()
                .child(
                    text_input(&s.replace_input, style_sm)
                        .key("replace-input")
                        .label("替换输入框")
                        .color(p.fg_primary)
                        .on_edit(|s: &mut DesktopState| &mut s.replace_input),
                ),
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

fn build_right_drawer(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let mut drawer = col()
        .key("right-drawer")
        .w(s.drawer_width)
        .h_full()
        .px(12.0)
        .py(12.0)
        .gap(10.0)
        .fill(p.panel)
        .border(1.0, p.border_subtle);

    if s.mode == AppMode::FullWorkspace {
        let mut tab_strip = row().key("drawer-tab-strip").w_full().gap(4.0).center_y();
        for &tab_kind in DrawerTab::ALL {
            let active = s.drawer_tab == tab_kind;
            tab_strip = tab_strip.child(
                el().key(format!("drawer-tab-{}", tab_kind.label()))
                    .label(tab_kind.label())
                    .px(8.0)
                    .py(4.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(if active { p.elevated } else { p.panel })
                    .border(1.0, if active { p.accent } else { p.border_subtle })
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.drawer_tab = tab_kind;
                        match tab_kind {
                            DrawerTab::Overview => s.trigger_config_inspect(None),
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
        drawer = drawer.child(tab_strip);

        match s.drawer_tab {
            DrawerTab::Overview => {
                drawer.child(build_drawer_overview(s, p, style_xs, style_sm_med))
            }
            DrawerTab::Review => drawer.child(build_drawer_review(s, p, style_xs, style_sm_med)),
            DrawerTab::Search => drawer.child(build_drawer_search(s, p, style_xs, style_sm_med)),
            DrawerTab::Git => drawer.child(build_drawer_git(s, p, style_xs, style_sm_med)),
            DrawerTab::Terminal => {
                drawer.child(build_drawer_terminal(s, p, style_xs, style_sm_med))
            }
            DrawerTab::Lsp => drawer.child(build_drawer_lsp(s, p, style_xs, style_sm_med)),
            DrawerTab::Remote => drawer.child(build_drawer_remote(s, p, style_xs, style_sm_med)),
            DrawerTab::Transfer => {
                drawer.child(build_drawer_transfer(s, p, style_xs, style_sm_med))
            }
        }
    } else {
        drawer = drawer.child(
            text(t(s.locale, TextKey::DrawerTitleOutline))
                .font(style_sm_med)
                .color(p.fg_primary),
        );
        drawer = append_outline_and_module_cards(drawer, s, p, style_xs);
        drawer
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

fn build_drawer_overview(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let mut panel = col()
        .key("drawer-overview")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            text(t(s.locale, TextKey::DrawerTitleInfo))
                .font(style_sm_med)
                .color(p.fg_primary),
        )
        .child(
            col()
                .key("server-info-card")
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .border(1.0, p.border_subtle)
                .child(
                    text(format!(
                        "{} · PID {}",
                        s.snapshot.status_label,
                        s.snapshot
                            .server_pid
                            .map_or_else(|| "-".to_string(), |pid| pid.to_string())
                    ))
                    .font(style_xs)
                    .color(p.fg_secondary),
                )
                .child(
                    row()
                        .key("server-rtt-row")
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            text(format!(
                                "RTT {}",
                                s.snapshot
                                    .last_ping_rtt_ms
                                    .map_or_else(|| "-".to_string(), |ms| format!("{ms:.2}ms"))
                            ))
                            .font(style_xs)
                            .color(p.fg_muted),
                        )
                        .child(
                            el().key("ping-probe-btn")
                                .label("Ping")
                                .px(8.0)
                                .py(3.0)
                                .radius(p.tokens.layout.radius_sm)
                                .fill(p.accent)
                                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                    if let Some(client) = &s.client {
                                        s.pending_ping = true;
                                        client.request_ping();
                                        tx.wake_after(Duration::from_millis(20));
                                    }
                                })
                                .child(text("Ping").font(style_xs).color(p.canvas)),
                        ),
                ),
        );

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
    panel = panel.child(
        col()
            .key("config-trust-card")
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(6.0)
            .radius(p.tokens.layout.radius_sm)
            .fill(p.elevated)
            .border(1.0, if trusted { p.safe } else { p.advisor })
            .child(
                text(format!(
                    "三级配置 · 工作区信任: {} (buildScripts={}, procMacro={})",
                    if trusted {
                        "已信任"
                    } else {
                        "未信任(安全默认)"
                    },
                    bs,
                    pm
                ))
                .font(style_xs)
                .color(p.fg_primary),
            )
            .child(text(src_summary).font(style_xs).color(p.fg_muted))
            .child(
                el().key("toggle-trust-btn")
                    .label("切换工作区信任")
                    .px(8.0)
                    .py(3.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.canvas)
                    .border(1.0, p.border_strong)
                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                        let next = !trusted;
                        s.trigger_config_inspect(Some((next, next, next)));
                    })
                    .child(
                        text(if trusted {
                            "撤销工作区信任"
                        } else {
                            "信任此工作区 (开放宏/构建脚本)"
                        })
                        .font(style_xs)
                        .color(p.fg_primary),
                    ),
            ),
    );
    append_outline_and_module_cards(panel, s, p, style_xs)
}

fn build_drawer_review(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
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
                    row().w_full().justify_between().child(
                        text(format!("{} [{}]", patch.rel_path, patch.status))
                            .font(style_xs)
                            .color(if has_trigger { p.danger } else { p.fg_primary })
                            .truncate(),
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
            let diff_preview: String = patch
                .unified_diff
                .lines()
                .take(6)
                .collect::<Vec<_>>()
                .join("\n");
            card = card.child(text(diff_preview).font(style_xs).color(p.fg_secondary));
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
                        .center_y()
                        .child(
                            text_input(&s.search_input, style_xs)
                                .key("global-search-input")
                                .label("全局搜索框")
                                .color(p.fg_primary)
                                .on_edit(|s: &mut DesktopState| &mut s.search_input),
                        ),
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
                        .center_y()
                        .child(
                            text_input(&s.git_commit_input, style_xs)
                                .key("git-commit-input")
                                .label("Git 提交说明")
                                .color(p.fg_primary)
                                .on_edit(|s: &mut DesktopState| &mut s.git_commit_input),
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
                        .center_y()
                        .child(
                            text_input(&s.pty_cmd_input, style_xs)
                                .key("pty-cmd-input")
                                .label("终端命令输入框")
                                .color(p.fg_primary)
                                .on_edit(|s: &mut DesktopState| &mut s.pty_cmd_input),
                        ),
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
                .center_y()
                .child(
                    text_input(&s.remote_host_input, style_xs)
                        .key("remote-host-input")
                        .label("SSH 主机 / ~/.ssh/config 别名 (如 gpu-dev-01)")
                        .color(p.fg_primary)
                        .on_edit(|s: &mut DesktopState| &mut s.remote_host_input),
                ),
        )
        .child(
            el().key("remote-ws-box")
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .center_y()
                .child(
                    text_input(&s.remote_ws_input, style_xs)
                        .key("remote-ws-input")
                        .label("远端工作区路径 (默认 .)")
                        .color(p.fg_primary)
                        .on_edit(|s: &mut DesktopState| &mut s.remote_ws_input),
                ),
        )
        .child(
            el().key("remote-cfg-box")
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .center_y()
                .child(
                    text_input(&s.remote_ssh_cfg_input, style_xs)
                        .key("remote-ssh-cfg-input")
                        .label("可选 ssh_config 路径")
                        .color(p.fg_primary)
                        .on_edit(|s: &mut DesktopState| &mut s.remote_ssh_cfg_input),
                ),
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
                        .center_y()
                        .child(
                            text_input(&s.pf_bind_input, style_xs)
                                .key("pf-bind-input")
                                .color(p.fg_primary)
                                .on_edit(|s: &mut DesktopState| &mut s.pf_bind_input),
                        ),
                )
                .child(
                    el().key("pf-target-box")
                        .grow(1.0)
                        .h(24.0)
                        .px(6.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.canvas)
                        .border(1.0, p.border_subtle)
                        .center_y()
                        .child(
                            text_input(&s.pf_target_input, style_xs)
                                .key("pf-target-input")
                                .color(p.fg_primary)
                                .on_edit(|s: &mut DesktopState| &mut s.pf_target_input),
                        ),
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
                .center_y()
                .child(
                    text_input(&s.transfer_local_input, style_xs)
                        .key("xfer-local-input")
                        .label("本地文件路径 (上传源 / 下载落盘位置)")
                        .color(p.fg_primary)
                        .on_edit(|s: &mut DesktopState| &mut s.transfer_local_input),
                ),
        )
        .child(
            el().key("xfer-remote-box")
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.canvas)
                .border(1.0, p.border_subtle)
                .center_y()
                .child(
                    text_input(&s.transfer_remote_input, style_xs)
                        .key("xfer-remote-input")
                        .label("远端相对路径 (或目录)")
                        .color(p.fg_primary)
                        .on_edit(|s: &mut DesktopState| &mut s.transfer_remote_input),
                ),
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
                        .center_y()
                        .child(
                            text_input(&s.palette_input, style_sm)
                                .key("palette-input")
                                .label(t(s.locale, TextKey::CommandPalettePlaceholder))
                                .color(p.fg_primary)
                                .on_edit(|s: &mut DesktopState| &mut s.palette_input),
                        ),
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

/// 启动桌面窗口主循环。
pub fn run_window(state: DesktopState) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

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

        // 测试 M4b-1 左侧会话/文件切换、执行模式、云端服务商预设、配置面板、Markdown 回复与折叠工具卡
        assert_eq!(rt.state.left_rail_tab, LeftRailTab::Sessions);
        rt.state.left_rail_tab = LeftRailTab::Files;
        rt.frame(1.0 / 60.0);
        rt.state.left_rail_tab = LeftRailTab::Sessions;
        rt.state.toggle_exec_mode();
        assert_eq!(rt.state.agent_exec_mode, "execute");
        rt.state.select_cloud_preset("anthropic");
        assert_eq!(rt.state.agent_provider, "anthropic");
        assert_eq!(rt.state.agent_egress_mode, "cloud_direct");
        rt.state.agent_config_open = true;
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
        });
        rt.state
            .toggle_tool_card(rt.state.agent_timeline.len() - 1, 0);
        rt.frame(1.0 / 60.0);
    }
}
