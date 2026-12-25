//! 工作区切换、新建项目和无项目状态。

use super::*;
use rune::{Align, FileDialogOptions, Icon, Side};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceKey {
    Local(PathBuf),
    Remote(RemoteTarget),
    NoProject,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum NewProjectTab {
    #[default]
    Local,
    Remote,
}

#[derive(Clone, Debug, Default)]
pub(super) struct NewProjectDialog {
    pub tab: NewProjectTab,
    pub local_path: Option<PathBuf>,
    pub error: Option<String>,
}

fn canonical_local(path: &Path) -> PathBuf {
    recovery::canonical_project(path)
}

pub(super) fn should_reconnect_remote(snapshot: &ConnectionSnapshot) -> bool {
    snapshot.is_remote && !snapshot.connected && !snapshot.connecting && !snapshot.reconnecting
}

impl DesktopState {
    pub(super) fn workspace_key(&self) -> WorkspaceKey {
        if self.no_project {
            WorkspaceKey::NoProject
        } else if let Some(target) = &self.remote {
            WorkspaceKey::Remote(target.clone())
        } else {
            WorkspaceKey::Local(canonical_local(&self.workspace_root))
        }
    }

    pub(super) fn no_project_root(&self) -> PathBuf {
        let base = self
            .state_dir()
            .or_else(|| self.workspace_start.as_ref().map(|(dir, _)| dir.clone()))
            .unwrap_or_else(|| std::env::temp_dir().join("harnix-desktop"));
        base.join("no-project-workspace")
    }

    fn state_dir(&self) -> Option<PathBuf> {
        self.hosts
            .state_dir()
            .map(Path::to_path_buf)
            .or_else(|| self.recovery.as_ref().map(|r| r.dir.clone()))
    }

    pub(super) fn dialog_directory(&self) -> Option<PathBuf> {
        if self.no_project || self.remote.is_some() {
            self.local_root_hint
                .is_dir()
                .then(|| self.local_root_hint.clone())
        } else {
            Some(self.workspace_root.clone())
        }
    }

    fn open_local_tree(&self, root: &Path) -> Result<WorkspaceTree, String> {
        WorkspaceTree::open(root.to_path_buf()).map_err(|err| {
            format!(
                "{}：{}：{err}",
                self.tr("无法打开目录", "Cannot open folder"),
                root.display()
            )
        })
    }

    fn new_workspace(&self, target: &WorkspaceKey, tree: Option<WorkspaceTree>) -> DesktopState {
        let client = self.workspace_start.clone().map(|(dir, bin)| match target {
            WorkspaceKey::Remote(target) => {
                DaemonClientHandle::start_remote(dir, bin, target.clone())
            }
            _ => DaemonClientHandle::start(dir, bin),
        });
        let mut next = Self::new(AppMode::FullWorkspace, tree, client, false, self.proc_start);
        next.workspace_start = self.workspace_start.clone();
        match target {
            WorkspaceKey::Local(root) => {
                next.workspace_root = root.clone();
                next.local_root_hint = root.clone();
                if let Some(dir) = self.state_dir() {
                    next.enable_recovery(&dir);
                }
            }
            WorkspaceKey::Remote(remote) => {
                next.workspace_root = self.local_root_hint.clone();
                next.local_root_hint = self.local_root_hint.clone();
                next.set_initial_remote(remote.clone());
            }
            WorkspaceKey::NoProject => {
                next.workspace_root = self.no_project_root();
                next.local_root_hint = self.local_root_hint.clone();
                next.no_project = true;
                if let Some(dir) = self.state_dir() {
                    next.files.recent = recovery::recent_projects(&dir);
                }
            }
        }
        next
    }

    pub(super) fn switch_workspace_to(&mut self, target: WorkspaceKey) -> Result<(), String> {
        let same = self.workspace_key() == target;
        if !same && target == WorkspaceKey::NoProject {
            let root = self.no_project_root();
            recovery::private_dir(&root).map_err(|e| {
                format!(
                    "{}：{e}",
                    self.tr(
                        "无法准备无项目工作目录",
                        "Cannot prepare no-project directory"
                    )
                )
            })?;
        }
        if same {
            self.blur_text_inputs(None);
            self.dialog = None;
            self.new_project = None;
            self.close_picker(None);
            return Ok(());
        }
        // 打开失败必须发生在清理弹窗和切走当前工作区之前，错误才能留在弹窗里。
        let state_dir = self.state_dir();
        let parked = self
            .hosts
            .parked
            .iter()
            .position(|s| s.workspace_key() == target);
        let mut next = if let Some(index) = parked {
            self.hosts.parked.swap_remove(index)
        } else {
            let tree = match &target {
                WorkspaceKey::Local(root) => Some(self.open_local_tree(root)?),
                _ => None,
            };
            self.new_workspace(&target, tree)
        };
        self.blur_text_inputs(None);
        self.dialog = None;
        self.new_project = None;
        self.close_picker(None);
        self.checkpoint(false);
        self.terminal.focus_on_open = None;
        self.last_view = None;
        if let Some(dir) = state_dir {
            let current_local = if matches!(target, WorkspaceKey::Local(_))
                && !next.no_project
                && next.remote.is_none()
            {
                Some(next.workspace_root.clone())
            } else {
                None
            };
            next.files.recent = recovery::touch_recent(&dir, current_local.as_deref());
        }
        let mut hosts = std::mem::take(&mut self.hosts);
        next.locale = self.locale;
        next.theme_kind = self.theme_kind;
        next.last_layout.set(self.last_layout.get());
        next.left_rail_width = self.left_rail_width;
        next.drawer_width = self.drawer_width;
        next.drawer_manual = self.drawer_manual;
        next.drawer_wide = self.drawer_wide;
        next.left_rail_open = self.left_rail_open;
        next.startup_exit_code = self.startup_exit_code.clone();
        std::mem::swap(self, &mut next);
        hosts.parked.push(next);
        self.hosts = hosts;
        Ok(())
    }

    pub(super) fn open_local_project(&mut self, path: PathBuf) -> Result<(), String> {
        let root = path.canonicalize().map_err(|_| {
            format!(
                "{}：{}",
                self.tr("无法打开目录", "Cannot open folder"),
                path.display()
            )
        })?;
        if !root.is_dir() {
            return Err(format!(
                "{}：{}",
                self.tr("不是可用文件夹", "Not a folder"),
                path.display()
            ));
        }
        self.switch_workspace_to(WorkspaceKey::Local(root))
    }

    pub(super) fn enter_no_project(&mut self) -> Result<(), String> {
        self.switch_workspace_to(WorkspaceKey::NoProject)
    }

    pub(super) fn open_remote_workspace(
        &mut self,
        target: RemoteTarget,
        tx: &mut Tx,
    ) -> Result<(), String> {
        tx.blur();
        let result = self.switch_workspace(Some(target));
        if result.is_ok() {
            self.ssh_details = false;
            self.terminal.page = 0;
        }
        result
    }

    pub(super) fn open_new_project(&mut self) {
        self.blur_text_inputs(None);
        self.close_picker(None);
        self.status_notice.clear();
        self.new_project = Some(NewProjectDialog::default());
    }

    pub(super) fn switch_workspace(&mut self, remote: Option<RemoteTarget>) -> Result<(), String> {
        let target = match remote {
            Some(target) => WorkspaceKey::Remote(target),
            None => WorkspaceKey::Local(canonical_local(&self.local_root_hint)),
        };
        self.switch_workspace_to(target)?;
        if should_reconnect_remote(&self.snapshot)
            && let Some(client) = &self.client
        {
            self.snapshot.reconnecting = true;
            client.reconnect();
        }
        Ok(())
    }
}

fn divider(p: &Palette) -> El {
    el().w_full().h(1.).my(4.).fill(p.border_subtle)
}

fn section_label(label: &str, p: &Palette) -> El {
    el().w_full().px(10.).pt(6.).pb(3.).child(
        text(label.to_string())
            .font(ui_text(11.5, 500., 16.))
            .color(p.fg_muted)
            .truncate(),
    )
}

fn menu_row(
    key: impl Into<String> + rune::IntoMemoKey,
    icon: &'static Icon,
    title: impl Into<String>,
    description: impl Into<String>,
    selected: bool,
    p: &Palette,
) -> El {
    let description = description.into();
    let mut copy = col().grow(1.).min_w(0.).gap(1.).child(
        text(title.into())
            .font(ui_text(13., 600., 18.))
            .color(p.fg_primary)
            .truncate(),
    );
    if !description.is_empty() {
        copy = copy.child(
            text(description)
                .font(ui_text(11.5, 400., 16.))
                .color(p.fg_secondary)
                .truncate(),
        );
    }
    row()
        .key(key)
        .w_full()
        .min_w(0.)
        .px(10.)
        .py(7.)
        .gap(10.)
        .center_y()
        .radius(8.)
        .fill(if selected { p.overlay } else { p.panel })
        .hover_fill(p.overlay)
        .child(el().size(18., 18.).center().shrink().child(glyph(
            icon,
            if selected {
                p.fg_primary
            } else {
                p.fg_secondary
            },
        )))
        .child(copy)
        .child(el().w(16.).shrink().center().child(if selected {
            glyph(&icons::CHECK, p.fg_primary)
        } else {
            el().size(16., 16.)
        }))
}

fn recent_entries(s: &DesktopState) -> Vec<PathBuf> {
    let current = (!s.no_project && s.remote.is_none()).then(|| canonical_local(&s.workspace_root));
    let mut seen = HashSet::new();
    if let Some(current) = &current {
        seen.insert(current.clone());
    }
    let mut entries: Vec<PathBuf> = Vec::new();
    for path in &s.files.recent {
        if !path.is_dir() {
            continue;
        }
        let path = canonical_local(path);
        if seen.insert(path.clone()) {
            entries.push(path);
            if entries.len() == 8 {
                break;
            }
        }
    }
    entries
}

fn remote_description(target: &RemoteTarget) -> String {
    format!("{} · {}", target.host, target.remote_workspace)
}

/// 输入区上方工作区按钮打出的切换浮层。
pub(super) fn switcher(s: &DesktopState, p: &Palette) -> Option<El> {
    let width = (p.layout.width - 24.0).clamp(260.0, 336.0);
    let mut panel = col()
        .key("workspace-menu-panel")
        .w(width)
        .min_w(0.)
        .min_h(0.)
        .shrink()
        .max_h(360.)
        .px(6.)
        .py(6.)
        .gap(2.)
        .fill(p.panel)
        .border(1., p.border_subtle)
        .radius(14.)
        .shadow(20., 48., Color::BLACK.alpha(0.48))
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(section_label(s.tr("工作区", "Workspace"), p));
    if !s.no_project {
        if let Some(remote) = &s.remote {
            panel = panel.child(
                menu_row(
                    "workspace-current",
                    &icons::GLOBE,
                    s.project(),
                    remote_description(remote),
                    true,
                    p,
                )
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.close_picker(Some(tx));
                }),
            );
        } else {
            panel = panel.child(
                menu_row(
                    "workspace-current",
                    &icons::FOLDER,
                    s.project(),
                    s.workspace_root.display().to_string(),
                    true,
                    p,
                )
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.close_picker(Some(tx));
                }),
            );
        }
    }
    panel = panel.child(section_label(s.tr("最近项目", "Recent projects"), p));
    let recents = recent_entries(s);
    if recents.is_empty() {
        panel = panel.child(el().w_full().px(10.).py(7.).child(hint(
            s.tr("暂无最近项目", "No recent projects yet"),
            p.fg_muted,
        )));
    }
    for (idx, path) in recents.into_iter().enumerate() {
        let title = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| path.display().to_string());
        let description = path.display().to_string();
        panel = panel.child(
            menu_row(
                format!("workspace-recent-{idx}"),
                &icons::FOLDER,
                title,
                description,
                false,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.close_picker(None);
                if let Err(err) = s.open_local_project(path.clone()) {
                    s.status_notice = err;
                }
            }),
        );
    }
    panel = panel
        .child(divider(p))
        .child(section_label(s.tr("远程工作区", "Remote workspaces"), p));
    let all_hosts = s.hosts.saved_hosts();
    let had_hosts = !all_hosts.is_empty();
    let current_remote = s.remote.as_ref();
    let hosts: Vec<_> = all_hosts
        .into_iter()
        .enumerate()
        .filter(|(_, (_, target))| current_remote != Some(target))
        .collect();
    if hosts.is_empty() {
        let empty = if had_hosts {
            s.tr("暂无其他远程主机", "No other remote hosts configured")
        } else {
            s.tr("还没有配置远程主机", "No remote hosts configured yet")
        };
        panel = panel.child(el().w_full().px(10.).py(7.).child(hint(empty, p.fg_muted)));
    }
    for (idx, (alias, target)) in hosts {
        let description = remote_description(&target);
        panel = panel.child(
            menu_row(
                format!("workspace-remote-{idx}"),
                &icons::GLOBE,
                alias,
                description,
                false,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.close_picker(Some(tx));
                if let Err(err) = s.open_remote_workspace(target.clone(), tx) {
                    s.status_notice = err;
                }
            }),
        );
    }
    panel = panel
        .child(
            menu_row(
                "workspace-remote-manage",
                &icons::SETTINGS,
                s.tr("管理远程主机…", "Manage remote hosts…"),
                s.tr("添加、编辑或移除 SSH 主机", "Add, edit or remove SSH hosts"),
                false,
                p,
            )
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.close_picker(Some(tx));
                s.open_hosts(Some(tx));
            }),
        )
        .child(divider(p))
        .child(
            menu_row(
                "workspace-new-project",
                &icons::PLUS,
                s.tr("新建项目", "New project"),
                s.tr(
                    "选择文件夹或连接远程主机，在新会话中打开",
                    "Choose a folder or remote host in a new session",
                ),
                false,
                p,
            )
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.close_picker(Some(tx));
                s.open_new_project();
            }),
        )
        .child(
            menu_row(
                "workspace-no-project",
                &icons::CUBE,
                s.tr("无项目", "No project"),
                s.tr(
                    "不关联文件夹，快速提问或头脑风暴",
                    "No folder attached; quick questions and brainstorming",
                ),
                s.no_project,
                p,
            )
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.close_picker(Some(tx));
                if let Err(err) = s.enter_no_project() {
                    s.status_notice = err;
                }
            }),
        );
    Some(
        panel
            .anchored_fit("composer-project", Side::Top, Align::Start, 6.0)
            .role("menu")
            .label(s.tr("工作区", "Workspace"))
            .modal_tx(true, |s: &mut DesktopState, tx: &mut Tx| {
                s.close_picker(Some(tx));
            }),
    )
}

fn tab_button(key: &'static str, label: &str, selected: bool, p: &Palette) -> El {
    el().key(key)
        .label(label.to_string())
        .grow(1.)
        .h(30.)
        .center()
        .radius(8.)
        .fill(if selected { p.panel } else { p.elevated })
        .hover_fill(p.hover)
        .press_fill(p.press)
        .child(
            text(label.to_string())
                .font(ui_text(12.5, 500., 18.))
                .color(if selected {
                    p.fg_primary
                } else {
                    p.fg_secondary
                }),
        )
}

/// 新建项目弹窗：本地选文件夹，或选择已配置的远程主机。
pub(super) fn new_project_modal(s: &DesktopState, p: &Palette) -> Option<El> {
    let dialog = s.new_project.as_ref()?;
    let mut card = col()
        .key("new-project-card")
        .w_full()
        .min_w(0.)
        .gap(10.)
        .child(
            row()
                .w_full()
                .h(34.)
                .center_y()
                .gap(8.)
                .child(glyph(&icons::FOLDER_OPEN, p.fg_primary))
                .child(
                    text(s.tr("创建项目", "Create project"))
                        .font(ui_text(15., 600., 22.))
                        .color(p.fg_primary),
                )
                .child(el().grow(1.))
                .child(
                    tool(p, "new-project-close", s.tr("关闭", "Close"), &icons::CLOSE).on_press(
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.new_project = None;
                            s.blur_text_inputs(Some(tx));
                        },
                    ),
                ),
        )
        .child(
            hint(
                s.tr(
                    "选择一个文件夹作为新工作区，或在远程主机上打开项目。",
                    "Choose a folder as a new workspace, or open a project on a remote host.",
                ),
                p.fg_secondary,
            )
            .wrap(),
        )
        .child(
            row()
                .w_full()
                .h(36.)
                .px(3.)
                .py(3.)
                .gap(2.)
                .radius(10.)
                .fill(p.elevated)
                .border(1., p.border_subtle)
                .child(
                    tab_button(
                        "new-project-tab-local",
                        s.tr("此计算机", "This computer"),
                        dialog.tab == NewProjectTab::Local,
                        p,
                    )
                    .on_press(|s: &mut DesktopState| {
                        if let Some(dialog) = &mut s.new_project {
                            dialog.tab = NewProjectTab::Local;
                        }
                    }),
                )
                .child(
                    tab_button(
                        "new-project-tab-remote",
                        s.tr("远程", "Remote"),
                        dialog.tab == NewProjectTab::Remote,
                        p,
                    )
                    .on_press(|s: &mut DesktopState| {
                        if let Some(dialog) = &mut s.new_project {
                            dialog.tab = NewProjectTab::Remote;
                            dialog.error = None;
                        }
                    }),
                ),
        );
    match dialog.tab {
        NewProjectTab::Local => {
            let path = dialog.local_path.as_ref();
            let path_view = if let Some(path) = path {
                small(path.display().to_string(), p.fg_primary).wrap_anywhere()
            } else {
                hint(s.tr("尚未选择文件夹", "No folder selected yet"), p.fg_muted)
            };
            card = card.child(
                col()
                    .key("new-project-local")
                    .w_full()
                    .min_w(0.)
                    .gap(8.)
                    .child(
                        el().key("new-project-folder-path")
                            .w_full()
                            .min_w(0.)
                            .px(12.)
                            .py(10.)
                            .radius(10.)
                            .fill(p.elevated)
                            .border(1., p.border_subtle)
                            .child(path_view),
                    )
                    .child(
                        hint(
                            s.tr(
                                "打开后在新会话中开始，当前工作区保留在后台。",
                                "Opens in a new session; the current workspace stays in the background.",
                            ),
                            p.fg_secondary,
                        )
                        .wrap(),
                    ),
            );
        }
        NewProjectTab::Remote => {
            let hosts = s.hosts.saved_hosts();
            let mut list = col()
                .key("new-project-remote")
                .w_full()
                .min_w(0.)
                .max_h(220.)
                .gap(2.)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                });
            if hosts.is_empty() {
                list = list.child(
                    hint(
                        s.tr(
                            "还没有配置远程主机。添加主机后，它会出现在这里。",
                            "No remote hosts yet. Add a host and it will appear here.",
                        ),
                        p.fg_muted,
                    )
                    .wrap(),
                );
            }
            for (idx, (alias, target)) in hosts.into_iter().enumerate() {
                let description = remote_description(&target);
                list = list.child(
                    menu_row(
                        format!("new-project-host-{idx}"),
                        &icons::GLOBE,
                        alias,
                        description,
                        false,
                        p,
                    )
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        if let Err(err) = s.open_remote_workspace(target.clone(), tx)
                            && let Some(dialog) = &mut s.new_project
                        {
                            dialog.error = Some(err);
                        }
                    }),
                );
            }
            card = card.child(list);
        }
    }
    if let Some(error) = &dialog.error {
        card = card.child(
            text(error.clone())
                .key("new-project-error")
                .font(ui_text(12., 400., 18.))
                .color(p.danger)
                .wrap_anywhere(),
        );
    }
    let mut footer = row().w_full().min_w(0.).center_y().gap(8.);
    match dialog.tab {
        NewProjectTab::Local => {
            footer = footer
                .child(
                    files::button(
                        p,
                        "new-project-choose-folder",
                        s.tr("选择文件夹…", "Choose folder…"),
                    )
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        let options = FileDialogOptions {
                            directory: s.dialog_directory(),
                            ..Default::default()
                        };
                        tx.open_folder(options, |s: &mut DesktopState, result, _| {
                            let Some(dialog) = &mut s.new_project else {
                                return;
                            };
                            match result {
                                Ok(Some(path)) => {
                                    dialog.local_path = Some(path);
                                    dialog.error = None;
                                }
                                Err(err) => dialog.error = Some(err.to_string()),
                                _ => {}
                            }
                        });
                    }),
                )
                .child(el().grow(1.))
                .child(
                    files::button(p, "new-project-skip", s.tr("跳过", "Skip")).on_press(
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.new_project = None;
                            s.blur_text_inputs(Some(tx));
                        },
                    ),
                )
                .child(
                    primary(p, s.tr("打开项目", "Open project"))
                        .key("new-project-open")
                        .disabled(dialog.local_path.is_none())
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            let Some(path) =
                                s.new_project.as_ref().and_then(|d| d.local_path.clone())
                            else {
                                return;
                            };
                            s.blur_text_inputs(Some(tx));
                            if let Err(err) = s.open_local_project(path)
                                && let Some(dialog) = &mut s.new_project
                            {
                                dialog.error = Some(err);
                            }
                        }),
                );
        }
        NewProjectTab::Remote => {
            footer = footer
                .child(
                    files::button(p, "new-project-add-host", s.tr("添加主机…", "Add host…"))
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.open_hosts(Some(tx));
                        }),
                )
                .child(el().grow(1.))
                .child(
                    files::button(p, "new-project-skip", s.tr("跳过", "Skip")).on_press(
                        |s: &mut DesktopState, tx: &mut Tx| {
                            s.new_project = None;
                            s.blur_text_inputs(Some(tx));
                        },
                    ),
                );
        }
    }
    card = card.child(footer);
    Some(files::modal(
        p,
        "new-project-backdrop",
        card,
        |s: &mut DesktopState, tx: &mut Tx| {
            s.new_project = None;
            s.blur_text_inputs(Some(tx));
        },
    ))
}
