//! 服务端声明式插件 UI 视图宿主：共享视图同步、客户端私有表单/提示隔离、33ms 合并与动作幂等去重。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use harnix_plugin::ui::{
    DiffLineKind, SemanticTone, StackDirection, UI_UPDATE_COALESCE_MS, UiAction, UiButtonAction,
    UiDiffLine, UiFaultInfo, UiNode, UiPatchOp, UiPrimitive, UiSelectOption, UiSlot, UiTableColumn,
    UiTableRow, UiTreeItem, UiViewIdentity, UiViewPatch, UiViewSnapshot, apply_patch,
    parse_action_json, validate_button_action, validate_snapshot,
};
use harnix_protocol::{
    PluginUiActionReq, PluginUiActionResp, PluginUiSnapshotReq, PluginUiSnapshotResp,
};

use super::journal::sha256_bytes;
use super::scope::WorkspaceCatalog;
use super::{PluginError, RequestContext};

/// 内置声明式 UI 示范插件身份（V2 §6.4 验收面板）。
pub const BUILTIN_DEMO_PLUGIN_ID: &str = "builtin.ui_demo";
pub const BUILTIN_DEMO_INSTANCE_ID: &str = "builtin-ui-demo-v1";
pub const BUILTIN_DEMO_GENERATION: u64 = 1;

pub const DEMO_VIEW_DRAWER: &str = "drawer_inspector";
pub const DEMO_VIEW_SIDEBAR: &str = "sidebar_summary";
pub const DEMO_VIEW_STATUSBAR: &str = "status_indicator";
pub const DEMO_VIEW_TOOL_CARD: &str = "tool_card_sample";
pub const DEMO_VIEW_MODAL: &str = "confirm_modal";
pub const DEMO_VIEW_TOAST: &str = "action_toast";

struct SharedViewEntry {
    snapshot: UiViewSnapshot,
    last_push_ms: u64,
}

struct CachedUiAction {
    digest: [u8; 32],
    response: PluginUiActionResp,
}

struct DemoState {
    counter: u64,
    filter_query: String,
    strict_mode: bool,
    mode: String,
    notes: BTreeMap<u64, String>,
    drawer_faulted: bool,
    revisions: BTreeMap<String, u64>,
}

impl Default for DemoState {
    fn default() -> Self {
        Self {
            counter: 0,
            filter_query: String::new(),
            strict_mode: true,
            mode: "fast".into(),
            notes: BTreeMap::new(),
            drawer_faulted: false,
            revisions: BTreeMap::new(),
        }
    }
}

impl DemoState {
    fn current_rev(&mut self, view_id: &str) -> u64 {
        *self.revisions.entry(view_id.to_owned()).or_insert(1)
    }

    fn bump_rev(&mut self, view_id: &str) -> u64 {
        let entry = self.revisions.entry(view_id.to_owned()).or_insert(1);
        *entry += 1;
        *entry
    }
}

#[derive(Default)]
struct UiHostState {
    shared: BTreeMap<(PathBuf, String, String), SharedViewEntry>,
    private: BTreeMap<(PathBuf, u64, String, String), UiViewSnapshot>,
    demo: BTreeMap<PathBuf, DemoState>,
    dedup: BTreeMap<(u64, String, PathBuf, String), CachedUiAction>,
    order: std::collections::VecDeque<(u64, String, PathBuf, String)>,
}

type UiDedupKey = (u64, String, PathBuf, String);

/// 预处理后的 UI 动作（内置或命中缓存直接返回，外部插件交由异步运行时分发）。
pub enum PreparedUiAction {
    Done(PluginUiActionResp),
    External {
        action: Box<UiAction>,
        dedup_key: UiDedupKey,
        digest: [u8; 32],
    },
}

/// 服务端插件声明式 UI 宿主。
#[derive(Default)]
pub struct PluginUiHost {
    state: Mutex<UiHostState>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn demo_identity(
    ws: &Path,
    view_id: &str,
    revision: u64,
    client_id: Option<u64>,
) -> UiViewIdentity {
    UiViewIdentity {
        workspace_id: ws.to_string_lossy().into_owned(),
        plugin_id: BUILTIN_DEMO_PLUGIN_ID.into(),
        instance_id: BUILTIN_DEMO_INSTANCE_ID.into(),
        generation: BUILTIN_DEMO_GENERATION,
        view_id: view_id.into(),
        revision,
        client_id,
    }
}

fn build_demo_drawer(ws: &Path, demo: &mut DemoState) -> UiViewSnapshot {
    let rev = demo.current_rev(DEMO_VIEW_DRAWER);
    let rows_src = [
        ("r1", "src/lib.rs", "核心入口", SemanticTone::Primary),
        ("r2", "src/ui.rs", "界面布局", SemanticTone::Accent),
        ("r3", "src/plugin.rs", "插件契约", SemanticTone::Success),
    ];
    let q = demo.filter_query.trim().to_ascii_lowercase();
    let rows: Vec<UiTableRow> = rows_src
        .into_iter()
        .filter(|(_, path, desc, _)| {
            q.is_empty()
                || path.to_ascii_lowercase().contains(&q)
                || desc.to_ascii_lowercase().contains(&q)
        })
        .map(|(id, path, desc, tone)| UiTableRow {
            id: id.into(),
            cells: vec![path.into(), desc.into()],
            tone,
        })
        .collect();

    let degraded = demo.drawer_faulted.then(|| UiFaultInfo {
        code: "VIEW_RENDER_FAULT".into(),
        summary: "示范插件面板渲染异常，已局部降级".into(),
        detail: "simulated plugin view trap in drawer_inspector".into(),
        can_reload: true,
    });

    UiViewSnapshot {
        identity: demo_identity(ws, DEMO_VIEW_DRAWER, rev, None),
        slot: UiSlot::DrawerTab,
        title: "插件 UI 示范面板".into(),
        degraded,
        root: UiNode {
            key: "demo_scroll".into(),
            visible: true,
            primitive: UiPrimitive::Scroll {
                max_height: Some(420),
                children: vec![UiNode {
                    key: "demo_stack".into(),
                    visible: true,
                    primitive: UiPrimitive::Stack {
                        direction: StackDirection::Vertical,
                        gap: 8,
                        children: vec![
                            UiNode {
                                key: "summary_card".into(),
                                visible: true,
                                primitive: UiPrimitive::Card {
                                    title: Some("实时状态".into()),
                                    tone: SemanticTone::Accent,
                                    children: vec![UiNode {
                                        key: "summary_row".into(),
                                        visible: true,
                                        primitive: UiPrimitive::Stack {
                                            direction: StackDirection::Horizontal,
                                            gap: 6,
                                            children: vec![
                                                UiNode {
                                                    key: "counter_text".into(),
                                                    visible: true,
                                                    primitive: UiPrimitive::Text {
                                                        value: format!("计数：{}", demo.counter),
                                                        tone: SemanticTone::Primary,
                                                        bold: true,
                                                    },
                                                },
                                                UiNode {
                                                    key: "mode_badge".into(),
                                                    visible: true,
                                                    primitive: UiPrimitive::Badge {
                                                        label: demo.mode.clone(),
                                                        tone: if demo.strict_mode {
                                                            SemanticTone::Success
                                                        } else {
                                                            SemanticTone::Warning
                                                        },
                                                    },
                                                },
                                            ],
                                        },
                                    }],
                                },
                            },
                            UiNode {
                                key: "controls_section".into(),
                                visible: true,
                                primitive: UiPrimitive::Section {
                                    title: "筛选与配置".into(),
                                    collapsible: true,
                                    collapsed: false,
                                    children: vec![
                                        UiNode {
                                            key: "filter_input".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Input {
                                                name: "query".into(),
                                                value: demo.filter_query.clone(),
                                                placeholder: "按路径筛选...".into(),
                                                search_debounce: true,
                                                disabled: false,
                                            },
                                        },
                                        UiNode {
                                            key: "strict_toggle".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Toggle {
                                                name: "strict".into(),
                                                label: "严格校验".into(),
                                                checked: demo.strict_mode,
                                                disabled: false,
                                            },
                                        },
                                        UiNode {
                                            key: "mode_select".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Select {
                                                name: "mode".into(),
                                                label: "运行模式".into(),
                                                value: demo.mode.clone(),
                                                options: vec![
                                                    UiSelectOption {
                                                        value: "fast".into(),
                                                        label: "快速".into(),
                                                    },
                                                    UiSelectOption {
                                                        value: "safe".into(),
                                                        label: "稳妥".into(),
                                                    },
                                                ],
                                                disabled: false,
                                            },
                                        },
                                        UiNode {
                                            key: "action_row".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Stack {
                                                direction: StackDirection::Horizontal,
                                                gap: 6,
                                                children: vec![
                                                    UiNode {
                                                        key: "btn_inc".into(),
                                                        visible: true,
                                                        primitive: UiPrimitive::Button {
                                                            label: "+1".into(),
                                                            action_id: "increment".into(),
                                                            tone: SemanticTone::Accent,
                                                            disabled: false,
                                                            semantics: UiButtonAction::Emit,
                                                        },
                                                    },
                                                    UiNode {
                                                        key: "btn_modal".into(),
                                                        visible: true,
                                                        primitive: UiPrimitive::Button {
                                                            label: "打开私有表单".into(),
                                                            action_id: "open_modal".into(),
                                                            tone: SemanticTone::Primary,
                                                            disabled: false,
                                                            semantics: UiButtonAction::Emit,
                                                        },
                                                    },
                                                    UiNode {
                                                        key: "btn_fault".into(),
                                                        visible: true,
                                                        primitive: UiPrimitive::Button {
                                                            label: "模拟故障".into(),
                                                            action_id: "trigger_fault".into(),
                                                            tone: SemanticTone::Danger,
                                                            disabled: false,
                                                            semantics: UiButtonAction::Emit,
                                                        },
                                                    },
                                                ],
                                            },
                                        },
                                    ],
                                },
                            },
                            UiNode {
                                key: "md_note".into(),
                                visible: true,
                                primitive: UiPrimitive::Markdown {
                                    source: "支持安全 Markdown、差异视图与受控语义动作。".into(),
                                },
                            },
                            UiNode {
                                key: "diff_preview".into(),
                                visible: true,
                                primitive: UiPrimitive::CodeDiff {
                                    title: Some("src/lib.rs".into()),
                                    lines: vec![
                                        UiDiffLine {
                                            kind: DiffLineKind::Context,
                                            old_line: Some(1),
                                            new_line: Some(1),
                                            text: "pub fn status() -> &'static str {".into(),
                                        },
                                        UiDiffLine {
                                            kind: DiffLineKind::Removed,
                                            old_line: Some(2),
                                            new_line: None,
                                            text: "    \"idle\"".into(),
                                        },
                                        UiDiffLine {
                                            kind: DiffLineKind::Added,
                                            old_line: None,
                                            new_line: Some(2),
                                            text: "    \"active\"".into(),
                                        },
                                    ],
                                },
                            },
                            UiNode {
                                key: "file_tree".into(),
                                visible: true,
                                primitive: UiPrimitive::Tree {
                                    items: vec![UiTreeItem {
                                        id: "src".into(),
                                        label: "src".into(),
                                        badge: Some("3".into()),
                                        tone: SemanticTone::Muted,
                                        expanded: true,
                                        children: vec![UiTreeItem {
                                            id: "lib".into(),
                                            label: "lib.rs".into(),
                                            badge: None,
                                            tone: SemanticTone::Mono,
                                            expanded: false,
                                            children: vec![],
                                        }],
                                    }],
                                    selected_id: Some("lib".into()),
                                },
                            },
                            UiNode {
                                key: "files_table".into(),
                                visible: true,
                                primitive: UiPrimitive::Table {
                                    columns: vec![
                                        UiTableColumn {
                                            id: "path".into(),
                                            title: "路径".into(),
                                        },
                                        UiTableColumn {
                                            id: "desc".into(),
                                            title: "说明".into(),
                                        },
                                    ],
                                    rows,
                                    selected_id: None,
                                },
                            },
                            UiNode {
                                key: "semantic_row".into(),
                                visible: true,
                                primitive: UiPrimitive::Stack {
                                    direction: StackDirection::Horizontal,
                                    gap: 6,
                                    children: vec![
                                        UiNode {
                                            key: "btn_open_file".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Button {
                                                label: "打开文件".into(),
                                                action_id: "open_file_action".into(),
                                                tone: SemanticTone::Muted,
                                                disabled: false,
                                                semantics: UiButtonAction::OpenFile {
                                                    path: "src/lib.rs".into(),
                                                    line: Some(1),
                                                },
                                            },
                                        },
                                        UiNode {
                                            key: "btn_copy".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Button {
                                                label: "复制".into(),
                                                action_id: "copy_action".into(),
                                                tone: SemanticTone::Muted,
                                                disabled: false,
                                                semantics: UiButtonAction::CopyText {
                                                    text: format!("counter={}", demo.counter),
                                                },
                                            },
                                        },
                                        UiNode {
                                            key: "btn_agent".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Button {
                                                label: "发给 Agent".into(),
                                                action_id: "send_agent_action".into(),
                                                tone: SemanticTone::Accent,
                                                disabled: false,
                                                semantics: UiButtonAction::SendToAgent {
                                                    prompt: format!(
                                                        "检查当前示范面板计数 {}",
                                                        demo.counter
                                                    ),
                                                },
                                            },
                                        },
                                    ],
                                },
                            },
                        ],
                    },
                }],
            },
        },
    }
}

fn build_demo_sidebar(ws: &Path, demo: &mut DemoState) -> UiViewSnapshot {
    let rev = demo.current_rev(DEMO_VIEW_SIDEBAR);
    UiViewSnapshot {
        identity: demo_identity(ws, DEMO_VIEW_SIDEBAR, rev, None),
        slot: UiSlot::SidebarSection,
        title: "插件摘要".into(),
        degraded: None,
        root: UiNode {
            key: "sb_root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 4,
                children: vec![
                    UiNode {
                        key: "sb_count".into(),
                        visible: true,
                        primitive: UiPrimitive::Text {
                            value: format!("计数：{}", demo.counter),
                            tone: SemanticTone::Primary,
                            bold: false,
                        },
                    },
                    UiNode {
                        key: "sb_mode".into(),
                        visible: true,
                        primitive: UiPrimitive::Badge {
                            label: demo.mode.clone(),
                            tone: SemanticTone::Accent,
                        },
                    },
                ],
            },
        },
    }
}

fn build_demo_statusbar(ws: &Path, demo: &mut DemoState) -> UiViewSnapshot {
    let rev = demo.current_rev(DEMO_VIEW_STATUSBAR);
    let label = format!("UI:{}", demo.counter);
    let trimmed: String = label.chars().take(16).collect();
    UiViewSnapshot {
        identity: demo_identity(ws, DEMO_VIEW_STATUSBAR, rev, None),
        slot: UiSlot::StatusbarItem,
        title: "插件状态".into(),
        degraded: None,
        root: UiNode {
            key: "st_badge".into(),
            visible: true,
            primitive: UiPrimitive::Badge {
                label: trimmed,
                tone: if demo.drawer_faulted {
                    SemanticTone::Danger
                } else {
                    SemanticTone::Success
                },
            },
        },
    }
}

fn build_demo_tool_card(ws: &Path, demo: &mut DemoState) -> UiViewSnapshot {
    let rev = demo.current_rev(DEMO_VIEW_TOOL_CARD);
    UiViewSnapshot {
        identity: demo_identity(ws, DEMO_VIEW_TOOL_CARD, rev, None),
        slot: UiSlot::AgentToolCard,
        title: "示范工具卡片".into(),
        degraded: None,
        root: UiNode {
            key: "tc_card".into(),
            visible: true,
            primitive: UiPrimitive::Card {
                title: Some("插件执行结果".into()),
                tone: SemanticTone::Muted,
                children: vec![UiNode {
                    key: "tc_text".into(),
                    visible: true,
                    primitive: UiPrimitive::Text {
                        value: format!("模式={}，计数={}", demo.mode, demo.counter),
                        tone: SemanticTone::Primary,
                        bold: false,
                    },
                }],
            },
        },
    }
}

fn build_private_modal(ws: &Path, client_id: u64, rev: u64, note: &str) -> UiViewSnapshot {
    UiViewSnapshot {
        identity: demo_identity(ws, DEMO_VIEW_MODAL, rev, Some(client_id)),
        slot: UiSlot::ModalForm,
        title: "窗口私有备注表单".into(),
        degraded: None,
        root: UiNode {
            key: "modal_root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 8,
                children: vec![
                    UiNode {
                        key: "modal_note_input".into(),
                        visible: true,
                        primitive: UiPrimitive::Input {
                            name: "note".into(),
                            value: note.into(),
                            placeholder: "输入备注...".into(),
                            search_debounce: false,
                            disabled: false,
                        },
                    },
                    UiNode {
                        key: "modal_btns".into(),
                        visible: true,
                        primitive: UiPrimitive::Stack {
                            direction: StackDirection::Horizontal,
                            gap: 6,
                            children: vec![
                                UiNode {
                                    key: "modal_submit".into(),
                                    visible: true,
                                    primitive: UiPrimitive::Button {
                                        label: "提交".into(),
                                        action_id: "submit_modal".into(),
                                        tone: SemanticTone::Accent,
                                        disabled: false,
                                        semantics: UiButtonAction::Emit,
                                    },
                                },
                                UiNode {
                                    key: "modal_close".into(),
                                    visible: true,
                                    primitive: UiPrimitive::Button {
                                        label: "取消".into(),
                                        action_id: "close_modal".into(),
                                        tone: SemanticTone::Muted,
                                        disabled: false,
                                        semantics: UiButtonAction::Emit,
                                    },
                                },
                            ],
                        },
                    },
                ],
            },
        },
    }
}

fn build_private_toast(
    ws: &Path,
    client_id: u64,
    rev: u64,
    text: &str,
    tone: SemanticTone,
) -> UiViewSnapshot {
    UiViewSnapshot {
        identity: demo_identity(ws, DEMO_VIEW_TOAST, rev, Some(client_id)),
        slot: UiSlot::Toast,
        title: "提示".into(),
        degraded: None,
        root: UiNode {
            key: "toast_badge".into(),
            visible: true,
            primitive: UiPrimitive::Badge {
                label: text.into(),
                tone,
            },
        },
    }
}

impl PluginUiHost {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_demo_views_locked(state: &mut UiHostState, ws: &Path) {
        let now = now_unix_ms();
        let demo = state.demo.entry(ws.to_path_buf()).or_default();
        let views = [
            build_demo_drawer(ws, demo),
            build_demo_sidebar(ws, demo),
            build_demo_statusbar(ws, demo),
            build_demo_tool_card(ws, demo),
        ];
        for snap in views {
            let key = (
                ws.to_path_buf(),
                snap.identity.plugin_id.clone(),
                snap.identity.view_id.clone(),
            );
            state.shared.entry(key).or_insert(SharedViewEntry {
                snapshot: snap,
                last_push_ms: now,
            });
        }
    }

    /// 检查给定视图是否落在 33ms 合并窗口内。
    pub fn should_coalesce(&self, ws: &Path, plugin_id: &str, view_id: &str, now_ms: u64) -> bool {
        let state = self.state.lock().unwrap();
        let key = (ws.to_path_buf(), plugin_id.to_owned(), view_id.to_owned());
        state
            .shared
            .get(&key)
            .is_some_and(|e| now_ms.saturating_sub(e.last_push_ms) < UI_UPDATE_COALESCE_MS)
    }

    /// 注册或覆盖一个经校验的插件视图快照。
    pub fn register_view(&self, ws: &Path, snapshot: UiViewSnapshot) -> Result<(), PluginError> {
        if snapshot.identity.workspace_id != ws.to_string_lossy()
            || snapshot.identity.plugin_id == BUILTIN_DEMO_PLUGIN_ID
            || snapshot.slot.is_private() != snapshot.identity.client_id.is_some()
        {
            return Err(PluginError::new("UI_INVALID_SNAPSHOT", "视图归属无效"));
        }
        validate_snapshot(&snapshot)
            .map_err(|e| PluginError::new("UI_INVALID_SNAPSHOT", e.to_string()))?;
        let mut state = self.state.lock().unwrap();
        let check_version = |prev: &UiViewSnapshot| {
            if prev.identity.generation > snapshot.identity.generation
                || (prev.identity.generation == snapshot.identity.generation
                    && (!prev.identity.matches_target(&snapshot.identity)
                        || (prev.identity.revision >= snapshot.identity.revision
                            && prev != &snapshot)))
            {
                return Err(PluginError::new("PLUGIN_STALE", "视图版本已过期或内容冲突"));
            }
            Ok(())
        };
        if snapshot.slot.is_private() {
            let client_id = snapshot
                .identity
                .client_id
                .ok_or_else(|| PluginError::new("UI_INVALID_SNAPSHOT", "私有视图缺少 client_id"))?;
            let key = (
                ws.to_path_buf(),
                client_id,
                snapshot.identity.plugin_id.clone(),
                snapshot.identity.view_id.clone(),
            );
            if let Some(prev) = state.private.get(&key) {
                check_version(prev)?;
            }
            state.private.insert(key, snapshot);
        } else {
            let key = (
                ws.to_path_buf(),
                snapshot.identity.plugin_id.clone(),
                snapshot.identity.view_id.clone(),
            );
            if let Some(prev) = state.shared.get(&key) {
                check_version(&prev.snapshot)?;
            }
            state.shared.insert(
                key,
                SharedViewEntry {
                    snapshot,
                    last_push_ms: now_unix_ms(),
                },
            );
        }
        Ok(())
    }

    /// 将增量补丁应用到已注册共享视图。
    pub fn push_patch(
        &self,
        ws: &Path,
        patch: &UiViewPatch,
    ) -> Result<UiViewSnapshot, PluginError> {
        let mut state = self.state.lock().unwrap();
        let key = (
            ws.to_path_buf(),
            patch.identity.plugin_id.clone(),
            patch.identity.view_id.clone(),
        );
        let entry = state
            .shared
            .get_mut(&key)
            .ok_or_else(|| PluginError::new("VIEW_NOT_FOUND", "目标视图不存在"))?;
        let next = apply_patch(&entry.snapshot, patch)
            .map_err(|e| PluginError::new("UI_PATCH_REJECTED", e.to_string()))?;
        entry.snapshot = next.clone();
        entry.last_push_ms = now_unix_ms();
        Ok(next)
    }

    /// 标记单个视图为降级故障态，不影响其他视图。
    pub fn mark_view_faulted(&self, ws: &Path, plugin_id: &str, view_id: &str, fault: UiFaultInfo) {
        let mut state = self.state.lock().unwrap();
        let key = (ws.to_path_buf(), plugin_id.to_owned(), view_id.to_owned());
        if let Some(entry) = state.shared.get_mut(&key) {
            entry.snapshot.degraded = Some(fault);
            entry.snapshot.identity.revision = entry.snapshot.identity.revision.saturating_add(1);
            entry.last_push_ms = now_unix_ms();
        }
    }

    /// 查询工作区当前可见的共享视图与属于该客户端的私有视图快照。
    pub fn query_snapshots(
        &self,
        ctx: &RequestContext,
        req: &PluginUiSnapshotReq,
        catalog: &WorkspaceCatalog,
    ) -> Result<PluginUiSnapshotResp, PluginError> {
        let mut state = self.state.lock().unwrap();
        Self::ensure_demo_views_locked(&mut state, &ctx.workspace_root);

        let mut snapshots = Vec::new();
        let mut max_rev = 0u64;

        let match_filter = |plugin_id: &str, view_id: &str| {
            (req.plugin_id.is_empty() || req.plugin_id == plugin_id)
                && (req.view_id.is_empty() || req.view_id == view_id)
        };

        for ((ws, plugin_id, view_id), entry) in &state.shared {
            if ws == &ctx.workspace_root
                && match_filter(plugin_id, view_id)
                && Self::is_live(catalog, &entry.snapshot)
            {
                max_rev = max_rev.max(entry.snapshot.identity.revision);
                snapshots.push(entry.snapshot.clone());
            }
        }

        for ((ws, client_id, plugin_id, view_id), snap) in &state.private {
            if ws == &ctx.workspace_root
                && *client_id == ctx.client_id
                && Self::is_live(catalog, snap)
                && match_filter(plugin_id, view_id)
            {
                max_rev = max_rev.max(snap.identity.revision);
                snapshots.push(snap.clone());
            }
        }

        // 若工作区已启用声明式插件且声明了 contributions.views，但尚未注册定制快照，提供安全默认卡片
        {
            for (id, pkg) in &catalog.resources {
                let Some(instance) = catalog.instances.get(id) else {
                    continue;
                };
                let manifest = &pkg.package.manifest;
                for view in &manifest.contributions.views {
                    if !match_filter(&manifest.id, &view.id) {
                        continue;
                    }
                    let key = (
                        ctx.workspace_root.clone(),
                        manifest.id.clone(),
                        view.id.clone(),
                    );
                    if state
                        .shared
                        .get(&key)
                        .is_some_and(|e| Self::is_live(catalog, &e.snapshot))
                    {
                        continue;
                    }
                    let slot = match view.slot.as_str() {
                        "sidebar_section" => UiSlot::SidebarSection,
                        "statusbar_item" => UiSlot::StatusbarItem,
                        "agent_tool_card" => UiSlot::AgentToolCard,
                        "drawer_tab" => UiSlot::DrawerTab,
                        _ => continue,
                    };
                    let snap = UiViewSnapshot {
                        identity: UiViewIdentity {
                            workspace_id: ctx.workspace_root.to_string_lossy().into_owned(),
                            plugin_id: manifest.id.clone(),
                            instance_id: instance.reference.instance_id.clone(),
                            generation: instance.reference.generation,
                            view_id: view.id.clone(),
                            revision: 1,
                            client_id: None,
                        },
                        slot,
                        title: view.title.clone(),
                        degraded: None,
                        root: UiNode {
                            key: format!("{}_root", view.id),
                            visible: true,
                            primitive: if matches!(slot, UiSlot::DrawerTab | UiSlot::SidebarSection)
                                && view.handler.is_some()
                            {
                                UiPrimitive::Stack {
                                    direction: StackDirection::Horizontal,
                                    gap: 6,
                                    children: vec![
                                        UiNode {
                                            key: format!("{}_placeholder", view.id),
                                            visible: true,
                                            primitive: UiPrimitive::Text {
                                                value: format!("插件视图 {} 已挂载", view.title),
                                                tone: SemanticTone::Muted,
                                                bold: false,
                                            },
                                        },
                                        UiNode {
                                            key: format!("{}_refresh_btn", view.id),
                                            visible: true,
                                            primitive: UiPrimitive::Button {
                                                label: "刷新".into(),
                                                action_id: "refresh".into(),
                                                tone: SemanticTone::Accent,
                                                disabled: false,
                                                semantics: UiButtonAction::Emit,
                                            },
                                        },
                                    ],
                                }
                            } else {
                                UiPrimitive::Text {
                                    value: if slot == UiSlot::StatusbarItem {
                                        view.title.chars().take(16).collect()
                                    } else {
                                        format!("插件视图 {} 已挂载", view.title)
                                    },
                                    tone: SemanticTone::Muted,
                                    bold: false,
                                }
                            },
                        },
                    };
                    if validate_snapshot(&snap).is_ok() {
                        max_rev = max_rev.max(1);
                        snapshots.push(snap);
                    }
                }
            }
        }

        let mut snapshots_json = Vec::with_capacity(snapshots.len());
        for snap in snapshots {
            let encoded = serde_json::to_string(&snap)
                .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
            snapshots_json.push(encoded);
        }

        Ok(PluginUiSnapshotResp {
            revision: max_rev,
            snapshots_json,
        })
    }

    fn is_live(catalog: &WorkspaceCatalog, snap: &UiViewSnapshot) -> bool {
        let id = &snap.identity;
        id.plugin_id == BUILTIN_DEMO_PLUGIN_ID
            || catalog.instances.get(&id.plugin_id).is_some_and(|i| {
                i.reference.instance_id == id.instance_id
                    && i.reference.generation == id.generation
                    && catalog.resources.contains_key(&id.plugin_id)
            })
    }

    pub(super) fn catalog_changed(&self, catalog: &WorkspaceCatalog) {
        let ws = &catalog.workspace_root;
        let mut state = self.state.lock().unwrap();
        let live = |snap: &UiViewSnapshot| Self::is_live(catalog, snap);
        state
            .shared
            .retain(|(root, ..), entry| root != ws || live(&entry.snapshot));
        state
            .private
            .retain(|(root, ..), snap| root != ws || live(snap));
        state.dedup.retain(|(_, _, root, _), _| root != ws);
        state.order.retain(|(_, _, root, _)| root != ws);
    }

    /// 断开连接时清理该客户端的私有视图。
    pub fn cleanup_client(&self, client_id: u64) {
        let mut state = self.state.lock().unwrap();
        state.private.retain(|(_, cid, _, _), _| *cid != client_id);
        for demo in state.demo.values_mut() {
            demo.notes.remove(&client_id);
        }
        state.dedup.retain(|(cid, ..), _| *cid != client_id);
        state.order.retain(|(cid, ..)| *cid != client_id);
    }

    /// 读取当前共享视图快照副本。
    pub fn get_shared_snapshot(
        &self,
        ws: &Path,
        plugin_id: &str,
        view_id: &str,
    ) -> Option<UiViewSnapshot> {
        let state = self.state.lock().unwrap();
        let key = (ws.to_path_buf(), plugin_id.to_owned(), view_id.to_owned());
        state.shared.get(&key).map(|e| e.snapshot.clone())
    }

    pub(super) fn check_action_view(
        &self,
        ctx: &RequestContext,
        action: &UiAction,
        slot: &str,
    ) -> Result<(), PluginError> {
        let id = &action.identity;
        let state = self.state.lock().unwrap();
        let root = ctx.workspace_root.clone();
        let valid = if slot == "modal_form" {
            state
                .private
                .get(&(
                    root,
                    ctx.client_id,
                    id.plugin_id.clone(),
                    id.view_id.clone(),
                ))
                .is_some_and(|view| view.identity == *id)
        } else {
            id.client_id.is_none()
                && match state
                    .shared
                    .get(&(root, id.plugin_id.clone(), id.view_id.clone()))
                {
                    Some(entry) => entry.snapshot.identity == *id,
                    // 尚未发布快照时，查询接口只会返回版本为 1 的默认卡片。
                    None => {
                        id.revision == 1
                            && action.action_id == "refresh"
                            && action.form_values.is_empty()
                            && action.selected_ids.is_empty()
                    }
                }
        };
        if !valid {
            return Err(PluginError::new("PLUGIN_STALE", "插件视图不存在或已更新"));
        }
        Ok(())
    }

    /// 记录外部处理器完成的动作响应到去重表。
    pub fn complete_external_action(
        &self,
        dedup_key: UiDedupKey,
        digest: [u8; 32],
        resp: &PluginUiActionResp,
    ) {
        let mut state = self.state.lock().unwrap();
        if state.order.len() >= 128
            && let Some(old_key) = state.order.pop_front()
        {
            state.dedup.remove(&old_key);
        }
        state.order.push_back(dedup_key.clone());
        state.dedup.insert(
            dedup_key,
            CachedUiAction {
                digest,
                response: resp.clone(),
            },
        );
    }

    /// 校验 UI 动作身份、归属与幂等去重；外部插件动作交由调用方异步分发。
    pub fn prepare_action(
        &self,
        ctx: &RequestContext,
        req: &PluginUiActionReq,
    ) -> Result<PreparedUiAction, PluginError> {
        let action: UiAction = parse_action_json(&req.action_json)
            .map_err(|e| PluginError::new("UI_INVALID_ACTION", e.to_string()))?;

        let request_id = if !req.request_id.trim().is_empty() {
            req.request_id.trim()
        } else {
            action.request_id.trim()
        };
        if request_id.is_empty() {
            return Err(PluginError::new(
                "REQUEST_ID_REQUIRED",
                "UI 动作缺少 request_id",
            ));
        }

        if action.identity.workspace_id != ctx.workspace_root.to_string_lossy() {
            return Err(PluginError::new("PLUGIN_STALE", "UI 动作工作区不匹配"));
        }
        if let Some(cid) = action.identity.client_id
            && cid != ctx.client_id
        {
            return Err(PluginError::new(
                "VIEW_FORBIDDEN",
                "禁止操作其他客户端的私有视图",
            ));
        }

        if request_id.len() > 128
            || (!action.request_id.is_empty() && action.request_id != request_id)
        {
            return Err(PluginError::new("INVALID_REQUEST", "UI 请求号不一致或过长"));
        }
        let digest = sha256_bytes(
            &serde_json::to_vec(&action)
                .map_err(|e| PluginError::new("UI_INVALID_ACTION", e.to_string()))?,
        );
        let dedup_key = (
            ctx.client_id,
            ctx.user_id.clone(),
            ctx.workspace_root.clone(),
            request_id.to_owned(),
        );

        let mut state = self.state.lock().unwrap();
        if let Some(cached) = state.dedup.get(&dedup_key) {
            if cached.digest == digest {
                return Ok(PreparedUiAction::Done(cached.response.clone()));
            }
            return Err(PluginError::new(
                "REQUEST_CONFLICT",
                "同一 request_id 提交了不同的 UI 动作参数",
            ));
        }

        Self::ensure_demo_views_locked(&mut state, &ctx.workspace_root);

        if action.identity.plugin_id == BUILTIN_DEMO_PLUGIN_ID {
            let resp = Self::handle_demo_action_locked(&mut state, ctx, &action)?;
            if state.order.len() >= 128
                && let Some(key) = state.order.pop_front()
            {
                state.dedup.remove(&key);
            }
            state.order.push_back(dedup_key.clone());
            state.dedup.insert(
                dedup_key,
                CachedUiAction {
                    digest,
                    response: resp.clone(),
                },
            );
            return Ok(PreparedUiAction::Done(resp));
        }

        Ok(PreparedUiAction::External {
            action: Box::new(action),
            dedup_key,
            digest,
        })
    }

    /// 处理客户端提交的 UI 交互动作（同步入口：内置示范面板直接处理，外部插件提示需要运行时）。
    pub fn handle_action(
        &self,
        ctx: &RequestContext,
        req: &PluginUiActionReq,
    ) -> Result<PluginUiActionResp, PluginError> {
        match self.prepare_action(ctx, req)? {
            PreparedUiAction::Done(resp) => Ok(resp),
            PreparedUiAction::External { action, .. } => {
                let state = self.state.lock().unwrap();
                let key = (
                    ctx.workspace_root.clone(),
                    action.identity.plugin_id.clone(),
                    action.identity.view_id.clone(),
                );
                let Some(entry) = state.shared.get(&key) else {
                    return Err(PluginError::new(
                        "PLUGIN_STALE",
                        "目标插件视图不存在或已卸载",
                    ));
                };
                if entry.snapshot.identity != action.identity {
                    return Err(PluginError::new("PLUGIN_STALE", "插件视图实例已过期"));
                }
                Err(PluginError::new(
                    "RUNTIME_UNAVAILABLE",
                    "此插件尚未接入视图动作处理器",
                ))
            }
        }
    }

    fn handle_demo_action_locked(
        state: &mut UiHostState,
        ctx: &RequestContext,
        action: &UiAction,
    ) -> Result<PluginUiActionResp, PluginError> {
        if action.identity.instance_id != BUILTIN_DEMO_INSTANCE_ID
            || action.identity.generation != BUILTIN_DEMO_GENERATION
        {
            return Err(PluginError::new("PLUGIN_STALE", "示范面板实例身份已过期"));
        }

        let ws = ctx.workspace_root.clone();
        if matches!(action.action_id.as_str(), "submit_modal" | "close_modal") {
            let key = (
                ws.clone(),
                ctx.client_id,
                BUILTIN_DEMO_PLUGIN_ID.into(),
                DEMO_VIEW_MODAL.into(),
            );
            if state
                .private
                .get(&key)
                .is_none_or(|m| m.identity != action.identity)
            {
                return Err(PluginError::new("PLUGIN_STALE", "表单已关闭或已更新"));
            }
        } else if action.identity.view_id != DEMO_VIEW_DRAWER
            || state
                .shared
                .get(&(
                    ws.clone(),
                    BUILTIN_DEMO_PLUGIN_ID.into(),
                    DEMO_VIEW_DRAWER.into(),
                ))
                .is_none_or(|view| view.snapshot.identity != action.identity)
        {
            return Err(PluginError::new("PLUGIN_STALE", "动作与视图不匹配"));
        }
        let mut resp = PluginUiActionResp {
            accepted: true,
            snapshot_json: String::new(),
            patch_json: String::new(),
            private_modal_json: String::new(),
            private_toast_json: String::new(),
            client_effect_json: String::new(),
        };

        // 预留视图树和协议字段的空间，避免把能收下的动作变成发不出的快照。
        if action.form_values.values().any(|v| v.len() > 16 * 1024) {
            return Err(PluginError::new("UI_INVALID_ACTION", "示范面板的输入过长"));
        }
        let demo = state.demo.entry(ws.clone()).or_default();
        match action.action_id.as_str() {
            "increment" => {
                let prev_rev = demo.current_rev(DEMO_VIEW_DRAWER);
                demo.counter += 1;
                let new_counter = demo.counter;
                let new_rev = demo.bump_rev(DEMO_VIEW_DRAWER);
                let patch = UiViewPatch {
                    identity: demo_identity(&ws, DEMO_VIEW_DRAWER, new_rev, None),
                    base_revision: prev_rev,
                    ops: vec![UiPatchOp::UpdateText {
                        key: "counter_text".into(),
                        value: format!("计数：{new_counter}"),
                    }],
                };
                resp.patch_json = serde_json::to_string(&patch)
                    .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
                demo.bump_rev(DEMO_VIEW_SIDEBAR);
                demo.bump_rev(DEMO_VIEW_STATUSBAR);
                demo.bump_rev(DEMO_VIEW_TOOL_CARD);
            }
            "filter" => {
                demo.filter_query = action.form_values.get("query").cloned().unwrap_or_default();
                demo.bump_rev(DEMO_VIEW_DRAWER);
            }
            "toggle_flag" => {
                demo.strict_mode = action
                    .form_values
                    .get("strict")
                    .map(|v| v == "true" || v == "1")
                    .unwrap_or(!demo.strict_mode);
                demo.bump_rev(DEMO_VIEW_DRAWER);
            }
            "select_mode" => {
                if let Some(m) = action.form_values.get("mode")
                    && matches!(m.as_str(), "fast" | "safe")
                {
                    demo.mode = m.clone();
                    demo.bump_rev(DEMO_VIEW_DRAWER);
                    demo.bump_rev(DEMO_VIEW_SIDEBAR);
                    demo.bump_rev(DEMO_VIEW_TOOL_CARD);
                }
            }
            "open_modal" => {
                let rev = demo.bump_rev(DEMO_VIEW_MODAL);
                let toast_rev = demo.bump_rev(DEMO_VIEW_TOAST);
                let note = demo
                    .notes
                    .get(&ctx.client_id)
                    .map(String::as_str)
                    .unwrap_or_default();
                let modal = build_private_modal(&ws, ctx.client_id, rev, note);
                let toast = build_private_toast(
                    &ws,
                    ctx.client_id,
                    toast_rev,
                    "已打开私有表单",
                    SemanticTone::Accent,
                );
                state.private.insert(
                    (
                        ws.clone(),
                        ctx.client_id,
                        BUILTIN_DEMO_PLUGIN_ID.into(),
                        DEMO_VIEW_MODAL.into(),
                    ),
                    modal.clone(),
                );
                state.private.insert(
                    (
                        ws.clone(),
                        ctx.client_id,
                        BUILTIN_DEMO_PLUGIN_ID.into(),
                        DEMO_VIEW_TOAST.into(),
                    ),
                    toast.clone(),
                );
                resp.private_modal_json = serde_json::to_string(&modal)
                    .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
                resp.private_toast_json = serde_json::to_string(&toast)
                    .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
            }
            "submit_modal" => {
                let note = action
                    .form_values
                    .get("note")
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default();
                demo.notes.insert(ctx.client_id, note);
                let toast_rev = demo.bump_rev(DEMO_VIEW_TOAST);
                state.private.remove(&(
                    ws.clone(),
                    ctx.client_id,
                    BUILTIN_DEMO_PLUGIN_ID.into(),
                    DEMO_VIEW_MODAL.into(),
                ));
                let toast = build_private_toast(
                    &ws,
                    ctx.client_id,
                    toast_rev,
                    "备注已保存",
                    SemanticTone::Success,
                );
                state.private.insert(
                    (
                        ws.clone(),
                        ctx.client_id,
                        BUILTIN_DEMO_PLUGIN_ID.into(),
                        DEMO_VIEW_TOAST.into(),
                    ),
                    toast.clone(),
                );
                resp.private_toast_json = serde_json::to_string(&toast)
                    .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
            }
            "close_modal" => {
                state.private.remove(&(
                    ws.clone(),
                    ctx.client_id,
                    BUILTIN_DEMO_PLUGIN_ID.into(),
                    DEMO_VIEW_MODAL.into(),
                ));
            }
            "open_file_action" => {
                let effect = UiButtonAction::OpenFile {
                    path: "src/lib.rs".into(),
                    line: Some(1),
                };
                validate_button_action(&effect)
                    .map_err(|e| PluginError::new("UI_INVALID_ACTION", e.to_string()))?;
                resp.client_effect_json = serde_json::to_string(&effect)
                    .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
            }
            "copy_action" => {
                let effect = UiButtonAction::CopyText {
                    text: format!("counter={}", demo.counter),
                };
                resp.client_effect_json = serde_json::to_string(&effect)
                    .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
            }
            "send_agent_action" => {
                let effect = UiButtonAction::SendToAgent {
                    prompt: format!("检查当前示范面板计数 {}", demo.counter),
                };
                resp.client_effect_json = serde_json::to_string(&effect)
                    .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
            }
            "trigger_fault" => {
                demo.drawer_faulted = true;
                demo.bump_rev(DEMO_VIEW_DRAWER);
                demo.bump_rev(DEMO_VIEW_STATUSBAR);
            }
            "reload_view" => {
                demo.drawer_faulted = false;
                demo.bump_rev(DEMO_VIEW_DRAWER);
                demo.bump_rev(DEMO_VIEW_STATUSBAR);
            }
            other => {
                return Err(PluginError::new(
                    "UI_UNKNOWN_ACTION",
                    format!("未知的示范面板动作：{other}"),
                ));
            }
        }

        let demo = state.demo.entry(ws.clone()).or_default();
        let drawer = build_demo_drawer(&ws, demo);
        let sidebar = build_demo_sidebar(&ws, demo);
        let statusbar = build_demo_statusbar(&ws, demo);
        let tool_card = build_demo_tool_card(&ws, demo);
        let now = now_unix_ms();

        for snap in [&drawer, &sidebar, &statusbar, &tool_card] {
            let key = (
                ws.clone(),
                snap.identity.plugin_id.clone(),
                snap.identity.view_id.clone(),
            );
            state.shared.insert(
                key,
                SharedViewEntry {
                    snapshot: snap.clone(),
                    last_push_ms: now,
                },
            );
        }

        resp.snapshot_json = serde_json::to_string(&drawer)
            .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?;
        Ok(resp)
    }
}
