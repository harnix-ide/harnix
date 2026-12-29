use super::*;
use harnix_protocol::{WorkspaceAccess, WorkspaceRequest};

#[derive(Default)]
pub(super) struct Access {
    pub managed: bool,
    epoch: u64,
    subscribed: bool,
    pub failed: bool,
    pub state: Option<WorkspaceAccess>,
}

impl Access {
    pub fn new(managed: bool) -> Self {
        Self {
            managed,
            ..Default::default()
        }
    }
    pub fn reset(&mut self) {
        self.epoch += 1;
        self.subscribed = false;
        self.failed = false;
        self.state = None;
    }
}

impl DesktopState {
    pub(super) fn writer(&self) -> bool {
        !self.access.managed
            || (self.snapshot.connected
                && !self.snapshot.sftp_only
                && self.access.state.as_ref().is_some_and(|state| {
                    state.writer_id != 0 && state.writer_id == state.client_id
                }))
    }

    // 无法限定到某个文件的命令（如 Shell）不能跨入另一个窗口控制的子项目。
    pub(super) fn whole_workspace(&self) -> bool {
        self.writer()
            && self
                .access
                .state
                .as_ref()
                .is_none_or(|state| state.blocked_paths.is_empty())
    }

    pub(super) fn can_edit_path(&self, path: &Path) -> bool {
        if !self.writer() {
            return false;
        }
        let Some(state) = &self.access.state else {
            return true;
        };
        let abs = Path::new(&state.canonical_root).join(path);
        !state
            .blocked_paths
            .iter()
            .any(|p| abs.starts_with(p) || Path::new(p).starts_with(&abs))
    }
    pub(super) fn can_edit(&self) -> bool {
        self.active_tab_ref()
            .map_or_else(|| self.writer(), |tab| self.can_edit_path(&tab.path))
    }
    pub(super) fn readonly_notice(&mut self) {
        self.status_notice = self
            .tr(
                "当前只读，请先申请接管工作区",
                "Read only. Request control first.",
            )
            .into();
    }

    pub(super) fn local_write(
        &self,
        paths: &[&Path],
    ) -> Result<Option<crate::client::LocalPermit>, String> {
        if !self.access.managed {
            return Ok(None);
        }
        if self.remote.is_some() || !self.writer() || !paths.iter().all(|p| self.can_edit_path(p)) {
            return Err(self
                .tr("没有该路径的写入权限", "No write access to this path")
                .into());
        }
        self.client
            .as_ref()
            .ok_or("本机服务未连接")?
            .local_write(self.workspace_root_str(), paths)
            .map(Some)
    }

    pub(super) fn subscribe_access(&mut self) {
        if self.access.managed
            && !self.access.subscribed
            && self.snapshot.connected
            && !self.snapshot.sftp_only
        {
            self.access.subscribed = true;
            self.access_action("watch", 0);
        }
    }
    pub(super) fn access_action(&self, action: &str, ticket: u64) {
        if let Some(client) = &self.client {
            client.workspace_request(
                self.access.epoch,
                WorkspaceRequest {
                    workspace_root: self.workspace_root_str(),
                    action: action.into(),
                    watch_plugins: self.snapshot.plugins && action == "watch",
                    ticket,
                    ..Default::default()
                },
            );
        }
    }

    pub(super) fn apply_access(&mut self, epoch: u64, state: WorkspaceAccess) {
        if self.access.epoch != epoch || !self.snapshot.connected {
            return;
        }
        if !state.error.is_empty() {
            self.access.failed = true;
            self.status_notice = state.error;
            self.access.state = None;
            self.blur_text_inputs(None);
            return;
        }
        self.sync_plugins(
            epoch,
            &state.canonical_root,
            state.plugin_catalog_changed.as_ref().map(|n| n.revision),
        );
        let mut refresh_edits = false;
        if self.snapshot.plugin_ui
            && let Some(ui_note) = &state.plugin_ui_changed
            && ui_note.workspace_root == state.canonical_root
            && ui_note.revision > self.plugins.last_ui_push_rev
        {
            self.plugins.last_ui_push_rev = ui_note.revision;
            self.refresh_plugin_views();
            refresh_edits = true;
        }
        let previous = self.access.state.replace(state.clone());
        if !self.whole_workspace() {
            self.plugins.edits = Default::default();
        } else if refresh_edits
            || previous
                .as_ref()
                .is_some_and(|old| old.writer_id != state.writer_id)
        {
            self.refresh_plugin_edits();
        }
        if let Some(old) = &previous {
            if old.writer_id != state.writer_id {
                self.blur_text_inputs(None);
                self.status_notice = if self.writer() {
                    self.tr("已获得工作区控制权", "Write access granted")
                } else if state.writer_id == 0 {
                    self.tr(
                        "控制权已释放，可以申请接管",
                        "Control released. Request control to write.",
                    )
                } else {
                    self.tr(
                        "工作区已交接，当前只读",
                        "Control transferred. You are observing.",
                    )
                }
                .into();
            } else if old.ticket != 0 && old.requester_id == state.client_id && state.ticket == 0 {
                self.status_notice = self
                    .tr("本次接管申请已结束", "Takeover request closed")
                    .into();
            }
        }
        if !state.blocked_paths.is_empty() {
            self.status_notice = format!(
                "{} {}",
                self.tr("子项目只读", "Read-only subproject"),
                state.blocked_paths.join(", ")
            );
        }
        if !self.initial_sync_sent {
            return;
        }
        let refresh = previous.is_none_or(|old| {
            old.revision != state.revision
                || old.writer_id != state.writer_id
                || old.blocked_paths != state.blocked_paths
        });
        if !refresh {
            return;
        }
        self.files_changed();
        if let Some(client) = &self.client {
            client.pty_list(self.workspace_root_str());
            client.request_agent_status(self.workspace_root_str());
            client.request_agent_session_list(self.workspace_root_str());
        }
        self.trigger_git_status();
        if self.whole_workspace() {
            self.sync_active_tab_to_lsp("open");
            self.sync_terminal_size(false);
            self.sync_terminal_size(true);
        }
    }

    pub(super) fn files_changed(&mut self) {
        if self.remote.is_some() {
            if let Some(client) = &self.client {
                for tab in &self.tabs {
                    if let Some(rel) = &tab.remote_rel_path
                        && tab.saving.is_none()
                    {
                        client.refresh_file(FsReadReq {
                            workspace_root: self.workspace_root_str(),
                            rel_path: rel.clone(),
                            max_bytes: 0,
                        });
                    }
                }
            }
            if !self.remote_sftp_mode
                && matches!(self.drawer_tab, DrawerTab::Files | DrawerTab::Transfer)
            {
                self.trigger_remote_fs_list(self.remote_cur_dir.clone());
            }
        } else {
            if let Some(tree) = &mut self.workspace_tree {
                let _ = tree.rebuild();
            }
            for idx in 0..self.tabs.len() {
                let tab = &self.tabs[idx];
                if idx != self.active_tab
                    && !tab.doc.is_dirty()
                    && tab.doc.is_stream_done()
                    && !tab.doc.disk_sha256().is_empty()
                    && tab.disk_stamp != files::stamp(&tab.path)
                    && let Err(e) = self.reload_from_disk(idx)
                {
                    self.status_notice = e;
                }
            }
            if self
                .active_tab_ref()
                .is_some_and(|tab| tab.disk_stamp != files::stamp(&tab.path))
            {
                self.poll_external_clean_reload();
            }
        }
    }

    pub(super) fn refresh_remote(&mut self, rel: String, resp: harnix_protocol::FsReadResp) {
        if resp.truncated {
            return;
        }
        let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| t.remote_rel_path.as_ref() == Some(&rel) && t.remote_origin == self.remote)
        else {
            return;
        };
        if tab.saving.is_some() {
            return;
        }
        let Ok(text) = std::str::from_utf8(&resp.content) else {
            return;
        };
        if tab.doc.is_dirty() {
            if tab.remote_modified_ms != resp.modified_ms {
                self.status_notice = format!("远端 {rel} 已变更，已保留你的草稿");
            }
            return;
        }
        tab.remote_modified_ms = resp.modified_ms;
        if tab.doc.export_string() != text {
            let cursor = tab.cursors.primary();
            // 重载后的文档版本会从头计数，不能复用旧的高亮树和行缓存。
            tab.doc = EditorDocument::from_text(text);
            tab.viewport.invalidate_all();
            tab.highlighter = SyntaxHighlighter::new(LanguageId::from_path(&tab.path));
            self.plugins.prepare_tab(tab);
            tab.cursors.set_single(tab.doc.clamp_char_boundary(cursor));
            tab.sync_derived();
        }
    }
}

pub(super) fn applicant(s: &DesktopState, p: &Palette) -> Option<El> {
    let state = s.access.state.as_ref()?;
    if !s.writer() || state.ticket == 0 {
        return None;
    }
    let who = state.requester_id;
    let root = &state.requested_root;
    let label = if s.locale == Locale::EnUs {
        format!("Client #{who} requests {root}")
    } else {
        format!("连接 #{who} 申请接管 {root}")
    };
    Some(
        row()
            .w(0.)
            .grow(1.)
            .min_w(0.)
            .center_y()
            .scroll_x()
            .child(small(label, p.fg_primary)),
    )
}

/// 仅在只读旁观、同步失败或收到他端接管申请时，在输入框顶部展示琥珀色提醒条；单窗口可写时不渲染。
pub(super) fn composer_readonly_strip(s: &DesktopState, p: &Palette) -> Option<El> {
    if !s.access.managed {
        return None;
    }
    let enabled = s.snapshot.connected && !s.snapshot.sftp_only;
    if !enabled {
        return None;
    }
    let state = s.access.state.as_ref();
    let id = state.map_or(0, |v| v.ticket);
    let writer = s.writer();
    let has_incoming = writer && id != 0;
    if writer && !has_incoming && !s.access.failed && s.whole_workspace() {
        return None;
    }

    let action_btn = |action: &'static str, label: &'static str, primary_style: bool| {
        el().key(format!("composer-lease-{action}"))
            .label(label)
            .h(22.)
            .px(10.)
            .radius(7.)
            .center()
            .fill(if primary_style { p.advisor } else { p.elevated })
            .border(
                1.,
                if primary_style {
                    p.advisor
                } else {
                    p.border_subtle
                },
            )
            .hover_fill(if primary_style {
                p.advisor.alpha(0.86)
            } else {
                p.hover
            })
            .press_fill(p.press)
            .on_press(move |s: &mut DesktopState| {
                if action == "retry" {
                    s.reset_plugin_catalog();
                    s.access.reset();
                    s.subscribe_access();
                } else {
                    s.access_action(action, id);
                }
            })
            .child(hint(
                label,
                if primary_style {
                    if p.tokens.kind == ThemeKind::Light {
                        Color::WHITE
                    } else {
                        Color::BLACK
                    }
                } else {
                    p.fg_primary
                },
            ))
    };

    let mut strip = row()
        .key("composer-readonly-strip")
        .w_full()
        .px(12.)
        .py(7.)
        .gap(8.)
        .center_y()
        .fill(p.advisor.alpha(0.09))
        .child(dot(p.advisor));

    if s.access.failed {
        strip = strip
            .child(
                hint(
                    s.tr("工作区控制权同步失败", "Workspace access sync failed"),
                    p.advisor,
                )
                .grow(1.)
                .shrink()
                .truncate(),
            )
            .child(action_btn("retry", s.tr("重试", "Retry"), true));
    } else if has_incoming {
        let who = state.map_or(0, |v| v.requester_id);
        let root = state.map_or("", |v| v.requested_root.as_str());
        let msg = if s.locale == Locale::EnUs {
            format!("Client #{who} requests control of {root}")
        } else {
            format!("另一客户端 #{who} 申请接管 {root}")
        };
        strip = strip
            .child(hint(msg, p.advisor).grow(1.).shrink().truncate())
            .child(action_btn("accept", s.tr("同意交接", "Allow"), true))
            .child(action_btn("deny", s.tr("拒绝", "Deny"), false));
    } else {
        let st = state?;
        if !writer && st.requester_id == st.client_id {
            strip = strip
                .child(
                    hint(
                        s.tr(
                            "已申请接管写入控制权，等待对方确认",
                            "Control requested; waiting for approval",
                        ),
                        p.advisor,
                    )
                    .grow(1.)
                    .shrink()
                    .truncate(),
                )
                .child(action_btn("cancel", s.tr("取消申请", "Cancel"), false));
        } else if !writer {
            strip = strip
                .child(
                    hint(
                        s.tr(
                            "当前为只读旁观（另一客户端持有写入控制权）",
                            "Read-only observer (another client holds write control)",
                        ),
                        p.advisor,
                    )
                    .grow(1.)
                    .shrink()
                    .truncate(),
                )
                .child(action_btn("request", s.tr("申请接管", "Take over"), true));
        } else {
            strip = strip.child(
                hint(
                    s.tr(
                        "当前工作区部分子项目被其他窗口占用，为只读状态",
                        "Some subprojects are controlled by another window",
                    ),
                    p.advisor,
                )
                .grow(1.)
                .shrink()
                .truncate(),
            );
        }
    }

    Some(col().w_full().child(strip).child(line(p)))
}

pub(super) fn controls(s: &DesktopState, p: &Palette, prefix: &'static str) -> El {
    let state = s.access.state.as_ref();
    let id = state.map_or(0, |v| v.ticket);
    let enabled = s.snapshot.connected && !s.snapshot.sftp_only;
    let writer = s.writer() && enabled;
    let menu_open = s.picker_is(&PickerMenu::WorkspaceAccess(prefix));
    let color = if !enabled || !writer {
        p.advisor
    } else if menu_open {
        p.fg_primary
    } else {
        p.fg_secondary
    };
    let icon = if writer && s.whole_workspace() {
        &icons::SHIELD_CHECK
    } else {
        &icons::SHIELD
    };
    let label = if !enabled {
        s.tr("离线", "Offline")
    } else if s.access.failed {
        s.tr("同步失败", "Sync failed")
    } else if s.access.managed && state.is_none() {
        s.tr("连接中", "Connecting")
    } else if writer && !s.whole_workspace() {
        s.tr("部分只读", "Limited")
    } else if writer {
        s.tr("可写", "Writable")
    } else {
        s.tr("只读", "Read-only")
    };
    let mut pill = row()
        .key(format!("{prefix}-lease-pill"))
        .center_y()
        .h(26.)
        .px(8.)
        .gap(5.)
        .radius(8.)
        .fill(if menu_open {
            p.hover
        } else if !writer && enabled {
            p.advisor.alpha(0.10)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(p.hover)
        .press_fill(p.press)
        .child(glyph(icon, color))
        .child(hint(label, color));
    if enabled && id == 0 {
        pill = pill
            .label(s.tr("切换工作区写入权限", "Switch workspace access"))
            .child(glyph(&icons::CHEVRON_DOWN, p.fg_muted))
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.toggle_picker(PickerMenu::WorkspaceAccess(prefix), tx);
            });
    }
    let mut group = row().center_y().gap(6.).child(pill);

    let button = |action: &'static str, label: &'static str| {
        el().key(format!("{prefix}-lease-{action}"))
            .label(label)
            .h(24.)
            .px(10.)
            .radius(999.)
            .center()
            .fill(p.blue)
            .hover_fill(c(p.tokens.colors.action.primary_hover))
            .press_fill(p.press)
            .on_press(move |s: &mut DesktopState| {
                if action == "retry" {
                    s.reset_plugin_catalog();
                    s.access.reset();
                    s.subscribe_access();
                } else {
                    s.access_action(action, id);
                }
            })
            .child(hint(label, Color::WHITE))
    };
    if s.access.failed && enabled {
        return group.child(button("retry", s.tr("重试", "Retry")));
    }
    let Some(state) = state.filter(|_| enabled) else {
        return group;
    };
    if id != 0 && writer {
        group = group
            .child(button("accept", s.tr("同意交接", "Allow")))
            .child(button("deny", s.tr("拒绝", "Deny")));
    } else if !writer && state.requester_id == state.client_id {
        group = group.child(button("cancel", s.tr("取消申请", "Cancel request")));
    } else if !writer && id == 0 {
        group = group.child(button("request", s.tr("申请接管", "Request control")));
    }
    group
}
