use super::*;
use harnix_editor::{LoadedMeta, backend::decode_text_bytes, compute_sha256_hex};
use harnix_protocol::{LspCodeAction, LspCompletion, LspQueryResp, LspSignature};
use std::ops::Range;
use std::path::Component;

#[derive(PartialEq)]
struct Anchor {
    id: u64,
    path: PathBuf,
    revision: u64,
    cursor: usize,
}

impl Anchor {
    fn capture(tab: &TabDoc) -> Option<Self> {
        if tab.markdown_preview || tab.cursors.selection().is_some() || tab.cursors.all().len() != 1
        {
            return None;
        }
        Some(Self {
            id: tab.id,
            path: tab.path.clone(),
            revision: tab.doc.revision(),
            cursor: tab.cursors.primary(),
        })
    }
}

#[derive(Default)]
pub(super) struct Assist {
    ticket: u64,
    anchor: Option<Anchor>,
    automatic: bool,
    formatting: bool,
    code_action: bool,
    pub(super) items: Vec<LspCompletion>,
    pub(super) actions: Vec<LspCodeAction>,
    pub(super) signature: Option<LspSignature>,
    selected: usize,
}

impl Assist {
    pub(super) fn close(&mut self) {
        self.anchor = None;
        self.formatting = false;
        self.code_action = false;
        self.items.clear();
        self.actions.clear();
        self.signature = None;
        self.selected = 0;
    }

    pub(super) fn begin(&mut self, tab: &TabDoc, automatic: bool) -> Option<u64> {
        let ticket = self.next_ticket();
        self.anchor = Some(Anchor::capture(tab)?);
        self.automatic = automatic;
        Some(ticket)
    }

    pub(super) fn next_ticket(&mut self) -> u64 {
        self.close();
        self.ticket = self.ticket.wrapping_add(1);
        self.ticket
    }

    #[cfg(test)]
    pub(super) fn current_ticket_for_test(&self) -> u64 {
        self.ticket
    }

    fn current(&self, s: &DesktopState) -> bool {
        self.anchor.is_some()
            && s.editor_visible()
            && s.can_edit()
            && !s.preedit.is_active()
            && !s.text_inputs_focused()
            && !s.command_palette_open
            && s.dialog.is_none()
            && s.files.pending.is_none()
            && self.anchor == s.active_tab_ref().and_then(Anchor::capture)
    }
}

impl DesktopState {
    pub(super) fn start_assist(&mut self, kind: &str, automatic: bool) {
        if self.mode != AppMode::FullWorkspace
            || !self.snapshot.connected
            || self.snapshot.sftp_only
        {
            if !automatic {
                self.status_notice = self
                    .tr("请先连接工作区服务", "Connect to a workspace first")
                    .into();
            }
            return;
        }
        if !self.can_edit() || self.preedit.is_active() {
            if !automatic && !self.can_edit() {
                self.readonly_notice();
            }
            return;
        }
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(lang) = Self::lsp_language_for_path(&tab.path) else {
            if !automatic {
                self.status_notice = self
                    .tr("当前文件不支持代码提示", "No code assistance for this file")
                    .into();
            }
            return;
        };
        if tab.doc.byte_len() > 2 * 1024 * 1024 {
            if !automatic {
                self.status_notice = self
                    .tr(
                        "文件超过 2 MB，已暂停代码提示",
                        "Code assistance paused for files over 2 MB",
                    )
                    .into();
            }
            return;
        }
        let Some(ticket) = self.assist.begin(tab, automatic) else {
            if !automatic {
                self.status_notice = self
                    .tr(
                        "请使用单个光标并取消选区",
                        "Use one cursor without a selection",
                    )
                    .into();
            }
            return;
        };
        self.assist.formatting = kind == "formatting";
        self.assist.code_action = kind == "code_action";
        let pos = tab.caret_pos();
        let query = if kind == "completion" {
            let offset = tab.cursors.primary();
            let start = tab
                .doc
                .line_start_byte(pos.line as usize)
                .max(tab.doc.clamp_char_boundary(offset.saturating_sub(512)));
            let line = tab.doc.slice_string(start..offset);
            line.rsplit(|ch: char| !ch.is_alphanumeric() && ch != '_')
                .next()
                .unwrap_or_default()
                .to_owned()
        } else {
            String::new()
        };
        let req = LspQueryReq {
            workspace_root: self.workspace_root_str(),
            language: lang.into(),
            kind: kind.into(),
            file_path: tab.path.to_string_lossy().into_owned(),
            line: pos.line,
            col_utf16: pos.column_utf16,
            query,
        };
        if !self.lsp_synced_tabs.contains(&tab.path) {
            self.sync_active_tab_to_lsp("open");
        }
        if let Some(client) = &self.client {
            client.request_lsp_assist(req, ticket);
        }
    }

    pub(super) fn receive_assist(
        &mut self,
        ticket: u64,
        result: Result<Box<LspQueryResp>, String>,
    ) {
        if self.rename.pending == Some(ticket) {
            self.receive_rename(result);
            return;
        }
        if ticket != self.assist.ticket || !self.assist.current(self) {
            return;
        }
        let resp = match result {
            Ok(r) => r,
            Err(message) => {
                if !self.assist.automatic {
                    self.status_notice = message;
                }
                self.assist.close();
                return;
            }
        };
        self.lsp_indexing = resp.indexing;
        self.lsp_last_ms = resp.elapsed_ms;
        if self.assist.formatting {
            self.assist.close();
            let Some(tab) = self.active_tab_mut() else {
                return;
            };
            self.status_notice = match format_document(tab, resp.edits) {
                Ok(0) => self.tr("无需格式化", "Already formatted").into(),
                Ok(_) => {
                    self.sync_active_tab_to_lsp("change");
                    self.tr("已格式化，尚未保存", "Formatted, not saved").into()
                }
                Err(_) => self
                    .tr(
                        "格式化结果无效，已保留原文",
                        "Invalid formatting edits. File unchanged.",
                    )
                    .into(),
            };
            return;
        }
        if self.assist.code_action {
            if resp.code_actions.is_empty() {
                if !self.assist.automatic {
                    self.status_notice = if resp.indexing == Some(true) {
                        self.tr("正在建立索引，请稍后再试", "Indexing, try again shortly")
                    } else {
                        self.tr(
                            "当前位置没有可用的快速修复",
                            "No quick fixes available here",
                        )
                    }
                    .into();
                }
                self.assist.close();
                return;
            }
            self.assist.actions = resp.code_actions;
            return;
        }
        if resp.completions.is_empty() && resp.signature.is_none() {
            if !self.assist.automatic {
                self.status_notice = if resp.indexing == Some(true) {
                    self.tr("正在建立索引，请稍后再试", "Indexing, try again shortly")
                } else {
                    self.tr("当前位置没有代码提示", "No suggestions here")
                }
                .into();
            }
            self.assist.close();
            return;
        }
        self.assist.items = resp.completions;
        self.assist.signature = resp.signature;
    }

    fn accept_completion(&mut self, ticket: u64, index: usize, tx: &mut Tx) {
        if ticket != self.assist.ticket || !self.assist.current(self) {
            return;
        }
        let Some(item) = self.assist.items.get(index).cloned() else {
            return;
        };
        self.assist.close();
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let pos = tab.caret_pos();
        if item.start_col_utf16 > pos.column_utf16
            || item.end_col_utf16 < pos.column_utf16
            || item.insert_text.is_empty()
            || item.insert_text.contains(['\n', '\r', '\0'])
        {
            return;
        }
        let byte = |col| tab.doc.pos_to_byte(TextPosition::new(pos.line, col));
        let (Some(start), Some(end)) = (byte(item.start_col_utf16), byte(item.end_col_utf16))
        else {
            return;
        };
        if tab
            .doc
            .replace_range(&mut tab.cursors, start..end, &item.insert_text)
        {
            tab.sync_derived();
            tab.ensure_caret_visible(lh, Some(tx));
            self.sync_active_tab_to_lsp("change");
        }
    }

    fn accept_code_action(&mut self, ticket: u64, index: usize, tx: &mut Tx) {
        if ticket != self.assist.ticket || !self.assist.current(self) {
            return;
        }
        let Some(action) = self.assist.actions.get(index).cloned() else {
            return;
        };
        self.assist.close();
        if !self.can_edit() {
            self.readonly_notice();
            return;
        }
        let Some(orig_active) = self.active_tab_ref().map(|_| self.active_tab) else {
            return;
        };
        let lh = ThemeTokens::for_kind(self.theme_kind)
            .typography
            .code_line_height;
        let plan = match self.prepare_code_action(action.edits) {
            Ok(plan) => plan,
            Err(msg) => {
                self.status_notice = msg;
                return;
            }
        };
        // 所有目标文件预检通过后再统一修改，保持每文件单步撤销且不自动写盘。
        let mut modified_tabs = Vec::new();
        let mut modified_other = false;
        for file in plan {
            let is_existing = matches!(file.target, CodeActionTarget::Open(_));
            let idx = match file.target {
                CodeActionTarget::Open(i) => i,
                CodeActionTarget::New(tab) => {
                    let mut tab = *tab;
                    self.plugins.prepare_tab(&mut tab);
                    self.tabs.push(tab);
                    self.tabs.len() - 1
                }
            };
            let tab = &mut self.tabs[idx];
            let count = tab
                .doc
                .apply_edits(&mut tab.cursors, file.edits)
                .expect("应用前已逐一检查快速修复编辑区间");
            if count > 0 {
                tab.sync_derived();
                tab.sync_horizontal_window();
                if idx == orig_active {
                    tab.ensure_caret_visible(lh, Some(tx));
                } else {
                    modified_other = true;
                }
                modified_tabs.push(idx);
            } else if !is_existing {
                // 未产生改动的未打开文件不留多余标签。
                self.tabs.pop();
            }
        }
        self.active_tab = orig_active.min(self.tabs.len().saturating_sub(1));
        for &idx in &modified_tabs {
            self.sync_tab_to_lsp(idx, "change");
        }
        let modified_count = modified_tabs.len();
        if modified_count == 0 {
            self.status_notice = self
                .tr("快速修复未产生改动", "Quick fix made no changes")
                .into();
            return;
        }
        self.checkpoint(false);
        if modified_count == 1 && !modified_other {
            self.status_notice = self
                .tr(
                    "已应用快速修复（可撤销，尚未保存）",
                    "Quick fix applied (undoable, not saved)",
                )
                .into();
        } else {
            self.status_notice = match self.locale {
                Locale::ZhCn => {
                    format!(
                        "已应用快速修复，修改 {modified_count} 个文件（可逐文件撤销，尚未保存）"
                    )
                }
                Locale::EnUs => format!(
                    "Quick fix applied to {modified_count} files (undoable per file, not saved)"
                ),
            };
        }
    }

    fn prepare_code_action(
        &self,
        edits: Vec<harnix_protocol::LspTextEdit>,
    ) -> Result<Vec<CodeActionFilePlan>, String> {
        let invalid_edit = || {
            self.tr(
                "快速修复编辑范围无效，已保留原文",
                "Invalid quick fix edits. File unchanged.",
            )
            .to_string()
        };
        if edits.is_empty() {
            return Err(invalid_edit());
        }
        let mut plan: Vec<CodeActionFilePlan> = Vec::new();
        let mut path_to_plan: HashMap<PathBuf, usize> = HashMap::new();
        for edit in edits {
            if edit.new_text.contains('\0') {
                return Err(invalid_edit());
            }
            let target = self.resolve_code_action_target(&edit.file_path)?;
            let key = match &target {
                CodeActionTarget::Open(i) => self.tabs[*i].path.clone(),
                CodeActionTarget::New(t) => t.path.clone(),
            };
            let plan_idx = if let Some(&idx) = path_to_plan.get(&key) {
                idx
            } else {
                let idx = plan.len();
                path_to_plan.insert(key, idx);
                plan.push(CodeActionFilePlan {
                    target,
                    edits: Vec::new(),
                });
                idx
            };
            let tab = match &plan[plan_idx].target {
                CodeActionTarget::Open(i) => &self.tabs[*i],
                CodeActionTarget::New(t) => t.as_ref(),
            };
            let offset = |line, col| {
                tab.doc
                    .pos_to_byte(TextPosition::new(line, col))
                    .ok_or_else(invalid_edit)
            };
            let start = offset(edit.start_line, edit.start_col_utf16)?;
            let end = offset(edit.end_line, edit.end_col_utf16)?;
            if start > end
                || end > tab.doc.byte_len()
                || tab.doc.clamp_char_boundary(start) != start
                || tab.doc.clamp_char_boundary(end) != end
            {
                return Err(invalid_edit());
            }
            plan[plan_idx].edits.push((start..end, edit.new_text));
        }
        for file in &mut plan {
            file.edits.sort_by_key(|(r, _)| (r.start, r.end));
            let mut prev_end = 0;
            for (range, _) in &file.edits {
                if range.start < prev_end {
                    return Err(invalid_edit());
                }
                prev_end = range.end;
            }
        }
        Ok(plan)
    }

    fn resolve_code_action_target(&self, raw_path: &str) -> Result<CodeActionTarget, String> {
        let invalid_path = || {
            self.tr(
                "快速修复目标不在工作区内或路径无效，已保留原文",
                "Quick fix target is outside the workspace or invalid. File unchanged.",
            )
            .to_string()
        };
        let check_open = |idx: usize| -> Result<CodeActionTarget, String> {
            let tab = &self.tabs[idx];
            if !self.can_edit_path(&tab.path) {
                return Err(self
                    .tr(
                        "快速修复目标文件为只读，未做修改",
                        "Quick fix target file is read-only. Nothing changed.",
                    )
                    .into());
            }
            if tab.conflicted || tab.saving.is_some() || tab.doc.byte_len() > 2 * 1024 * 1024 {
                return Err(self
                    .tr(
                        "快速修复目标文件正在保存、存在冲突或超过 2 MB，未做修改",
                        "Quick fix target is saving, conflicted, or over 2 MB. Nothing changed.",
                    )
                    .into());
            }
            Ok(CodeActionTarget::Open(idx))
        };
        let raw = Path::new(raw_path);
        if raw_path.is_empty() {
            return Err(invalid_path());
        }
        if let Some((idx, _)) = self
            .tabs
            .iter()
            .enumerate()
            .find(|(_, t)| t.remote_origin == self.remote && t.path == raw)
        {
            return check_open(idx);
        }
        if self.remote.is_some() {
            return Err(self
                .tr(
                    "该快速修复需修改远端未打开的文件，请先打开或交给 Agent 处理",
                    "This quick fix touches an unopened remote file. Open it or ask Agent.",
                )
                .into());
        }
        let ws_canon = self
            .workspace_root
            .canonicalize()
            .map_err(|_| invalid_path())?;
        let rel = if raw.is_absolute() {
            raw.strip_prefix(&ws_canon)
                .or_else(|_| raw.strip_prefix(&self.workspace_root))
                .map_err(|_| invalid_path())?
        } else {
            raw
        };
        if rel.as_os_str().is_empty()
            || rel
                .components()
                .any(|c| !matches!(c, Component::Normal(name) if name != ".git"))
        {
            return Err(invalid_path());
        }
        let mut cur = ws_canon.clone();
        for comp in rel.components() {
            cur.push(comp.as_os_str());
            let meta = std::fs::symlink_metadata(&cur).map_err(|_| invalid_path())?;
            if meta.file_type().is_symlink() {
                return Err(invalid_path());
            }
        }
        let target_canon = cur.canonicalize().map_err(|_| invalid_path())?;
        if target_canon != cur || !target_canon.starts_with(&ws_canon) {
            return Err(invalid_path());
        }
        if let Some((idx, _)) = self.tabs.iter().enumerate().find(|(_, t)| {
            t.remote_origin == self.remote
                && (t.path == target_canon
                    || t.path.canonicalize().ok().as_ref() == Some(&target_canon))
        }) {
            return check_open(idx);
        }
        if !self.can_edit_path(&target_canon) {
            return Err(self
                .tr(
                    "快速修复目标文件为只读，未做修改",
                    "Quick fix target file is read-only. Nothing changed.",
                )
                .into());
        }
        let meta = std::fs::metadata(&target_canon).map_err(|_| invalid_path())?;
        if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
            return Err(self
                .tr(
                    "快速修复目标文件超过 2 MB 或不是普通文件，未做修改",
                    "Quick fix target is over 2 MB or not a regular file. Nothing changed.",
                )
                .into());
        }
        let bytes =
            std::fs::read(&target_canon).map_err(|e| format!("读取快速修复目标失败: {e}"))?;
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(self
                .tr(
                    "快速修复目标文件超过 2 MB，未做修改",
                    "Quick fix target is over 2 MB. Nothing changed.",
                )
                .into());
        }
        let (text, encoding, line_ending) =
            decode_text_bytes(&bytes).map_err(|e| format!("解码快速修复目标失败: {e}"))?;
        let doc = EditorDocument::from_loaded_text(
            &text,
            LoadedMeta {
                encoding,
                line_ending,
                disk_sha256: compute_sha256_hex(&bytes),
                total_bytes: bytes.len() as u64,
            },
        );
        Ok(CodeActionTarget::New(Box::new(TabDoc::from_loaded(
            target_canon,
            doc,
        ))))
    }
}

enum CodeActionTarget {
    Open(usize),
    New(Box<TabDoc>),
}

struct CodeActionFilePlan {
    target: CodeActionTarget,
    edits: Vec<(Range<usize>, String)>,
}

fn format_document(
    tab: &mut TabDoc,
    edits: Vec<harnix_protocol::LspTextEdit>,
) -> Result<usize, &'static str> {
    let mut ranges = Vec::with_capacity(edits.len());
    for edit in edits {
        if Path::new(&edit.file_path) != tab.path || edit.new_text.contains('\0') {
            return Err("格式化目标错误");
        }
        let offset = |line, col| {
            tab.doc
                .pos_to_byte(TextPosition::new(line, col))
                .ok_or("无效的文本位置")
        };
        let start = offset(edit.start_line, edit.start_col_utf16)?;
        let end = offset(edit.end_line, edit.end_col_utf16)?;
        ranges.push((start..end, edit.new_text));
    }
    let count = tab.doc.apply_edits(&mut tab.cursors, ranges)?;
    if count > 0 {
        tab.sync_derived();
        tab.sync_horizontal_window();
    }
    Ok(count)
}

pub(super) fn key(s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.editor_visible()
        || s.text_inputs_focused()
        || s.command_palette_open
        || s.preedit.is_active()
    {
        s.assist.close();
        return false;
    }
    if ev.mods.ctrl
        && !ev.mods.alt
        && (ev.key == Key::Command(' ') || matches!(&ev.key, Key::Text(t) if t==" "))
    {
        s.start_assist(
            if ev.mods.shift {
                "signature"
            } else {
                "completion"
            },
            false,
        );
        return true;
    }
    if !s.assist.current(s) {
        s.assist.close();
        return false;
    }
    if ev.key == Key::Escape {
        s.assist.close();
        return true;
    }
    let is_actions = !s.assist.actions.is_empty();
    let count = if is_actions {
        s.assist.actions.len()
    } else {
        s.assist.items.len()
    };
    if count > 0 && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt && !ev.mods.shift {
        let selected = s.assist.selected;
        match ev.key {
            Key::Tab | Key::Enter => {
                if is_actions {
                    s.accept_code_action(s.assist.ticket, selected, tx);
                } else {
                    s.accept_completion(s.assist.ticket, selected, tx);
                }
                return true;
            }
            Key::Up | Key::Down => {
                s.assist.selected =
                    (selected + if ev.key == Key::Up { count - 1 } else { 1 }) % count;
                let prefix = if is_actions { "quickfix" } else { "completion" };
                tx.scroll_into_view(format!("{prefix}-{}", s.assist.selected));
                return true;
            }
            _ => {}
        }
    }
    s.assist.close();
    false
}

pub(super) fn view(s: &DesktopState, tab: &TabDoc, p: &Palette) -> Option<El> {
    let a = &s.assist;
    if !a.current(s) || (a.items.is_empty() && a.actions.is_empty() && a.signature.is_none()) {
        return None;
    }
    let lh = p.tokens.typography.code_line_height;
    let y = tab.caret_pos().line as f32 * lh - tab.scroll.get()[0];
    let top = if y >= 220. {
        y - 216.
    } else {
        (y + lh + 2.).max(0.)
    };
    let side_tree = p.layout.drawer > 550.
        && if p.layout.mobile {
            s.tree_mobile_open
        } else {
            s.embedded_tree_open
        };
    let editor_width = p.layout.drawer - if side_tree { s.tree_width + 1. } else { 0. };
    let card = col()
        .absolute(8., top)
        .w((editor_width - 16.).max(0.))
        .max_h(214.)
        .fill(p.panel)
        .border(1., p.border_subtle)
        .radius(12.)
        .shadow(14., 36., Color::BLACK.alpha(0.36))
        .px(4.)
        .py(4.);
    if let Some(sig) = &a.signature {
        let mut panel = card.key("signature-help").child(
            small(&sig.label, p.fg_primary)
                .wrap_anywhere()
                .px(7.)
                .py(3.),
        );
        if !sig.parameter.is_empty() {
            panel = panel.child(
                small(&sig.parameter, p.accent)
                    .key("signature-param")
                    .truncate()
                    .px(7.)
                    .py(2.),
            );
        }
        if !sig.documentation.is_empty() {
            panel = panel.child(
                hint(&sig.documentation, p.fg_secondary)
                    .key("signature-doc")
                    .px(7.)
                    .truncate(),
            );
        }
        return Some(panel);
    }
    let ticket = a.ticket;
    if !a.actions.is_empty() {
        let mut list = col()
            .key("quickfix-items")
            .w_full()
            .max_h(176.)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for (idx, action) in a.actions.iter().enumerate() {
            let mut label = col()
                .min_w(0.)
                .grow(1.)
                .child(small(&action.title, p.fg_primary).truncate());
            if !action.kind.is_empty() {
                label = label.child(hint(&action.kind, p.fg_secondary).truncate());
            }
            let mut entry = row()
                .key(format!("quickfix-{idx}"))
                .w_full()
                .px(8.)
                .py(6.)
                .gap(8.)
                .center_y()
                .radius(8.)
                .fill(if idx == a.selected {
                    p.overlay
                } else {
                    p.panel
                })
                .hover_fill(p.overlay)
                .press_fill(p.press)
                .label(action.title.clone())
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.accept_code_action(ticket, idx, tx)
                })
                .child(label);
            if action.is_preferred {
                entry = entry.child(badge(p, s.tr("首选", "Preferred"), p.safe));
            }
            list = list.child(entry);
        }
        return Some(
            card.key("quickfix-menu")
                .child(
                    hint(s.tr("快速修复", "Quick Fix"), p.fg_secondary)
                        .px(7.)
                        .py(3.),
                )
                .child(list),
        );
    }
    let mut list = col()
        .key("completion-items")
        .w_full()
        .max_h(176.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (idx, item) in a.items.iter().enumerate() {
        let mut label = col()
            .min_w(0.)
            .grow(1.)
            .child(small(&item.label, p.fg_primary).truncate());
        if !item.detail.is_empty() {
            label = label.child(hint(&item.detail, p.fg_secondary).key("detail").truncate());
        }
        let mut entry = row()
            .key(format!("completion-{idx}"))
            .w_full()
            .px(8.)
            .py(6.)
            .gap(8.)
            .center_y()
            .radius(8.)
            .fill(if idx == a.selected {
                p.overlay
            } else {
                p.panel
            })
            .hover_fill(p.overlay)
            .press_fill(p.press)
            .label(item.label.clone())
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| s.accept_completion(ticket, idx, tx))
            .child(label);
        if idx == a.selected {
            entry = entry.child(hint("Tab", p.fg_secondary).key("accept"));
        }
        list = list.child(entry);
    }
    Some(
        card.key("completion-menu")
            .child(
                hint(s.tr("代码补全", "Completions"), p.fg_secondary)
                    .px(7.)
                    .py(3.),
            )
            .child(list),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnix_protocol::LspTextEdit;

    #[test]
    fn formatting_rejects_a_wrong_path_or_split_surrogate_without_partial_changes() {
        let mut tab = TabDoc::from_loaded("a.go".into(), EditorDocument::from_text("x🦀  y"));
        let edit = |path: &str, start, end| LspTextEdit {
            file_path: path.into(),
            start_col_utf16: start,
            end_col_utf16: end,
            new_text: " ".into(),
            ..Default::default()
        };
        for invalid in [edit("other.go", 0, 1), edit("a.go", 2, 3)] {
            assert!(format_document(&mut tab, vec![edit("a.go", 3, 5), invalid]).is_err());
            assert_eq!(tab.doc.export_string(), "x🦀  y");
        }
        assert_eq!(format_document(&mut tab, vec![edit("a.go", 3, 5)]), Ok(1));
        assert_eq!(tab.doc.export_string(), "x🦀 y");
    }
}
