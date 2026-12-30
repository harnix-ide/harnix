//! 第一方 SVN 插件的声明式 UI 视图、面板命令与 Agent 工具处理器。

use std::path::Path;
use std::sync::atomic::AtomicBool;

use harnix_plugin::ui::{
    DiffLineKind, SemanticTone, StackDirection, UiAction, UiButtonAction, UiDiffLine, UiNode,
    UiPrimitive, UiSelectOption, UiSlot, UiTableColumn, UiTableRow, UiViewIdentity, UiViewSnapshot,
    validate_snapshot,
};
use serde_json::{Value, json};

use super::svn::{
    SvnBackend, SvnDiffLineKind, SvnError, SvnFileDiff, SvnInfo, SvnLogEntry, SvnProbeInfo,
    SvnService, SvnStatusEntry, install_guide_message,
};

pub const SVN_PLUGIN_ID: &str = "harnix.svn";
pub const SVN_PANEL_VIEW_ID: &str = "svn.panel";
pub const SVN_BRANCH_VIEW_ID: &str = "svn.branch";

const MAX_DIFF_LINES: usize = 300;
const MAX_DIFF_LINE_CHARS: usize = 512;
const MAX_TEXT_CHARS: usize = 2048;
const MAX_LOG_MSG_CHARS: usize = 256;
const MAX_TABLE_ROWS: usize = 200;

fn clip_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let clipped: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{clipped}…")
    } else {
        clipped
    }
}

/// 单个 L3 插件进程内保存的 SVN 视图会话状态。
#[derive(Debug, Default)]
pub struct SvnUiSession {
    pub rev: u64,
    pub probe: Option<SvnProbeInfo>,
    pub info: Option<SvnInfo>,
    pub entries: Vec<SvnStatusEntry>,
    pub diff_files: Vec<SvnFileDiff>,
    pub log_entries: Vec<SvnLogEntry>,
    pub target_path: String,
    pub dst_path: String,
    pub commit_message: String,
    pub resolve_accept: String,
    pub binary_missing: bool,
    pub last_outcome_unknown: bool,
    pub notice: String,
    pub error: String,
}

impl SvnUiSession {
    fn next_rev(&mut self, incoming: u64) -> u64 {
        self.rev = self.rev.max(incoming).saturating_add(1);
        self.rev
    }

    fn effective_accept(&self) -> &str {
        if self.resolve_accept.trim().is_empty() {
            "working"
        } else {
            self.resolve_accept.trim()
        }
    }
}

fn target_paths(action: &UiAction, session: &SvnUiSession) -> Vec<String> {
    if !action.selected_ids.is_empty() {
        return action
            .selected_ids
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
    }
    let path = action
        .form_values
        .get("target_path")
        .map(String::as_str)
        .unwrap_or(session.target_path.as_str())
        .trim();
    if path.is_empty() {
        Vec::new()
    } else {
        vec![path.to_owned()]
    }
}

fn sync_form_fields(session: &mut SvnUiSession, action: &UiAction) {
    if let Some(v) = action.form_values.get("target_path") {
        session.target_path = v.trim().to_owned();
    }
    if let Some(v) = action.form_values.get("dst_path") {
        session.dst_path = v.trim().to_owned();
    }
    if let Some(v) = action.form_values.get("commit_message") {
        session.commit_message = v.clone();
    }
    if let Some(v) = action.form_values.get("resolve_accept") {
        let trimmed = v.trim();
        if matches!(trimmed, "working" | "base" | "mine-full" | "theirs-full") {
            session.resolve_accept = trimmed.to_owned();
        }
    }
}

fn record_error(session: &mut SvnUiSession, err: &SvnError) {
    session.notice.clear();
    match err {
        SvnError::BinaryMissing(msg) => {
            session.binary_missing = true;
            session.last_outcome_unknown = false;
            session.error = msg.clone();
        }
        SvnError::OutcomeUnknown(msg) => {
            session.last_outcome_unknown = true;
            session.error = format!("操作结果未知，禁止自动重试，请点击刷新状态核对：{msg}");
        }
        other => {
            session.last_outcome_unknown = false;
            session.error = other.to_string();
        }
    }
}

fn refresh_snapshot_data<B: SvnBackend>(
    svc: &SvnService<B>,
    ws: &Path,
    session: &mut SvnUiSession,
    cancel: Option<&AtomicBool>,
) {
    match svc.probe() {
        Ok(probe) => {
            session.binary_missing = false;
            session.probe = Some(probe);
        }
        Err(err) => {
            record_error(session, &err);
            return;
        }
    }
    if let Ok(info) = svc.dispatch_with_cancel(ws, "svn.info", &json!({}), cancel)
        && let Ok(parsed) = serde_json::from_str::<SvnInfo>(&info.0)
    {
        session.info = Some(parsed);
    }
    match svc.dispatch_with_cancel(ws, "svn.status", &json!({}), cancel) {
        Ok((raw, _)) => {
            if let Ok(val) = serde_json::from_str::<Value>(&raw)
                && let Some(entries_val) = val.get("entries")
                && let Ok(entries) =
                    serde_json::from_value::<Vec<SvnStatusEntry>>(entries_val.clone())
            {
                session.entries = entries;
            }
            session.last_outcome_unknown = false;
            session.error.clear();
            session.notice = format!("状态已刷新，共 {} 项变更", session.entries.len());
        }
        Err(err) => record_error(session, &err),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_write_result<B: SvnBackend>(
    svc: &SvnService<B>,
    ws: &Path,
    session: &mut SvnUiSession,
    action_label: &str,
    res: Result<(String, Option<Vec<u8>>), SvnError>,
    refresh_info: bool,
    clear_commit_msg: bool,
    cancel: Option<&AtomicBool>,
) {
    match res {
        Ok((raw, _)) => {
            if let Ok(val) = serde_json::from_str::<Value>(&raw)
                && let Some(verified) = val.get("verified_status")
                && let Ok(entries) = serde_json::from_value::<Vec<SvnStatusEntry>>(verified.clone())
            {
                session.entries = entries;
            }
            if refresh_info
                && let Ok((info_raw, _)) =
                    svc.dispatch_with_cancel(ws, "svn.info", &json!({}), cancel)
                && let Ok(info) = serde_json::from_str::<SvnInfo>(&info_raw)
            {
                session.info = Some(info);
            }
            if clear_commit_msg {
                session.commit_message.clear();
            }
            session.binary_missing = false;
            session.last_outcome_unknown = false;
            session.error.clear();
            session.notice = format!(
                "{action_label} 已完成并核对状态（剩余 {} 项变更）",
                session.entries.len()
            );
        }
        Err(err) => record_error(session, &err),
    }
}

/// 处理来自 `views.on_ui_action` 的 SVN 声明式视图动作，并返回主面板与状态栏快照。
pub fn handle_ui_action<B: SvnBackend>(
    svc: &SvnService<B>,
    ws: &Path,
    session: &mut SvnUiSession,
    action: &UiAction,
    cancel: Option<&AtomicBool>,
) -> Result<Value, SvnError> {
    sync_form_fields(session, action);
    match action.action_id.as_str() {
        "refresh" | "status" => {
            refresh_snapshot_data(svc, ws, session, cancel);
        }
        "probe" => match svc.probe() {
            Ok(probe) => {
                session.binary_missing = false;
                session.last_outcome_unknown = false;
                session.error.clear();
                session.notice = format!("已检测到 {} ({})", probe.binary, probe.version_line);
                session.probe = Some(probe);
            }
            Err(err) => record_error(session, &err),
        },
        "diff" => {
            let paths = target_paths(action, session);
            let params = match paths.first() {
                Some(p) => json!({ "target": p }),
                None => json!({}),
            };
            match svc.dispatch_with_cancel(ws, "svn.diff", &params, cancel) {
                Ok((raw, _)) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&raw)
                        && let Some(files_val) = val.get("files")
                        && let Ok(files) =
                            serde_json::from_value::<Vec<SvnFileDiff>>(files_val.clone())
                    {
                        session.diff_files = files;
                    }
                    session.binary_missing = false;
                    session.last_outcome_unknown = false;
                    session.error.clear();
                    session.notice = format!("已加载 {} 个文件差异", session.diff_files.len());
                }
                Err(err) => record_error(session, &err),
            }
        }
        "log" => {
            let paths = target_paths(action, session);
            let mut params = json!({ "limit": 20 });
            if let Some(p) = paths.first() {
                params["target"] = json!(p);
            }
            match svc.dispatch_with_cancel(ws, "svn.log", &params, cancel) {
                Ok((raw, _)) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&raw)
                        && let Some(entries_val) = val.get("entries")
                        && let Ok(entries) =
                            serde_json::from_value::<Vec<SvnLogEntry>>(entries_val.clone())
                    {
                        session.log_entries = entries;
                    }
                    session.binary_missing = false;
                    session.last_outcome_unknown = false;
                    session.error.clear();
                    session.notice = format!("已加载 {} 条提交记录", session.log_entries.len());
                }
                Err(err) => record_error(session, &err),
            }
        }
        "update" => {
            let paths = target_paths(action, session);
            let res =
                svc.dispatch_with_cancel(ws, "svn.update", &json!({ "paths": paths }), cancel);
            apply_write_result(svc, ws, session, "更新", res, true, false, cancel);
        }
        "commit" => {
            let message = session.commit_message.trim().to_owned();
            if message.is_empty() {
                session.notice.clear();
                session.error = "请先填写提交说明".into();
            } else {
                let paths = target_paths(action, session);
                let res = svc.dispatch_with_cancel(
                    ws,
                    "svn.commit",
                    &json!({ "message": message, "paths": paths }),
                    cancel,
                );
                apply_write_result(svc, ws, session, "提交", res, true, true, cancel);
            }
        }
        "add" => {
            let paths = target_paths(action, session);
            let res = svc.dispatch_with_cancel(ws, "svn.add", &json!({ "paths": paths }), cancel);
            apply_write_result(svc, ws, session, "添加", res, false, false, cancel);
        }
        "revert" => {
            let paths = target_paths(action, session);
            let res =
                svc.dispatch_with_cancel(ws, "svn.revert", &json!({ "paths": paths }), cancel);
            apply_write_result(svc, ws, session, "还原", res, false, false, cancel);
        }
        "delete" => {
            let paths = target_paths(action, session);
            let res =
                svc.dispatch_with_cancel(ws, "svn.delete", &json!({ "paths": paths }), cancel);
            apply_write_result(svc, ws, session, "删除", res, false, false, cancel);
        }
        "resolve" => {
            let paths = target_paths(action, session);
            let accept = session.effective_accept().to_owned();
            let res = svc.dispatch_with_cancel(
                ws,
                "svn.resolve",
                &json!({ "accept": accept, "paths": paths }),
                cancel,
            );
            apply_write_result(svc, ws, session, "解决冲突", res, false, false, cancel);
        }
        "move" => {
            let src = target_paths(action, session)
                .into_iter()
                .next()
                .unwrap_or_default();
            let dst = session.dst_path.trim().to_owned();
            let res = svc.dispatch_with_cancel(
                ws,
                "svn.move",
                &json!({ "src": src, "dst": dst }),
                cancel,
            );
            apply_write_result(svc, ws, session, "移动", res, false, false, cancel);
        }
        "select_mode" => {
            session.notice = format!("冲突策略已切换为 {}", session.effective_accept());
        }
        "cancel" => {
            session.notice = "当前没有正在运行的 SVN 操作".into();
        }
        "filter" => {}
        other => {
            return Err(SvnError::InvalidArgument(format!(
                "不支持的 SVN 视图动作：{other}"
            )));
        }
    }

    let rev = session.next_rev(action.identity.revision);
    let panel = build_panel_snapshot(&action.identity, rev, session);
    let branch = build_branch_snapshot(&action.identity, rev, session);
    validate_snapshot(&panel).map_err(|e| SvnError::InvalidArgument(e.to_string()))?;
    validate_snapshot(&branch).map_err(|e| SvnError::InvalidArgument(e.to_string()))?;
    let snapshot_json =
        serde_json::to_string(&panel).map_err(|e| SvnError::InvalidArgument(e.to_string()))?;
    let branch_json =
        serde_json::to_string(&branch).map_err(|e| SvnError::InvalidArgument(e.to_string()))?;
    Ok(json!({
        "snapshot_json": snapshot_json,
        "extra_snapshots_json": [branch_json],
    }))
}

fn btn(key: &str, label: &str, action_id: &str, tone: SemanticTone) -> UiNode {
    UiNode {
        key: key.into(),
        visible: true,
        primitive: UiPrimitive::Button {
            label: label.into(),
            action_id: action_id.into(),
            tone,
            disabled: false,
            semantics: UiButtonAction::Emit,
        },
    }
}

fn status_tone(item: &str) -> SemanticTone {
    match item {
        "modified" | "replaced" => SemanticTone::Warning,
        "added" => SemanticTone::Success,
        "deleted" | "missing" | "conflicted" => SemanticTone::Danger,
        _ => SemanticTone::Muted,
    }
}

/// 构造 `drawer_tab:svn.panel` 声明式快照。
pub fn build_panel_snapshot(
    base: &UiViewIdentity,
    rev: u64,
    session: &SvnUiSession,
) -> UiViewSnapshot {
    let mut children = Vec::new();

    if session.binary_missing {
        children.push(UiNode {
            key: "svn_install_guide".into(),
            visible: true,
            primitive: UiPrimitive::Card {
                title: Some("未检测到系统 svn 命令".into()),
                tone: SemanticTone::Warning,
                children: vec![
                    UiNode {
                        key: "svn_install_text".into(),
                        visible: true,
                        primitive: UiPrimitive::Text {
                            value: install_guide_message(),
                            tone: SemanticTone::Primary,
                            bold: false,
                        },
                    },
                    btn(
                        "svn_probe_retry",
                        "重新检测 svn",
                        "probe",
                        SemanticTone::Accent,
                    ),
                ],
            },
        });
    }

    if !session.error.is_empty() && !session.binary_missing {
        children.push(UiNode {
            key: "svn_error_card".into(),
            visible: true,
            primitive: UiPrimitive::Card {
                title: Some(if session.last_outcome_unknown {
                    "操作结果未知（禁止自动重试）".into()
                } else {
                    "SVN 操作失败".into()
                }),
                tone: SemanticTone::Danger,
                children: vec![UiNode {
                    key: "svn_error_text".into(),
                    visible: true,
                    primitive: UiPrimitive::Text {
                        value: clip_chars(&session.error, MAX_TEXT_CHARS),
                        tone: SemanticTone::Danger,
                        bold: false,
                    },
                }],
            },
        });
    }

    let summary_text = match &session.info {
        Some(info) => format!("修订 r{} · {}", info.revision, info.url),
        None => "点击「刷新」读取 SVN 工作副本状态".into(),
    };
    let mut summary_children = vec![UiNode {
        key: "svn_summary_text".into(),
        visible: true,
        primitive: UiPrimitive::Text {
            value: summary_text,
            tone: SemanticTone::Primary,
            bold: true,
        },
    }];
    if let Some(probe) = &session.probe {
        summary_children.push(UiNode {
            key: "svn_probe_badge".into(),
            visible: true,
            primitive: UiPrimitive::Badge {
                label: format!("svn {}", probe.version_line),
                tone: SemanticTone::Muted,
            },
        });
    }
    if !session.notice.is_empty() {
        summary_children.push(UiNode {
            key: "svn_notice_text".into(),
            visible: true,
            primitive: UiPrimitive::Text {
                value: clip_chars(&session.notice, MAX_TEXT_CHARS),
                tone: SemanticTone::Success,
                bold: false,
            },
        });
    }
    children.push(UiNode {
        key: "svn_summary_card".into(),
        visible: true,
        primitive: UiPrimitive::Card {
            title: Some("SVN 工作副本".into()),
            tone: SemanticTone::Muted,
            children: summary_children,
        },
    });

    children.push(UiNode {
        key: "svn_toolbar".into(),
        visible: true,
        primitive: UiPrimitive::Stack {
            direction: StackDirection::Horizontal,
            gap: 6,
            children: vec![
                btn("svn_btn_refresh", "刷新", "refresh", SemanticTone::Accent),
                btn("svn_btn_diff", "差异", "diff", SemanticTone::Primary),
                btn("svn_btn_log", "日志", "log", SemanticTone::Primary),
                btn("svn_btn_update", "更新", "update", SemanticTone::Primary),
                btn("svn_btn_probe", "检测环境", "probe", SemanticTone::Muted),
                btn("svn_btn_cancel", "取消", "cancel", SemanticTone::Warning),
            ],
        },
    });

    let status_rows: Vec<UiTableRow> = session
        .entries
        .iter()
        .take(MAX_TABLE_ROWS)
        .map(|entry| UiTableRow {
            id: entry.path.clone(),
            cells: vec![
                entry.item.clone(),
                entry.path.clone(),
                entry.revision.clone().unwrap_or_else(|| "-".into()),
            ],
            tone: status_tone(&entry.item),
        })
        .collect();
    children.push(UiNode {
        key: "svn_status_card".into(),
        visible: true,
        primitive: UiPrimitive::Card {
            title: Some(format!("变更状态 ({})", session.entries.len())),
            tone: SemanticTone::Muted,
            children: vec![UiNode {
                key: "svn_status_table".into(),
                visible: true,
                primitive: UiPrimitive::Table {
                    columns: vec![
                        UiTableColumn {
                            id: "item".into(),
                            title: "状态".into(),
                        },
                        UiTableColumn {
                            id: "path".into(),
                            title: "路径".into(),
                        },
                        UiTableColumn {
                            id: "rev".into(),
                            title: "修订".into(),
                        },
                    ],
                    rows: status_rows,
                    selected_id: (!session.target_path.is_empty())
                        .then(|| session.target_path.clone()),
                },
            }],
        },
    });

    children.push(UiNode {
        key: "svn_ops_card".into(),
        visible: true,
        primitive: UiPrimitive::Card {
            title: Some("文件与冲突操作".into()),
            tone: SemanticTone::Muted,
            children: vec![
                UiNode {
                    key: "svn_target_input".into(),
                    visible: true,
                    primitive: UiPrimitive::Input {
                        name: "target_path".into(),
                        value: session.target_path.clone(),
                        placeholder: "相对路径（如 src/lib.rs）".into(),
                        search_debounce: false,
                        disabled: false,
                    },
                },
                UiNode {
                    key: "svn_dst_input".into(),
                    visible: true,
                    primitive: UiPrimitive::Input {
                        name: "dst_path".into(),
                        value: session.dst_path.clone(),
                        placeholder: "移动目标路径（仅 move 使用）".into(),
                        search_debounce: false,
                        disabled: false,
                    },
                },
                UiNode {
                    key: "svn_resolve_select".into(),
                    visible: true,
                    primitive: UiPrimitive::Select {
                        name: "resolve_accept".into(),
                        label: "冲突策略".into(),
                        value: session.effective_accept().into(),
                        options: vec![
                            UiSelectOption {
                                value: "working".into(),
                                label: "working".into(),
                            },
                            UiSelectOption {
                                value: "base".into(),
                                label: "base".into(),
                            },
                            UiSelectOption {
                                value: "mine-full".into(),
                                label: "mine-full".into(),
                            },
                            UiSelectOption {
                                value: "theirs-full".into(),
                                label: "theirs-full".into(),
                            },
                        ],
                        disabled: false,
                    },
                },
                UiNode {
                    key: "svn_file_btns".into(),
                    visible: true,
                    primitive: UiPrimitive::Stack {
                        direction: StackDirection::Horizontal,
                        gap: 6,
                        children: vec![
                            btn("svn_btn_add", "添加", "add", SemanticTone::Success),
                            btn("svn_btn_revert", "还原", "revert", SemanticTone::Warning),
                            btn(
                                "svn_btn_resolve",
                                "解决冲突",
                                "resolve",
                                SemanticTone::Accent,
                            ),
                            btn("svn_btn_delete", "删除", "delete", SemanticTone::Danger),
                            btn("svn_btn_move", "移动", "move", SemanticTone::Primary),
                        ],
                    },
                },
            ],
        },
    });

    children.push(UiNode {
        key: "svn_commit_card".into(),
        visible: true,
        primitive: UiPrimitive::Card {
            title: Some("提交变更".into()),
            tone: SemanticTone::Muted,
            children: vec![
                UiNode {
                    key: "svn_commit_input".into(),
                    visible: true,
                    primitive: UiPrimitive::Input {
                        name: "commit_message".into(),
                        value: session.commit_message.clone(),
                        placeholder: "输入 SVN 提交说明".into(),
                        search_debounce: false,
                        disabled: false,
                    },
                },
                btn("svn_btn_commit", "提交 SVN", "commit", SemanticTone::Accent),
            ],
        },
    });

    if !session.diff_files.is_empty() {
        let mut diff_lines = Vec::new();
        for file in &session.diff_files {
            if diff_lines.len() >= MAX_DIFF_LINES {
                break;
            }
            diff_lines.push(UiDiffLine {
                kind: DiffLineKind::Context,
                old_line: None,
                new_line: None,
                text: format!("=== {} ===", file.path),
            });
            if file.is_binary {
                diff_lines.push(UiDiffLine {
                    kind: DiffLineKind::Context,
                    old_line: None,
                    new_line: None,
                    text: "[二进制文件]".into(),
                });
            }
            for prop in &file.property_changes {
                if diff_lines.len() >= MAX_DIFF_LINES {
                    break;
                }
                diff_lines.push(UiDiffLine {
                    kind: DiffLineKind::Context,
                    old_line: None,
                    new_line: None,
                    text: format!("[属性] {prop}"),
                });
            }
            for line in &file.lines {
                if diff_lines.len() >= MAX_DIFF_LINES {
                    break;
                }
                diff_lines.push(UiDiffLine {
                    kind: match line.kind {
                        SvnDiffLineKind::Context => DiffLineKind::Context,
                        SvnDiffLineKind::Added => DiffLineKind::Added,
                        SvnDiffLineKind::Removed => DiffLineKind::Removed,
                    },
                    old_line: line.old_line,
                    new_line: line.new_line,
                    text: clip_chars(&line.text, MAX_DIFF_LINE_CHARS),
                });
            }
        }
        children.push(UiNode {
            key: "svn_diff_card".into(),
            visible: true,
            primitive: UiPrimitive::CodeDiff {
                title: Some(format!("SVN 差异 ({} 个文件)", session.diff_files.len())),
                lines: diff_lines,
            },
        });
    }

    if !session.log_entries.is_empty() {
        let rows: Vec<UiTableRow> = session
            .log_entries
            .iter()
            .take(50)
            .map(|entry| UiTableRow {
                id: format!("r{}", entry.revision),
                cells: vec![
                    format!("r{}", entry.revision),
                    entry.author.clone(),
                    clip_chars(
                        entry.msg.lines().next().unwrap_or_default(),
                        MAX_LOG_MSG_CHARS,
                    ),
                ],
                tone: SemanticTone::Primary,
            })
            .collect();
        children.push(UiNode {
            key: "svn_log_card".into(),
            visible: true,
            primitive: UiPrimitive::Card {
                title: Some(format!("提交日志 ({})", session.log_entries.len())),
                tone: SemanticTone::Muted,
                children: vec![UiNode {
                    key: "svn_log_table".into(),
                    visible: true,
                    primitive: UiPrimitive::Table {
                        columns: vec![
                            UiTableColumn {
                                id: "rev".into(),
                                title: "修订".into(),
                            },
                            UiTableColumn {
                                id: "author".into(),
                                title: "作者".into(),
                            },
                            UiTableColumn {
                                id: "msg".into(),
                                title: "说明".into(),
                            },
                        ],
                        rows,
                        selected_id: None,
                    },
                }],
            },
        });
    }

    UiViewSnapshot {
        identity: UiViewIdentity {
            workspace_id: base.workspace_id.clone(),
            plugin_id: SVN_PLUGIN_ID.into(),
            instance_id: base.instance_id.clone(),
            generation: base.generation,
            view_id: SVN_PANEL_VIEW_ID.into(),
            revision: rev,
            client_id: None,
        },
        slot: UiSlot::DrawerTab,
        title: "SVN".into(),
        degraded: None,
        root: UiNode {
            key: "svn_root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 8,
                children,
            },
        },
    }
}

/// 构造 `statusbar_item:svn.branch` 声明式快照（不超过 16 个字符）。
pub fn build_branch_snapshot(
    base: &UiViewIdentity,
    rev: u64,
    session: &SvnUiSession,
) -> UiViewSnapshot {
    let (label, tone) = if session.binary_missing {
        ("SVN 未安装".into(), SemanticTone::Warning)
    } else if session.last_outcome_unknown {
        ("SVN 未知".into(), SemanticTone::Danger)
    } else if let Some(info) = &session.info {
        let count = session.entries.len();
        if count > 0 {
            (
                format!("SVN r{} ({count})", info.revision),
                SemanticTone::Warning,
            )
        } else {
            (format!("SVN r{}", info.revision), SemanticTone::Success)
        }
    } else {
        ("SVN".into(), SemanticTone::Muted)
    };
    let clipped: String = label.chars().take(16).collect();
    UiViewSnapshot {
        identity: UiViewIdentity {
            workspace_id: base.workspace_id.clone(),
            plugin_id: SVN_PLUGIN_ID.into(),
            instance_id: base.instance_id.clone(),
            generation: base.generation,
            view_id: SVN_BRANCH_VIEW_ID.into(),
            revision: rev,
            client_id: None,
        },
        slot: UiSlot::StatusbarItem,
        title: "SVN 状态".into(),
        degraded: None,
        root: UiNode {
            key: "svn_branch_badge".into(),
            visible: true,
            primitive: UiPrimitive::Badge {
                label: clipped,
                tone,
            },
        },
    }
}

/// 处理 `commands.run_command` 回调。
pub fn handle_command<B: SvnBackend>(
    svc: &SvnService<B>,
    ws: &Path,
    command_id: &str,
    args: &Value,
    cancel: Option<&AtomicBool>,
) -> Result<(String, Option<Vec<u8>>), SvnError> {
    let method = if command_id.starts_with("svn.") {
        command_id.to_owned()
    } else {
        format!("svn.{command_id}")
    };
    let params = if args.is_object() {
        args.clone()
    } else {
        json!({})
    };
    svc.dispatch_with_cancel(ws, &method, &params, cancel)
}

/// 处理 `tools.invoke_tool` 回调（供 Agent 调用只读 SVN 工具）。
pub fn handle_tool<B: SvnBackend>(
    svc: &SvnService<B>,
    ws: &Path,
    name: &str,
    arguments_json: &str,
    cancel: Option<&AtomicBool>,
) -> Value {
    let params: Value = match serde_json::from_str::<Value>(arguments_json) {
        Ok(v) if v.is_object() => v,
        _ => json!({}),
    };
    let method = match name {
        "svn_status" => "svn.status",
        "svn_info" => "svn.info",
        "svn_diff" => "svn.diff",
        "svn_diff_summarize" => "svn.diff_summarize",
        "svn_log" => "svn.log",
        "svn_ls" => "svn.ls",
        "svn_probe" => "svn.probe",
        other => {
            return json!({
                "content": format!("未知 SVN 工具：{other}"),
                "is_error": true,
            });
        }
    };
    match svc.dispatch_with_cancel(ws, method, &params, cancel) {
        Ok((result_json, maybe_bytes)) => {
            let content = if let Some(bytes) = maybe_bytes {
                String::from_utf8_lossy(&bytes).into_owned()
            } else {
                result_json
            };
            json!({
                "content": content,
                "is_error": false,
            })
        }
        Err(err) => json!({
            "content": err.to_string(),
            "is_error": true,
        }),
    }
}
