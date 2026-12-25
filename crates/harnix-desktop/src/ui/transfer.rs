use super::*;
use crate::remote::{TransferAction, TransferControl};
use icons as i;

struct Job {
    name: String,
    upload: bool,
    control: TransferControl,
}

pub(super) struct TransferView {
    pub local: Option<WorkspaceTree>,
    pub filters: [TextEdit; 2],
    pub collapsed: bool,
    pub ratio: f32,
    pub queue: f32,
    jobs: Vec<Job>,
}
impl Default for TransferView {
    fn default() -> Self {
        Self {
            local: None,
            filters: Default::default(),
            collapsed: false,
            ratio: 0.5,
            queue: 136.,
            jobs: Vec::new(),
        }
    }
}

impl DesktopState {
    pub(super) fn list_transfer_files(&mut self) {
        if self.transfer.local.is_none() {
            self.transfer.local = WorkspaceTree::open(self.workspace_root.clone()).ok();
        }
        if self.snapshot.connected || self.remote_sftp_mode {
            self.trigger_remote_fs_list(self.remote_cur_dir.clone());
        }
    }
    fn transfer_file(&mut self, upload: bool) {
        if upload
            && !(self.snapshot.sftp_only
                || self.can_edit_path(Path::new(self.transfer_remote_input.text.trim())))
        {
            self.readonly_notice();
            return;
        }
        let local = PathBuf::from(self.transfer_local_input.text.trim());
        let rel = self.transfer_remote_input.text.trim().to_owned();
        if !upload && self.remote.is_none() && !self.can_edit_path(&local) {
            self.readonly_notice();
            return;
        }
        if local.as_os_str().is_empty() || rel.is_empty() {
            self.status_notice = self
                .tr("请选择本机和目标文件路径", "Select both paths")
                .into();
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        if self.remote_sftp_mode {
            let Some(target) = self.remote.clone() else {
                return;
            };
            if upload {
                client.request_sftp_upload(target, local, rel);
            } else {
                client.request_sftp_download(target, rel, local);
            }
        } else {
            if !self.snapshot.connected || self.transfer.jobs.iter().any(|job| job.name == rel) {
                self.status_notice = self
                    .tr("请确认连接和传输队列", "Check connection and queue")
                    .into();
                return;
            }
            let control = if upload {
                client.request_transfer_upload(local, self.workspace_root_str(), rel.clone())
            } else {
                client.request_transfer_download(self.workspace_root_str(), rel.clone(), local)
            };
            self.transfer.jobs.push(Job {
                name: rel,
                upload,
                control,
            });
        }
        self.status_notice = self.tr("正在传输…", "Transferring…").into();
    }
}
fn files(s: &DesktopState, p: &Palette, local: bool) -> El {
    let index = usize::from(!local);
    let filter = &s.transfer.filters[index];
    let q = filter.text.to_lowercase();
    let title = if local {
        s.tr("本机", "Local").to_owned()
    } else {
        s.host()
    };
    let mut header = row().w_full().h(32.).px(9.).gap(6.).center_y();
    if !local && !s.remote_cur_dir.is_empty() && s.remote_cur_dir != "." {
        header = header.child(
            tool(
                p,
                "xfer-parent",
                s.tr("上一级", "Parent folder"),
                &i::CHEVRON_UP,
            )
            .size(18., 18.)
            .on_press(|s: &mut DesktopState| {
                let parent = Path::new(&s.remote_cur_dir)
                    .parent()
                    .unwrap_or(Path::new(""))
                    .display()
                    .to_string();
                s.trigger_remote_fs_list(parent);
            }),
        );
    }
    header = header
        .child(hint(title, p.fg_primary).grow(1.).shrink().truncate())
        .child(
            row()
                .h(24.)
                .w(100.)
                .px(10.)
                .center_y()
                .gap(4.)
                .fill(p.canvas)
                .radius(999.)
                .border(1., p.border_subtle)
                .child(glyph(&i::SEARCH, p.fg_muted))
                .child(
                    single_line_field(
                        filter,
                        ui_text(11., 400., 16.),
                        format!("transfer-filter-{index}"),
                        s.tr("过滤…", "Filter…"),
                        p,
                        move |s| &mut s.transfer.filters[index],
                    )
                    .shrink(),
                ),
        );
    let mut list = scroll_column(&format!("transfer-list-{index}")).py(4.);
    let item = |name: String, dir: bool, detail: String, active: bool| {
        let mut row = row()
            .w_full()
            .px(10.)
            .py(6.)
            .gap(6.)
            .center_y()
            .fill(if active {
                p.accent_soft
            } else if local {
                p.panel
            } else {
                p.canvas
            })
            .hover_fill(p.hover)
            .child(glyph(
                if dir { &i::FOLDER } else { &i::FILE_CODE },
                p.fg_secondary,
            ));
        let mut desc = col().grow(1.).min_w(0.).child(
            text(name)
                .wrap_anywhere()
                .font(ui_text(11.5, 400., 17.).mono())
                .color(p.fg_primary),
        );
        if !detail.is_empty() {
            desc = desc.child(hint(detail, p.fg_muted).truncate());
        }
        row = row.child(desc);
        if !dir {
            row = row.child(
                el().size(24., 24.)
                    .center()
                    .border(1., p.border_subtle)
                    .radius(999.)
                    .child(glyph(
                        if local { &i::UPLOAD } else { &i::DOWNLOAD },
                        p.fg_secondary,
                    )),
            );
        }
        row
    };
    if local {
        if let Some(tree) = s.transfer.local.as_ref().or(s.workspace_tree.as_ref()) {
            for (idx, x) in tree
                .visible_rows()
                .iter()
                .enumerate()
                .filter(|(_, x)| x.name.to_lowercase().contains(&q))
                .take(300)
            {
                let path = x.path.clone();
                let dir = x.is_dir;
                let name = path
                    .strip_prefix(tree.root())
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                let rel = name.clone();
                let active = path == Path::new(&s.transfer_local_input.text);
                list = list.child(
                    item(name, dir, String::new(), active)
                        .key(format!("local-file-{idx}"))
                        .on_press(move |s: &mut DesktopState| {
                            if dir {
                                if let Some(tree) = s.transfer.local.as_mut() {
                                    let _ = tree.toggle_dir(&path);
                                }
                            } else {
                                s.transfer_local_input =
                                    TextEdit::new(path.to_string_lossy().into_owned());
                                s.transfer_remote_input = TextEdit::new(
                                    Path::new(&s.remote_cur_dir)
                                        .join(&rel)
                                        .display()
                                        .to_string(),
                                );
                            }
                        }),
                );
            }
        }
    } else {
        for (idx, entry) in s
            .remote_entries
            .iter()
            .enumerate()
            .filter(|(_, x)| x.name.to_lowercase().contains(&q))
            .take(300)
        {
            let dir = entry.is_dir;
            let rel =
                if s.remote_sftp_mode && !s.remote_cur_dir.is_empty() && s.remote_cur_dir != "." {
                    format!(
                        "{}/{}",
                        s.remote_cur_dir.trim_end_matches('/'),
                        entry.rel_path
                    )
                } else {
                    entry.rel_path.clone()
                };
            let name = entry.name.clone();
            let mut file = item(
                name.clone(),
                dir,
                if dir {
                    String::new()
                } else {
                    format!("{} B", entry.size_bytes)
                },
                rel == s.transfer_remote_input.text,
            );
            if !dir && !s.remote_sftp_mode {
                let target = rel.clone();
                file = file.child(
                    tool(
                        p,
                        &format!("open-remote-{idx}"),
                        s.tr("打开文件", "Open file"),
                        &i::EXTERNAL,
                    )
                    .on_press(move |s: &mut DesktopState| {
                        if let Some(c) = &s.client {
                            c.request_fs_read(FsReadReq {
                                workspace_root: s.workspace_root_str(),
                                rel_path: target.clone(),
                                max_bytes: 0,
                            });
                        }
                    }),
                );
            }
            list = list.child(file.key(format!("remote-file-{idx}")).on_press(
                move |s: &mut DesktopState| {
                    if dir {
                        s.trigger_remote_fs_list(rel.clone());
                    } else {
                        s.transfer_remote_input = TextEdit::new(&rel);
                        if let Some(filename) = Path::new(&name).file_name() {
                            s.transfer_local_input = TextEdit::new(
                                s.workspace_root.join(filename).display().to_string(),
                            );
                        }
                    }
                },
            ));
        }
    }
    let width = p.layout.drawer;
    let pane = if local {
        col().w((width * s.transfer.ratio).max(140.).min(width - 140.))
    } else {
        col().grow(1.).min_w(0.)
    };
    pane.h_full()
        .fill(if local { p.panel } else { p.canvas })
        .clip_x()
        .child(header)
        .child(line(p))
        .child(list)
}
pub(super) fn view(s: &DesktopState, p: &Palette) -> El {
    let mut top = row()
        .w_full()
        .h(38.)
        .px(10.)
        .gap(4.)
        .center_y()
        .fill(p.panel)
        .scroll_x();
    for (sftp, label) in [
        (false, s.tr("harnixd 统一传输流", "harnixd")),
        (true, s.tr("纯 SSH SFTP 工具模式", "SSH SFTP only")),
    ] {
        let active = s.remote_sftp_mode == sftp;
        top = top.child(
            el().key(format!("transfer-mode-{sftp}"))
                .h(24.)
                .px(9.)
                .radius(999.)
                .center()
                .fill(if active { p.elevated } else { p.canvas })
                .disabled(if sftp {
                    s.remote.is_none()
                } else {
                    s.snapshot.sftp_only
                })
                .on_press(move |s: &mut DesktopState| {
                    if s.remote_sftp_mode != sftp {
                        s.remote_sftp_mode = sftp;
                        s.remote_cur_dir.clear();
                        s.remote_entries.clear();
                        s.transfer_remote_input = TextEdit::new("");
                        s.list_transfer_files();
                    }
                })
                .child(hint(
                    label,
                    if active { p.fg_primary } else { p.fg_secondary },
                )),
        );
    }
    top = top.child(el().grow(1.));
    if p.layout.drawer >= 500. {
        top = top.child(badge(
            p,
            if s.remote_sftp_mode {
                s.tr("非工作区", "Outside workspace")
            } else {
                s.tr("受工作区策略与审计管控", "Audited")
            },
            if s.remote_sftp_mode {
                p.advisor
            } else {
                p.remote
            },
        ));
    }
    top = top.child(
        tool(
            p,
            "transfer-toggle-local",
            s.tr("切换本机树", "Toggle local files"),
            &i::PANEL,
        )
        .on_press(|s: &mut DesktopState| s.transfer.collapsed = !s.transfer.collapsed),
    );
    let mut panes = row().w_full().grow(1.).min_h(0.);
    let w = p.layout.drawer;
    if !s.transfer.collapsed {
        panes = panes.child(files(s, p, true)).child(
            divider(p).child(
                el().key("xfer-pane-splitter")
                    .w(5.)
                    .h_full()
                    .absolute(-2., 0.)
                    .cursor(Cursor::ResizeEw)
                    .hover_fill(p.accent)
                    .on_drag(
                        move |s: &mut DesktopState, d: &mut Drag, _: &mut Tx| match d.phase {
                            Phase::Down => d.data = s.transfer.ratio,
                            Phase::Move => s.transfer.ratio = (d.data + d.dx / w).clamp(0.25, 0.70),
                            Phase::Up => {}
                        },
                    )
                    .on_double_press(|s: &mut DesktopState| s.transfer.ratio = 0.5),
            ),
        );
    }
    panes = panes.child(files(s, p, false));
    let mut paths = row().w_full().px(9.).gap(6.).h(34.).center_y();
    for local in [true, false] {
        let (edit, key, label) = if local {
            (
                &s.transfer_local_input,
                "xfer-local-input",
                s.tr("本机路径", "Local path"),
            )
        } else {
            (
                &s.transfer_remote_input,
                "xfer-remote-input",
                s.tr("目标路径", "Target path"),
            )
        };
        paths = paths.child(
            el().grow(1.)
                .min_w(0.)
                .px(10.)
                .h(28.)
                .radius(8.)
                .border(1., p.border_subtle)
                .fill(p.canvas)
                .child(single_line_field(
                    edit,
                    ui_text(11., 400., 16.),
                    key,
                    label,
                    p,
                    move |s| {
                        if local {
                            &mut s.transfer_local_input
                        } else {
                            &mut s.transfer_remote_input
                        }
                    },
                )),
        );
    }
    paths = paths.child(
        tool(p, "xfer-list-btn", s.tr("刷新目录", "Refresh"), &i::REFRESH).on_press(
            |s: &mut DesktopState| {
                if let Some(tree) = &mut s.transfer.local {
                    let _ = tree.rebuild();
                }
                let path = s.transfer_remote_input.text.trim();
                s.trigger_remote_fs_list(if path.is_empty() {
                    s.remote_cur_dir.clone()
                } else {
                    path.into()
                });
            },
        ),
    );
    let mut queue = row()
        .w_full()
        .px(10.)
        .h(32.)
        .gap(7.)
        .center_y()
        .child(small(s.tr("传输队列", "Transfers"), p.fg_primary))
        .child(el().grow(1.));
    for (upload, label) in [
        (true, s.tr("上传", "Upload")),
        (false, s.tr("下载", "Download")),
    ] {
        queue = queue.child(
            row()
                .key(if upload { "xfer-up-btn" } else { "xfer-dl-btn" })
                .disabled((upload || s.remote.is_none()) && !s.writer() && !s.snapshot.sftp_only)
                .h(24.)
                .px(7.)
                .gap(5.)
                .center_y()
                .fill(p.elevated)
                .hover_fill(p.hover)
                .radius(999.)
                .on_press(move |s: &mut DesktopState| s.transfer_file(upload))
                .child(glyph(
                    if upload { &i::UPLOAD } else { &i::DOWNLOAD },
                    p.fg_secondary,
                ))
                .child(hint(label, p.fg_primary)),
        );
    }
    let mut history = scroll_column("transfer-history").px(10.).py(6.).gap(6.);
    for job in &s.transfer.jobs {
        let (bytes, total) = *job.control.progress.borrow();
        let progress = if total > 0 {
            (bytes as f32 / total as f32).clamp(0., 1.)
        } else {
            0.
        };
        let paused = *job.control.action.borrow() == TransferAction::Pause;
        let toggle = job.control.action.clone();
        let cancel = toggle.clone();
        history = history.child(
            row()
                .key(format!("xfer-{}", job.name))
                .w_full()
                .h(34.)
                .px(10.)
                .gap(6.)
                .center_y()
                .radius(10.)
                .fill(p.canvas)
                .child(glyph(
                    if job.upload { &i::UPLOAD } else { &i::DOWNLOAD },
                    p.fg_secondary,
                ))
                .child(
                    small(job.name.clone(), p.fg_primary)
                        .grow(1.)
                        .shrink()
                        .truncate(),
                )
                .child(
                    el().w(72.)
                        .h(4.)
                        .fill(p.elevated)
                        .child(el().w(72. * progress).h(4.).fill(p.remote)),
                )
                .child(hint(format!("{:.0}%", progress * 100.), p.advisor))
                .child(
                    tool(
                        p,
                        &format!("pause-{}", job.name),
                        s.tr("暂停或继续", "Pause or resume"),
                        if paused { &i::PLAY } else { &i::PAUSE },
                    )
                    .on_press(move |_: &mut DesktopState| {
                        let _ = toggle.send(if paused {
                            TransferAction::Run
                        } else {
                            TransferAction::Pause
                        });
                    }),
                )
                .child(
                    tool(
                        p,
                        &format!("cancel-{}", job.name),
                        s.tr("取消传输", "Cancel"),
                        &i::CLOSE,
                    )
                    .on_press(move |_: &mut DesktopState| {
                        let _ = cancel.send(TransferAction::Cancel);
                    }),
                ),
        );
    }
    for log in s.transfer_history.iter().rev() {
        history = history.child(
            hint(log.clone(), p.fg_secondary)
                .wrap_anywhere()
                .px(7.)
                .py(5.)
                .fill(p.canvas)
                .radius(10.),
        );
    }
    col()
        .key("drawer-transfer")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .child(top)
        .child(line(p))
        .child(panes)
        .child(
            line(p).child(
                el().key("xfer-queue-splitter")
                    .h(5.)
                    .w_full()
                    .absolute(0., -2.)
                    .cursor(Cursor::ResizeNs)
                    .hover_fill(p.accent)
                    .on_drag(
                        |s: &mut DesktopState, d: &mut Drag, _: &mut Tx| match d.phase {
                            Phase::Down => d.data = s.transfer.queue,
                            Phase::Move => s.transfer.queue = (d.data - d.dy).clamp(110., 340.),
                            Phase::Up => {}
                        },
                    )
                    .on_double_press(|s: &mut DesktopState| s.transfer.queue = 136.),
            ),
        )
        .child(
            col()
                .w_full()
                .h(s.transfer.queue)
                .fill(p.panel)
                .child(queue)
                .child(line(p))
                .child(paths)
                .child(history),
        )
}

impl TransferView {
    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        self.jobs
            .retain_mut(|job| match job.control.progress.has_changed() {
                Ok(true) => {
                    job.control.progress.borrow_and_update();
                    changed = true;
                    true
                }
                Ok(false) => true,
                Err(_) => {
                    changed = true;
                    false
                }
            });
        changed
    }
}
