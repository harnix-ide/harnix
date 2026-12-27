use super::*;
use harnix_editor::{LoadedMeta, backend::decode_text_bytes, compute_sha256_hex};
use harnix_protocol::{LspQueryResp, LspRenameFile};
use std::ops::Range;
use std::path::Component;

#[derive(Default)]
pub(super) struct Rename {
    pub(super) input: TextEdit,
    pub(super) error: String,
    pub(super) pending: Option<u64>,
    old: String,
    source: (u64, u64),
    request: LspQueryReq,
    preview: Option<Box<LspQueryResp>>,
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn symbol(tab: &TabDoc) -> Option<(String, TextPosition)> {
    if tab.doc.byte_len() > 2 * 1024 * 1024
        || tab.cursors.all().len() != 1
        || tab.cursors.selection().is_some()
        || tab.markdown_preview
    {
        return None;
    }
    let line = tab.caret_pos().line as usize;
    let cursor = tab
        .cursors
        .primary()
        .min(tab.doc.line_content_end_byte(line));
    let before = tab.doc.slice_string(tab.doc.line_start_byte(line)..cursor);
    let after = tab
        .doc
        .slice_string(cursor..tab.doc.line_content_end_byte(line));
    let left = before.rsplit(|c| !name_char(c)).next()?;
    let right = after.split(|c| !name_char(c)).next()?;
    let name = format!("{left}{right}");
    if name.is_empty() || name.chars().next()?.is_numeric() {
        return None;
    }
    Some((name, tab.doc.byte_to_pos(cursor - left.len())))
}

impl DesktopState {
    pub(super) fn open_rename(&mut self, tx: Option<&mut Tx>) {
        if self.mode != AppMode::FullWorkspace
            || !self.snapshot.connected
            || self.snapshot.sftp_only
        {
            self.status_notice = self
                .tr("请先连接工作区服务", "Connect to a workspace first")
                .into();
            return;
        }
        if !self.can_edit() {
            self.readonly_notice();
            return;
        }
        if self
            .active_tab_ref()
            .is_some_and(|t| t.doc.byte_len() > 2 * 1024 * 1024)
            || self.preedit.is_active()
        {
            self.status_notice = self
                .tr(
                    "文件超过 2 MB 或输入法仍在组字",
                    "File exceeds 2 MB or composition is active",
                )
                .into();
            return;
        }
        let Some((tab, lang, (old, pos))) = self
            .active_tab_ref()
            .and_then(|tab| Some((tab, Self::lsp_language_for_path(&tab.path)?, symbol(tab)?)))
        else {
            self.status_notice = self
                .tr(
                    "请把单个光标放在要重命名的符号上",
                    "Place one cursor on a symbol",
                )
                .into();
            return;
        };
        self.rename = Rename {
            old,
            source: (tab.id, tab.doc.revision()),
            request: LspQueryReq {
                workspace_root: self.workspace_root_str(),
                language: lang.into(),
                file_path: tab.path.to_string_lossy().into_owned(),
                line: pos.line,
                col_utf16: pos.column_utf16,
                kind: "rename_preview".into(),
                query: String::new(),
            },
            ..Default::default()
        };
        self.assist.close();
        self.blur_text_inputs(None);
        self.show_tab(DrawerTab::Files);
        self.dialog = Some(conversation::Dialog::Rename);
        if let Some(tx) = tx {
            tx.focus("rename-input", true);
        }
    }

    fn rename_current(&self) -> bool {
        self.snapshot.connected
            && !self.snapshot.sftp_only
            && self.can_edit()
            && self.rename.request.workspace_root == self.workspace_root_str()
            && self.active_tab_ref().is_some_and(|tab| {
                self.rename.source == (tab.id, tab.doc.revision())
                    && tab.remote_origin == self.remote
                    && tab.path == Path::new(&self.rename.request.file_path)
                    && symbol(tab).is_some_and(|(old, pos)| {
                        old == self.rename.old
                            && pos
                                == TextPosition::new(
                                    self.rename.request.line,
                                    self.rename.request.col_utf16,
                                )
                    })
            })
    }

    fn request_rename(&mut self, tx: &mut Tx) {
        if self.rename.pending.is_some() {
            return;
        }
        let name = &self.rename.input.text;
        if name.is_empty()
            || name == &self.rename.old
            || name == "_"
            || !name.chars().all(name_char)
            || name.starts_with(char::is_numeric)
        {
            self.rename.error = self
                .tr("请输入不同的有效名称", "Enter a different valid name")
                .into();
            return;
        }
        if !self.rename_current() || self.client.is_none() {
            self.rename.error = self
                .tr(
                    "工作区或文件已变化，请重新打开重命名",
                    "Workspace or file changed. Reopen Rename.",
                )
                .into();
            return;
        }
        if self.rename.preview.is_none() {
            self.rename.request.query = name.clone();
            for idx in 0..self.tabs.len() {
                let tab = &self.tabs[idx];
                if tab.remote_origin == self.remote
                    && Self::lsp_language_for_path(&tab.path)
                        == Some(self.rename.request.language.as_str())
                    && (!self.lsp_synced_tabs.contains(&tab.path) || tab.doc.is_dirty())
                {
                    self.sync_tab_to_lsp(idx, "change");
                }
            }
        }
        self.blur_text_inputs(Some(tx));
        self.rename.error.clear();
        let ticket = self.assist.next_ticket();
        self.rename.pending = Some(ticket);
        if let Some(client) = &self.client {
            client.request_lsp_assist(self.rename.request.clone(), ticket);
        }
    }

    pub(super) fn receive_rename(&mut self, result: Result<Box<LspQueryResp>, String>) {
        self.rename.pending = None;
        if !matches!(self.dialog, Some(conversation::Dialog::Rename)) {
            self.rename = Rename::default();
            return;
        }
        if let Err(error) = result.and_then(|resp| self.finish_rename(resp)) {
            self.rename.preview = None;
            self.rename.error = error;
        }
    }

    fn finish_rename(&mut self, resp: Box<LspQueryResp>) -> Result<(), String> {
        if !self.rename_current() || resp.indexing == Some(true) {
            return Err(self
                .tr(
                    "索引或源文件已变化，请重试",
                    "Source or index changed. Try again.",
                )
                .into());
        }
        if let Some(preview) = &self.rename.preview
            && (preview.edits != resp.edits || preview.rename_files != resp.rename_files)
        {
            return Err(self
                .tr(
                    "预览后文件或修改范围已变化，未应用任何修改",
                    "Files or edits changed since the preview. Nothing applied.",
                )
                .into());
        }
        let plan = self.prepare_rename(&resp)?;
        if self.rename.preview.is_none() {
            self.rename.preview = Some(resp);
            return Ok(());
        }
        // 所有文件都检查完毕后才改缓冲区。此处到应用结束之间不再等待其他事件。
        let count = plan.len();
        for file in plan {
            let idx = match file.target {
                Target::Open(i) => i,
                Target::New(tab) => {
                    let mut tab = *tab;
                    self.plugins.prepare_tab(&mut tab);
                    self.tabs.push(tab);
                    self.tabs.len() - 1
                }
            };
            let tab = &mut self.tabs[idx];
            tab.doc
                .apply_edits(&mut tab.cursors, file.edits)
                .expect("应用前已逐一检查编辑区间");
            tab.sync_derived();
            tab.sync_horizontal_window();
            self.sync_tab_to_lsp(idx, "change");
        }
        self.checkpoint(false);
        self.dialog = None;
        self.rename = Rename::default();
        self.status_notice = match self.locale {
            Locale::ZhCn => format!("已修改 {count} 个文件，请检查后全部保存"),
            Locale::EnUs => format!("Renamed in {count} files. Review and save all."),
        };
        Ok(())
    }
}

enum Target {
    Open(usize),
    New(Box<TabDoc>),
}

struct FilePlan {
    target: Target,
    edits: Vec<(Range<usize>, String)>,
}

impl DesktopState {
    fn rename_target(&self, file: &LspRenameFile) -> Result<Target, String> {
        let rel = Path::new(&file.rel_path);
        if file.rel_path.is_empty()
            || rel
                .components()
                .any(|c| !matches!(c, Component::Normal(name) if name != ".git"))
        {
            return Err("重命名路径无效".into());
        }
        let path = if self.remote.is_some() {
            rel.to_owned()
        } else {
            let path = self
                .workspace_root
                .canonicalize()
                .map_err(|e| e.to_string())?
                .join(rel);
            if path.canonicalize().as_ref().ok() != Some(&path) {
                return Err(format!("文件不存在或路径已变化 {}", file.rel_path));
            }
            path
        };
        if !self.can_edit_path(&path) {
            return Err(format!("文件只读 {}", file.rel_path));
        }
        let disk = file
            .disk
            .as_ref()
            .filter(|d| !d.truncated && d.size_bytes <= 2 * 1024 * 1024)
            .ok_or("预览缺少完整的文件信息")?;
        if let Some((i, tab)) = self
            .tabs
            .iter()
            .enumerate()
            .find(|(_, t)| t.path == path && t.remote_origin == self.remote)
        {
            let changed = if self.remote.is_some() {
                disk.modified_ms != tab.remote_modified_ms
            } else {
                disk.sha256 != tab.doc.disk_sha256()
            };
            if changed
                || tab.saving.is_some()
                || tab.conflicted
                || tab.doc.byte_len() > 2 * 1024 * 1024
                || compute_sha256_hex(tab.doc.export_string().as_bytes()) != file.open_sha256
            {
                return Err(format!(
                    "文件已变化或正在保存，请重新预览 {}",
                    file.rel_path
                ));
            }
            return Ok(Target::Open(i));
        }
        if !file.open_sha256.is_empty()
            || disk.size_bytes != disk.content.len() as u64
            || compute_sha256_hex(&disk.content) != disk.sha256
        {
            return Err(format!("文件已变化，请重新预览 {}", file.rel_path));
        }
        let tab = if let Some(remote) = &self.remote {
            let text = std::str::from_utf8(&disk.content).map_err(|_| "远端文件不是 UTF-8 文本")?;
            TabDoc::from_remote(
                file.rel_path.clone(),
                disk.modified_ms,
                EditorDocument::from_text(text),
                remote.clone(),
            )
        } else {
            let (text, encoding, line_ending) =
                decode_text_bytes(&disk.content).map_err(|e| e.to_string())?;
            let doc = EditorDocument::from_loaded_text(
                &text,
                LoadedMeta {
                    encoding,
                    line_ending,
                    disk_sha256: disk.sha256.clone(),
                    total_bytes: disk.size_bytes,
                },
            );
            TabDoc::from_loaded(path, doc)
        };
        Ok(Target::New(Box::new(tab)))
    }

    fn prepare_rename(&self, resp: &LspQueryResp) -> Result<Vec<FilePlan>, String> {
        if resp.edits.is_empty() {
            return Err(self
                .tr("此处没有可重命名的符号", "No symbol to rename here")
                .into());
        }
        let invalid = self.tr(
            "重命名结果与当前文本不符，未做修改",
            "Rename does not match the current text. Nothing changed.",
        );
        let mut plan = Vec::with_capacity(resp.rename_files.len());
        let mut remaining = resp.edits.iter().peekable();
        let mut paths = HashSet::new();
        let mut source_found = false;
        for file in &resp.rename_files {
            let target = self.rename_target(file)?;
            let tab = match &target {
                Target::Open(i) => &self.tabs[*i],
                Target::New(t) => t.as_ref(),
            };
            if !paths.insert(tab.path.clone()) {
                return Err(invalid.into());
            }
            let mut edits = Vec::new();
            let mut previous = 0;
            while let Some(edit) = remaining.next_if(|e| e.file_path == file.rel_path) {
                let start = tab
                    .doc
                    .pos_to_byte(TextPosition::new(edit.start_line, edit.start_col_utf16))
                    .ok_or(invalid)?;
                let end = tab
                    .doc
                    .pos_to_byte(TextPosition::new(edit.end_line, edit.end_col_utf16))
                    .ok_or(invalid)?;
                if start < previous
                    || start >= end
                    || edit.new_text != self.rename.request.query
                    || tab.doc.slice_string(start..end) != self.rename.old
                {
                    return Err(invalid.into());
                }
                source_found |= tab.id == self.rename.source.0
                    && edit.start_line == self.rename.request.line
                    && edit.start_col_utf16 == self.rename.request.col_utf16;
                previous = end;
                edits.push((start..end, edit.new_text.clone()));
            }
            if edits.is_empty() {
                return Err(invalid.into());
            }
            plan.push(FilePlan { target, edits });
        }
        if !source_found || remaining.next().is_some() {
            return Err(invalid.into());
        }
        Ok(plan)
    }
}

fn cancel(s: &mut DesktopState, tx: &mut Tx) {
    s.blur_text_inputs(Some(tx));
    s.dialog = None;
    s.rename = Rename::default();
}

pub(super) fn key(s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => cancel(s, tx),
        Key::Enter if s.rename.preview.is_none() => s.request_rename(tx),
        _ => return s.rename.pending.is_some() || s.rename.preview.is_some(),
    }
    true
}

pub(super) fn view(s: &DesktopState, p: &Palette) -> El {
    let r = &s.rename;
    let mut body = col().w_full().gap(10.).child(
        small(
            format!("{}  {}", s.tr("重命名符号", "Rename Symbol"), r.old),
            p.fg_primary,
        )
        .wrap(),
    );
    let mut actions = row()
        .key("rename-actions")
        .w_full()
        .center_y()
        .gap(8.)
        .child(el().grow(1.))
        .child(files::button(p, "rename-cancel", s.tr("取消", "Cancel")).on_press(cancel));
    if let Some(preview) = &r.preview {
        let files = preview.rename_files.len();
        let count = preview.edits.len();
        body = body
            .child(
                small(format!("{} → {}", r.old, r.request.query), p.accent)
                    .key("rename-summary")
                    .wrap(),
            )
            .child(
                hint(
                    match s.locale {
                        Locale::ZhCn => {
                            format!("{files} 个文件，共 {count} 处。应用后需手动保存。")
                        }
                        Locale::EnUs => format!(
                            "{count} changes in {files} files. Save manually after applying."
                        ),
                    },
                    p.fg_secondary,
                )
                .key("rename-count")
                .wrap(),
            );
        let height = (files as f32 * 48.).min(260.);
        let mut list = col()
            .key("rename-changes")
            .w_full()
            .min_h(height)
            .h(height)
            .gap(6.)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        let mut edits = preview.edits.iter().peekable();
        for (i, file) in preview.rename_files.iter().enumerate() {
            let mut lines = Vec::new();
            while let Some(e) = edits.next_if(|e| e.file_path == file.rel_path) {
                lines.push(format!("{}:{}", e.start_line + 1, e.start_col_utf16 + 1));
            }
            list = list.child(
                col()
                    .key(format!("rename-file-{i}"))
                    .w_full()
                    .gap(2.)
                    .child(small(&file.rel_path, p.fg_primary).wrap())
                    .child(hint(lines.join("  ·  "), p.fg_muted).wrap()),
            );
        }
        body = body.child(list);
        if r.pending.is_none() {
            actions = actions
                .child(
                    files::button(p, "rename-back", s.tr("修改名称", "Edit name")).on_press(
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.rename.preview = None;
                            tx.focus("rename-input", true);
                        },
                    ),
                )
                .child(
                    primary(p, s.tr("应用修改", "Apply changes"))
                        .key("rename-apply")
                        .on_press(DesktopState::request_rename),
                );
        }
    } else if r.pending.is_none() {
        body = body.child(
            row()
                .key("rename-field")
                .w_full()
                .h(36.)
                .px(10.)
                .radius(10.)
                .border(1., p.border_subtle)
                .fill(p.canvas)
                .child(
                    single_line_field(
                        &r.input,
                        ui_text(13., 400., 20.),
                        "rename-input",
                        s.tr("新名称", "New name"),
                        p,
                        |s| &mut s.rename.input,
                    )
                    .on_input_key(key),
                ),
        );
        actions = actions.child(
            primary(p, s.tr("预览修改", "Preview changes"))
                .key("rename-preview")
                .on_press(DesktopState::request_rename),
        );
    }
    if r.pending.is_some() {
        body = body.child(
            hint(s.tr("正在核对修改…", "Checking changes…"), p.fg_secondary).key("rename-checking"),
        );
    }
    if !r.error.is_empty() {
        body = body.child(hint(&r.error, p.advisor).key("rename-error").wrap());
    }
    files::modal(p, "rename-dialog", body.child(actions), cancel)
}

#[cfg(test)]
mod tests;
