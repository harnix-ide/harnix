use super::*;
use icons as i;

impl DesktopState {
    fn enter_workspace(&mut self) {
        if self.mode != AppMode::LiteSingleFile {
            return;
        }
        if !self.save_all() {
            return;
        }
        let Some((dir, bin)) = self.workspace_start.clone() else {
            return;
        };
        let paths: Vec<_> = self.tabs.iter().map(|t| t.path.clone()).collect();
        let root = crate::launch::resolve_workspace_root(&paths);
        match WorkspaceTree::open(root.clone()) {
            Ok(tree) => self.workspace_tree = Some(tree),
            Err(e) => {
                self.status_notice = e.to_string();
                return;
            }
        }
        let recovery_dir = self.recovery.as_ref().map(|r| r.dir.clone());
        self.finish_recovery();
        self.workspace_root = root;
        self.snapshot = ConnectionSnapshot::default();
        self.client = Some(DaemonClientHandle::start(dir, bin));
        self.access = access::Access::new(true);
        self.mode = AppMode::FullWorkspace;
        self.initial_sync_sent = false;
        self.center_mode = CenterMode::Agent;
        self.left_rail_open = true;
        self.split_preview = false;
        if let Some(dir) = recovery_dir {
            self.enable_recovery(&dir);
            self.enable_hosts(&dir);
        }
        self.show_tab(DrawerTab::Files);
    }
}
pub(super) fn header(s: &DesktopState, p: &Palette) -> El {
    let lite = s.mode == AppMode::LiteSingleFile;
    let mut header = row()
        .key("editor-tab-strip")
        .w_full()
        .h(if lite { 41. } else { 35. })
        .px(8.)
        .gap(6.)
        .center_y()
        .fill(p.panel);
    if lite {
        if p.layout.title_inset > 0. {
            header = header.child(el().w(p.layout.title_inset));
        }
        header = header
            .child(mark(p, 24.))
            .child(glyph(&i::FILE, p.fg_secondary));
    } else {
        let mobile = p.layout.mobile;
        header = header.child(
            tool(
                p,
                "toggle-embedded-tree-btn",
                s.tr("目录树", "File tree"),
                &i::PANEL,
            )
            .size(22., 22.)
            .fill(
                if if mobile {
                    s.tree_mobile_open
                } else {
                    s.embedded_tree_open
                } {
                    p.accent_soft
                } else {
                    p.panel
                },
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                if mobile {
                    s.tree_mobile_open = !s.tree_mobile_open
                } else {
                    s.embedded_tree_open = !s.embedded_tree_open
                }
            }),
        );
    }
    header = header.child(
        tool(
            p,
            "file-menu",
            s.tr("文件与项目", "Files and projects"),
            &i::FOLDER_OPEN,
        )
        .size(22., 22.)
        .on_press(|s: &mut DesktopState, tx: &mut Tx| files::command(s, "file.menu", tx)),
    );
    let mut tabs = row()
        .key("open-file-tabs")
        .grow(1.)
        .min_w(0.)
        .h_full()
        .gap(8.)
        .center_y()
        .scroll_x();
    for (idx, tab) in s.tabs.iter().enumerate() {
        let active = idx == s.active_tab;
        let mut item = row()
            .key(format!("tab-{idx}"))
            .center_y()
            .h(30.)
            .px(8.)
            .radius(9.)
            .fill(if active { p.overlay } else { p.panel })
            .hover_fill(p.hover)
            .press_fill(p.press);
        let mut main = row()
            .key(format!("tab-sel-{idx}"))
            .center_y()
            .h_full()
            .grow(1.)
            .pl(5.)
            .pr(2.)
            .gap(5.)
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.files.directory = None;
                s.active_tab = idx;
                s.split_preview = false;
                s.sync_active_tab_to_lsp("open");
            })
            .child(
                text(tab.title.clone())
                    .label(tab.path.display().to_string())
                    .font(if lite {
                        ui_text(12.5, 600., 18.)
                    } else {
                        ui_text(11., if active { 500. } else { 400. }, 18.).mono()
                    })
                    .color(if active { p.fg_primary } else { p.fg_secondary }),
            );
        if tab.doc.is_dirty() {
            main = main.child(dot(p.advisor));
        }
        item = item.child(main).child(
            tool(
                p,
                &format!("tab-close-{idx}"),
                s.tr("关闭标签", "Close tab"),
                &i::CLOSE,
            )
            .size(18., 18.)
            .on_press(move |s: &mut DesktopState| s.close_tab(idx)),
        );
        tabs = tabs.child(item);
    }
    if let Some(tab) = s.active_tab_ref() {
        if lite {
            if !tab.doc.is_dirty() {
                tabs = tabs
                    .child(glyph(&i::CIRCLE_CHECK, p.safe))
                    .child(hint(s.tr("已保存", "Saved"), p.safe));
            }
            if p.layout.width > 760. {
                tabs = tabs.child(hint(
                    format!(
                        "{}  ·  {}",
                        tab.path.parent().unwrap_or(Path::new("")).display(),
                        s.tr("轻量模式（未启动 harnixd）", "Lite mode (harnixd offline)")
                    ),
                    p.fg_muted,
                ));
            }
        }
        header = header.child(tabs);
        if tab.highlighter.is_degraded() {
            header = header.child(badge(
                p,
                s.tr("大文件 · 高亮降级", "Limited highlighting"),
                p.advisor,
            ));
        }
        if tab.doc.is_dirty() {
            header = header.child(
                badge(p, s.tr("已修改", "Modified"), p.advisor)
                    .key("save-btn")
                    .label(t(s.locale, TextKey::SaveFile))
                    .hover_fill(p.hover)
                    .press_fill(p.press)
                    .on_press(|s: &mut DesktopState| s.save_active(false)),
            );
        }
        if lite && tab.cached_markdown.is_some() {
            header = header.child(
                tool(p, "outline-toggle", s.tr("大纲", "Outline"), &i::PANEL)
                    .fill(if s.outline_open {
                        p.accent_soft
                    } else {
                        p.panel
                    })
                    .on_press(|s: &mut DesktopState| s.outline_open = !s.outline_open),
            );
        }
        if tab.highlighter.language() == LanguageId::Markdown {
            let current = if s.split_preview {
                2
            } else if tab.markdown_preview {
                0
            } else {
                1
            };
            let mut options = row()
                .h(28.)
                .center_y()
                .radius(999.)
                .fill(p.canvas)
                .border(1., p.border_subtle)
                .px(2.);
            for (index, label) in [
                s.tr("预览", "Preview"),
                s.tr("源码", "Source"),
                s.tr("分屏", "Split"),
            ]
            .into_iter()
            .enumerate()
            {
                if index == 2 && (!lite || p.layout.width <= 760.) {
                    continue;
                }
                options = options.child(
                    el().key(format!("markdown-{index}"))
                        .h(23.)
                        .px(10.)
                        .radius(999.)
                        .center()
                        .fill(if current == index {
                            p.elevated
                        } else {
                            p.canvas
                        })
                        .hover_fill(p.hover)
                        .press_fill(p.press)
                        .on_press(move |s: &mut DesktopState| {
                            s.split_preview = index == 2;
                            if let Some(tab) = s.active_tab_mut() {
                                tab.markdown_preview = index == 0;
                                tab.sync_derived();
                            }
                        })
                        .child(hint(
                            label,
                            if current == index {
                                p.fg_primary
                            } else {
                                p.fg_secondary
                            },
                        )),
                );
            }
            header = header.child(options);
        } else if !lite {
            header = header
                .child(hint(
                    format!("{:?}", tab.highlighter.language()),
                    p.fg_secondary,
                ))
                .child(
                    tool(p, "find-btn", t(s.locale, TextKey::FindToggle), &i::SEARCH).on_press(
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.execute_command("editor.find", Some(tx))
                        },
                    ),
                );
        }
        if lite {
            let label = s.tr("存盘切入完整工作台", "Save and open workspace");
            let mut open = row()
                .key("enter-workspace")
                .label(label)
                .h(28.)
                .px(12.)
                .gap(5.)
                .center_y()
                .radius(999.)
                .border(1., p.accent.alpha(0.4))
                .fill(p.accent_soft)
                .hover_fill(p.hover)
                .hover_border(p.accent)
                .press_fill(p.press)
                .on_press(DesktopState::enter_workspace)
                .child(glyph(&i::EXTERNAL, p.accent));
            if !p.layout.mobile {
                open = open.child(hint(label, c(p.tokens.colors.text.accent)));
            }
            header = header.child(open);
        }
    } else {
        header = header.child(tabs);
    }
    col().w_full().child(header).child(line(p))
}

pub(super) fn remote_tree(mut list: El, s: &DesktopState, p: &Palette, filter: &str) -> El {
    if !s.remote_cur_dir.is_empty() && s.remote_cur_dir != "." {
        let parent = Path::new(&s.remote_cur_dir)
            .parent()
            .unwrap_or(Path::new(""))
            .display()
            .to_string();
        list = list.child(
            row()
                .key("remote-parent")
                .w_full()
                .h(28.)
                .center_y()
                .px(10.)
                .gap(6.)
                .radius(8.)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .on_press(move |s: &mut DesktopState| s.trigger_remote_fs_list(parent.clone()))
                .child(glyph(&i::CHEVRON_UP, p.fg_secondary))
                .child(small(s.remote_cur_dir.clone(), p.fg_secondary).truncate()),
        );
    }
    for entry in s
        .remote_entries
        .iter()
        .filter(|x| x.is_dir || x.name.to_ascii_lowercase().contains(filter))
        .take(250)
    {
        let rel = entry.rel_path.clone();
        let dir = entry.is_dir;
        let active = s
            .active_tab_ref()
            .is_some_and(|t| t.remote_rel_path.as_ref() == Some(&rel));
        list = list.child(
            row()
                .key(format!("tree-remote-{rel}"))
                .w_full()
                .h(28.)
                .px(10.)
                .radius(8.)
                .center_y()
                .gap(5.)
                .fill(if active { p.overlay } else { p.panel })
                .hover_fill(p.hover)
                .press_fill(p.press)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    if dir {
                        s.trigger_remote_fs_list(rel.clone());
                    } else if let Some(client) = &s.client {
                        client.request_fs_read(FsReadReq {
                            workspace_root: s.workspace_root_str(),
                            rel_path: rel.clone(),
                            max_bytes: 0,
                        });
                    }
                })
                .child(if dir {
                    glyph(&i::CHEVRON_RIGHT, p.fg_muted)
                } else {
                    el().w(14.)
                })
                .child(glyph(
                    if dir { &i::FOLDER } else { &i::FILE_CODE },
                    p.fg_secondary,
                ))
                .child(
                    small(entry.name.clone(), p.fg_secondary)
                        .shrink()
                        .truncate(),
                ),
        );
    }
    list
}

// 只比较首尾相同部分之间的文本，不改动编辑器缓冲和撤销记录。
fn compare(disk: &str, local: &str) -> String {
    let old: Vec<_> = disk.split('\n').collect();
    let new: Vec<_> = local.split('\n').collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut result = format!(
        "@@ -{},{} +{},{} @@\n",
        prefix + 1,
        old.len() - prefix - suffix,
        prefix + 1,
        new.len() - prefix - suffix
    );
    for (sign, lines) in [('-', old), ('+', new)] {
        append_lines(
            &mut result,
            sign,
            lines[prefix..lines.len() - suffix].iter().copied(),
        );
    }
    result
}

fn append_lines<'a>(result: &mut String, sign: char, lines: impl Iterator<Item = &'a str>) {
    use std::fmt::Write;
    for (idx, line) in lines.enumerate() {
        if idx >= 60 {
            result.push_str("…\n");
            break;
        }
        let end = line.floor_char_boundary(480);
        let _ = writeln!(
            result,
            "{sign}{}{}",
            &line[..end],
            if end == line.len() { "" } else { "…" }
        );
    }
}

// 对流式文件只保留第一处差异附近的行，不把整个磁盘版本装进内存。
fn stream_preview(path: &Path, doc: &EditorDocument) -> std::io::Result<String> {
    use std::io::BufRead;
    let mut lines = std::io::BufReader::new(std::fs::File::open(path)?).lines();
    let mut idx = 0;
    let local = |n| doc.slice_string(doc.line_start_byte(n)..doc.line_content_end_byte(n));
    loop {
        let line = lines.next().transpose()?;
        if line.is_none() && idx >= doc.line_count() {
            return Ok(String::new());
        }
        if idx < doc.line_count() && line.as_deref() == Some(local(idx).as_str()) {
            idx += 1;
            continue;
        }
        let first = idx + 1;
        let mut diff = format!("@@ -{first} +{first} @@ …\n");
        for line in line.into_iter().map(Ok).chain(lines).take(60) {
            append_lines(&mut diff, '-', std::iter::once(line?.as_str()));
        }
        for n in (idx..doc.line_count()).take(60) {
            append_lines(&mut diff, '+', std::iter::once(local(n).as_str()));
        }
        return Ok(diff);
    }
}

pub(super) fn toggle_conflict_preview(s: &mut DesktopState) {
    let Some(prompt) = &mut s.conflict_prompt else {
        return;
    };
    let tab = &s.tabs[prompt.tab_idx];
    let rev = tab.doc.revision();
    if prompt.preview.take().is_some_and(|(r, _)| r == rev) {
        return;
    }
    match LocalDiskBackend.open_document(&prompt.path) {
        Ok(OpenPayload::InMemory { text, .. }) => {
            let local = tab.doc.export_string();
            if local == text {
                s.status_notice = "磁盘与本地的文本内容相同".into();
            } else {
                prompt.preview = Some((rev, compare(&text, &local)));
            }
        }
        Ok(OpenPayload::StreamingUtf8 { resolved_path, .. }) => {
            match stream_preview(&resolved_path, &tab.doc) {
                Ok(diff) if !diff.is_empty() => prompt.preview = Some((rev, diff)),
                Ok(_) => s.status_notice = "磁盘与本地的文本内容相同".into(),
                Err(e) => s.status_notice = e.to_string(),
            }
        }
        Err(e) => s.status_notice = e.to_string(),
    }
}

pub(super) fn conflict(s: &DesktopState, p: &Palette, prompt: &ConflictPrompt) -> El {
    let preview = prompt
        .preview
        .as_ref()
        .filter(|(r, _)| *r == s.tabs[prompt.tab_idx].doc.revision());
    let action = |key: &str, label: &str| {
        el().key(key.to_owned())
            .label(label.to_owned())
            .h(25.)
            .px(9.)
            .radius(8.)
            .center()
            .fill(p.canvas)
            .border(1., p.border_subtle)
            .hover_fill(p.hover)
            .press_fill(p.press)
            .child(hint(label, p.fg_primary))
    };
    let mut banner = col()
        .key("conflict-banner")
        .w_full()
        .px(10.)
        .py(7.)
        .gap(6.)
        .fill(p.advisor.alpha(0.1))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(6.)
                .child(glyph(&i::ALERT, p.advisor))
                .child(
                    hint(
                        s.tr(
                            "外部修改冲突，磁盘已更新。本地缓冲与撤销栈已保留。",
                            "Disk changed. Local edits and undo history are preserved.",
                        ),
                        p.fg_primary,
                    )
                    .shrink()
                    .wrap(),
                )
                .child(
                    tool(
                        p,
                        "conflict-cancel-btn",
                        t(s.locale, TextKey::ConflictCancel),
                        &i::CLOSE,
                    )
                    .on_press(|s: &mut DesktopState| s.conflict_prompt = None),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(6.)
                .flex_wrap()
                .child(
                    action(
                        "conflict-diff-btn",
                        if preview.is_some() {
                            s.tr("收起 Diff", "Hide diff")
                        } else {
                            s.tr("查看 Diff", "View diff")
                        },
                    )
                    .on_press(toggle_conflict_preview),
                )
                .child(
                    action(
                        "conflict-overwrite-btn",
                        s.tr("保留本地覆盖", "Keep local & overwrite"),
                    )
                    .on_press(|s: &mut DesktopState| s.save_active(true)),
                )
                .child(
                    action(
                        "conflict-reload-btn",
                        s.tr("放弃本地重载", "Discard & reload"),
                    )
                    .on_press(DesktopState::reload_conflict_tab),
                ),
        );
    if let Some((_, source)) = preview {
        banner = banner
            .child(hint(
                s.tr("− 磁盘版本    + 本地缓冲", "− Disk    + Local buffer"),
                p.fg_secondary,
            ))
            .child(
                col()
                    .key("conflict-preview")
                    .w_full()
                    .max_h(168.)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(review::diff(
                        s,
                        p,
                        "conflict",
                        &prompt.path.to_string_lossy(),
                        source,
                        false,
                    )),
            );
    }
    banner
}
