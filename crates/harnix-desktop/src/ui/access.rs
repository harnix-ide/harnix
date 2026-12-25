use super::*;
use harnix_protocol::{WorkspaceAccess, WorkspaceRequest};

#[derive(Default)]
pub(super) struct Access {
    pub managed: bool,
    epoch: u64,
    subscribed: bool,
    failed: bool,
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
        let previous = self.access.state.replace(state.clone());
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

pub(super) fn controls(s: &DesktopState, p: &Palette, prefix: &'static str) -> El {
    let state = s.access.state.as_ref();
    let id = state.map_or(0, |v| v.ticket);
    let enabled = s.snapshot.connected && !s.snapshot.sftp_only;
    let writer = s.writer() && enabled;
    let color = if writer { p.accent } else { p.advisor };
    let label = if !enabled {
        s.tr("不可写", "Read only")
    } else if s.access.failed {
        s.tr("同步失败，只读", "Sync failed")
    } else if s.access.managed && state.is_none() {
        s.tr("等待控制权", "Checking access")
    } else if writer && !s.whole_workspace() {
        s.tr("部分只读", "Limited access")
    } else if writer && p.layout.mobile {
        s.tr("可写", "Writer")
    } else if writer {
        s.tr("控制权: 可写", "Writer")
    } else if p.layout.mobile {
        s.tr("只读", "Read-only")
    } else {
        s.tr("只读旁观", "Read-only")
    };
    let mut pill = row()
        .key(format!("{prefix}-lease-pill"))
        .center_y()
        .h(24.)
        .px(9.)
        .gap(5.)
        .radius(999.)
        .fill(if writer {
            p.accent_soft
        } else {
            p.advisor.alpha(0.10)
        })
        .child(dot(color))
        .child(hint(label, color));
    if writer && state.is_some() && id == 0 {
        pill = pill
            .label(s.tr("释放工作区控制权", "Release control"))
            .hover_fill(p.hover)
            .press_fill(p.press)
            .on_press(|s: &mut DesktopState| s.access_action("release", 0));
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
