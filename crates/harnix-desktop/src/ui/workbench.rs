use super::*;
use icons as i;
use rune::Icon;

#[derive(Clone, Copy, Default)]
pub(super) struct WorkbenchLayout {
    pub title_inset: f32,
    pub chrome_insets: ChromeInsets,
    pub blur_allowed: bool,
    pub width: f32,
    pub height: f32,
    pub stage: f32,
    pub drawer: f32,
    pub mobile: bool,
    pub overlay: bool,
    pub rail: bool,
    pub maximized: bool,
    pub corner_float: bool,
}
impl WorkbenchLayout {
    fn new(s: &DesktopState, width: f32, height: f32) -> Self {
        let mobile = width <= 760.;
        let maximized = s.drawer_open
            && s.terminal_max
            && matches!(s.drawer_tab, DrawerTab::Remote | DrawerTab::Terminal)
            && (!mobile || s.mobile_panel);
        let overlay = width < 1060. || s.drawer_open && s.drawer_wide;
        let rail = !maximized
            && if overlay {
                s.overlay_open
            } else {
                s.left_rail_open
            };
        let available = width
            - if rail && !overlay {
                s.left_rail_width + 1.
            } else {
                0.
            };
        let requested = if s.drawer_manual {
            s.drawer_width
        } else {
            width * if s.drawer_wide { 0.66 } else { 0.4 }
        };
        let drawer = if mobile || maximized {
            width
        } else if s.drawer_open {
            requested.clamp(320., (available - 361.).min(width * 0.72))
        } else {
            0.
        };
        let stage = if mobile {
            width
        } else {
            available - if s.drawer_open { drawer + 1. } else { 0. }
        };
        let corner_float = s.mode == AppMode::FullWorkspace
            && !mobile
            && !s.drawer_open
            && s.subagent_dock_open
            && stage >= 700.;
        Self {
            title_inset: 0.,
            chrome_insets: ChromeInsets::default(),
            blur_allowed: false,
            width,
            height,
            stage,
            drawer,
            mobile,
            overlay,
            rail,
            maximized,
            corner_float,
        }
    }
    pub fn gutter(self) -> f32 {
        if self.stage <= 590. { 12. } else { 20. }
    }
    pub fn thread_margin(self) -> f32 {
        self.gutter().max((self.stage - 720.) / 2.)
    }
    pub fn thread_margins(self) -> (f32, f32) {
        let m = self.thread_margin();
        (m, m)
    }
    /// 扣除左右窗口控制按钮占用（如 macOS 红绿灯或 Windows 标题栏按钮）后的可用顶栏宽度。
    pub fn titlebar_usable_width(self) -> f32 {
        (self.width - self.chrome_insets.leading - self.chrome_insets.trailing).max(0.)
    }
}

impl DesktopState {
    pub(super) fn tr(&self, zh: &'static str, en: &'static str) -> &'static str {
        if self.locale == Locale::ZhCn { zh } else { en }
    }
    pub(super) fn project(&self) -> String {
        if self.no_project {
            return self.tr("无项目", "No project").to_owned();
        }
        let path = self.workspace_root_str();
        Path::new(&path)
            .file_name()
            .and_then(|x| x.to_str())
            .unwrap_or(&path)
            .to_owned()
    }
    pub(super) fn host(&self) -> String {
        if self.snapshot.is_remote {
            format!("ssh:{}", self.remote_name())
        } else {
            self.tr("本机", "Local").into()
        }
    }
    pub(super) fn open_launcher(&mut self) {
        if self.mode == AppMode::LiteSingleFile {
            return;
        }
        if self.settings_open {
            self.leave_settings();
        }
        self.close_picker(None);
        self.blur_text_inputs(None);
        self.command_palette_open = false;
        self.global_search_open = false;
        self.launcher_open = true;
        self.overlay_open = false;
    }
    pub(super) fn close_launcher(&mut self) {
        self.launcher_open = false;
        self.blur_text_inputs(None);
        self.close_picker(None);
    }
    pub(super) fn open_global_search(&mut self) {
        if self.mode == AppMode::LiteSingleFile {
            return;
        }
        if self.settings_open {
            self.leave_settings();
        }
        self.close_picker(None);
        self.blur_text_inputs(None);
        self.command_palette_open = false;
        self.launcher_open = false;
        self.global_search_open = true;
        self.overlay_open = false;
    }
    pub(super) fn close_global_search(&mut self) {
        self.global_search_open = false;
        self.blur_text_inputs(None);
        self.close_picker(None);
    }
    /// 所有“打开全文搜索”的入口都走这里：开弹窗、把焦点放进搜索框，
    /// 已有搜索词时重新发一次搜索，避免各入口行为不一致。
    pub(super) fn open_global_search_with_focus(
        &mut self,
        mut tx: Option<&mut Tx>,
        select_all: bool,
    ) {
        self.open_global_search();
        self.blur_text_inputs(tx.as_deref_mut());
        if let Some(tx) = tx {
            tx.focus("search-input", select_all);
        }
        if !self.search_input.text.is_empty() {
            self.trigger_search();
        }
    }
    fn workspace_tab_blocked(&mut self, tab: DrawerTab) -> bool {
        if !self.no_project
            || !matches!(
                tab,
                DrawerTab::Files
                    | DrawerTab::Remote
                    | DrawerTab::Transfer
                    | DrawerTab::Git
                    | DrawerTab::Terminal
                    | DrawerTab::Lsp
            )
        {
            return false;
        }
        self.status_notice = self
            .tr(
                "无项目状态下不可用，请先打开或新建项目。",
                "Unavailable without a project. Open or create one first.",
            )
            .into();
        true
    }
    pub(super) fn show_tab(&mut self, tab: DrawerTab) -> bool {
        if self.mode == AppMode::LiteSingleFile {
            return false;
        }
        match tab {
            DrawerTab::Launcher => {
                self.open_launcher();
                return true;
            }
            DrawerTab::Search => {
                self.open_global_search();
                return true;
            }
            DrawerTab::Settings => {
                self.open_settings(self.settings_section);
                return true;
            }
            _ => {}
        }
        if self.workspace_tab_blocked(tab) {
            return false;
        }
        self.close_picker(None);
        self.launcher_open = false;
        self.global_search_open = false;
        self.settings_open = false;
        self.drawer_tabs.retain(|t| *t != DrawerTab::Settings);
        self.drawer_open = true;
        self.drawer_tab = tab;
        self.mobile_panel = true;
        self.overlay_open = false;
        self.terminal_max = false;
        if !self.drawer_tabs.contains(&tab) {
            self.drawer_tabs.push(tab)
        }
        true
    }
    pub(super) fn leave_settings(&mut self) {
        self.close_picker(None);
        self.settings_open = false;
        self.drawer_tabs.retain(|t| *t != DrawerTab::Settings);
        if self.drawer_tab == DrawerTab::Settings {
            self.drawer_tab = DrawerTab::Files
        }
    }
    /// 切换右上角悬浮任务窗；窄窗回退到右侧子任务抽屉，右侧抽屉开启时优先收起抽屉并呼出悬浮窗。
    pub(super) fn toggle_corner_task_dock(&mut self) {
        let layout = self.last_layout.get();
        let available_stage = layout.stage
            + if self.drawer_open && !layout.mobile {
                layout.drawer + 1.
            } else {
                0.
            };
        if layout.mobile || available_stage < 700. {
            self.show_tab(DrawerTab::Subagents);
        } else if self.drawer_open {
            self.drawer_open = false;
            self.subagent_dock_open = true;
        } else {
            self.subagent_dock_open = !self.subagent_dock_open;
        }
    }
    pub(super) fn activate_tab(&mut self, tab: DrawerTab) -> bool {
        match tab {
            DrawerTab::Launcher => {
                self.open_launcher();
                self.trigger_config_inspect(None);
                return true;
            }
            DrawerTab::Search => {
                self.open_global_search();
                return true;
            }
            DrawerTab::Settings => {
                self.open_settings(self.settings_section);
                return true;
            }
            _ => {}
        }
        if !self.show_tab(tab) {
            return false;
        }
        match tab {
            DrawerTab::Review => self.trigger_agent_refresh(),
            DrawerTab::Git => self.trigger_git_status(),
            DrawerTab::Lsp => self.trigger_lsp_query("diagnostics", String::new()),
            DrawerTab::Remote | DrawerTab::Terminal => {
                self.terminal.page = 0;
                if !self.pty_attached && self.snapshot.connected && !self.snapshot.sftp_only {
                    self.trigger_pty_open_or_reattach(self.pty_session_id.unwrap_or(0));
                }
                self.trigger_port_forward_list();
                if let Some(client) = &self.client {
                    client.request_event_poll(self.snapshot.event_cursor);
                }
            }
            DrawerTab::Transfer => self.list_transfer_files(),
            DrawerTab::Files if self.snapshot.is_remote && !self.remote_sftp_mode => {
                self.trigger_remote_fs_list(self.remote_cur_dir.clone())
            }
            DrawerTab::Launcher
            | DrawerTab::Files
            | DrawerTab::Search
            | DrawerTab::Settings
            | DrawerTab::Subagents => {}
        }
        true
    }
    fn close_panel(&mut self) {
        self.drawer_open = false;
        self.mobile_panel = false;
        self.terminal_max = false;
    }
    pub(super) fn pending_count(&self) -> usize {
        review::session_patches(self).len()
    }
}

pub(super) fn glyph(icon: &'static Icon, color: Color) -> El {
    rune::icon(icon, 14.).color(color)
}
pub(super) fn mark(p: &Palette, size: f32) -> El {
    let a = p.tokens.colors.action;
    el().size(size, size)
        .radius(size * 0.29)
        .border(1., c(a.brand_border))
        .fill(c(a.brand_bg))
        .center()
        .child(rune::icon(&i::LOGO, size * 0.58).color(c(a.brand)))
}
pub(super) fn line(p: &Palette) -> El {
    el().w_full().h(1.).fill(p.border_subtle)
}
pub(super) fn divider(p: &Palette) -> El {
    el().w(1.).h_full().fill(p.border_subtle)
}
pub(super) fn small(label: impl Into<String>, color: Color) -> El {
    text(label.into())
        .font(ui_text(12., 400., 18.))
        .color(color)
}
pub(super) fn hint(label: impl Into<String>, color: Color) -> El {
    text(label.into())
        .font(ui_text(11., 400., 16.))
        .color(color)
}
pub(super) fn tool(p: &Palette, key: &str, label: &str, icon: &'static Icon) -> El {
    el().key(key.to_string())
        .label(label.to_string())
        .help(label.to_string())
        .size(30., 30.)
        .center()
        .radius(9.)
        .hover_fill(p.hover)
        .press_fill(p.press)
        .child(glyph(icon, p.fg_secondary))
}
pub(super) fn primary(p: &Palette, label: impl Into<String>) -> El {
    el().h(32.)
        .px(14.)
        .radius(9.)
        .center()
        .fill(p.blue)
        .hover_fill(c(p.tokens.colors.action.primary_hover))
        .press_fill(c(p.tokens.colors.action.primary_hover))
        .child(small(label, Color::WHITE))
}
pub(super) fn badge(p: &Palette, label: impl Into<String>, color: Color) -> El {
    el().h(20.)
        .px(8.)
        .radius(999.)
        .center()
        .fill(color.alpha(0.12))
        .border(1., color.alpha(0.34))
        .hover_border(p.border_strong)
        .child(hint(label, color))
}
pub(super) fn kbd(p: &Palette, key: &str) -> El {
    let key = if cfg!(target_os = "macos") {
        key.to_string()
    } else {
        key.replace('⌘', "Ctrl+")
            .replace('⇧', "Shift+")
            .replace('⌥', "Alt+")
    };
    el().px(6.)
        .h(20.)
        .radius(6.)
        .center()
        .border(1., p.border_subtle)
        .fill(p.elevated)
        .child(hint(key, p.fg_secondary))
}
pub(super) fn dot(color: Color) -> El {
    el().size(6., 6.).radius(3.).fill(color)
}
pub(super) fn scroll_column(key: &str) -> El {
    col()
        .key(key.to_string())
        .w_full()
        .grow(1.)
        .min_h(0.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
}

#[derive(Clone, Copy)]
pub(super) enum Split {
    Rail,
    Drawer,
    Tree,
}
pub(super) fn splitter(p: &Palette, which: Split) -> El {
    let l = p.layout;
    let metrics = p.tokens.layout;
    let (key, initial, min, max, reset) = match which {
        Split::Rail => (
            "left-splitter",
            metrics.left_rail_default,
            metrics.left_rail_min,
            metrics.left_rail_max,
            metrics.left_rail_default,
        ),
        Split::Drawer => (
            "right-splitter",
            l.drawer,
            320.,
            l.width * 0.72,
            l.width * 0.4,
        ),
        Split::Tree => ("tree-splitter", 210., 150., 340., 210.),
    };
    let set = move |s: &mut DesktopState, v: f32, manual: bool| match which {
        Split::Rail => s.left_rail_width = v,
        Split::Drawer => {
            s.drawer_manual = manual;
            s.drawer_width = v;
            if !manual {
                s.drawer_wide = false;
            }
        }
        Split::Tree => s.tree_width = v,
    };
    divider(p).key(format!("{key}-border")).child(
        el().absolute(-2., 0.)
            .key(key)
            .w(metrics.splitter_hit_width)
            .h_full()
            .cursor(Cursor::ResizeEw)
            .hover_fill(p.accent.alpha(0.52))
            .on_drag(
                move |s: &mut DesktopState, d: &mut Drag, _: &mut Tx| match d.phase {
                    Phase::Down => {
                        d.data = match which {
                            Split::Rail => s.left_rail_width,
                            Split::Tree => s.tree_width,
                            _ => initial,
                        }
                    }
                    Phase::Move => set(
                        s,
                        (d.data
                            + if matches!(which, Split::Drawer) {
                                -d.dx
                            } else {
                                d.dx
                            })
                        .clamp(min, max),
                        true,
                    ),
                    Phase::Up => {}
                },
            )
            .on_double_press(move |s: &mut DesktopState| set(s, reset, false)),
    )
}

fn panel_panic_fallback(
    p: &Palette,
    locale: Locale,
    boundary_key: &'static str,
    title: &'static str,
    report: &rune::PanicReport,
) -> El {
    let detail = if report.message().trim().is_empty() {
        if locale == Locale::ZhCn {
            "界面渲染时遇到异常，其余区域仍可继续使用。"
        } else {
            "A rendering issue occurred. Other panels remain usable."
        }
        .to_string()
    } else {
        report.message().to_string()
    };
    let reload_label = if locale == Locale::ZhCn {
        "重新加载面板"
    } else {
        "Reload panel"
    };
    col()
        .key(format!("{boundary_key}-fallback"))
        .w_full()
        .grow(1.)
        .min_h(0.)
        .center()
        .px(20.)
        .py(20.)
        .child(
            col()
                .max_w(420.)
                .px(20.)
                .py(18.)
                .gap(8.)
                .radius(18.)
                .border(1., p.border_subtle)
                .fill(p.panel)
                .child(
                    text(title)
                        .font(ui_text(13., 600., 20.))
                        .color(p.fg_primary),
                )
                .child(hint(detail, p.fg_secondary).wrap_anywhere())
                .child(row().w_full().child(el().grow(1.)).child(
                    files::button(p, &format!("{boundary_key}-reload"), reload_label).on_press(
                        move |_: &mut DesktopState, tx: &mut Tx| {
                            tx.recover_panic_at(boundary_key);
                        },
                    ),
                )),
        )
}

pub(super) fn view(s: &DesktopState, cx: &mut Cx<DesktopState>) -> El {
    let (win_w, win_h) = cx.window_size();
    let mut layout = WorkbenchLayout::new(s, win_w, win_h);
    layout.chrome_insets = cx.chrome_insets();
    layout.title_inset = layout.chrome_insets.leading.max(cx.titlebar_inset());
    layout.blur_allowed = cx.blur_allowed();
    s.last_layout.set(layout);
    let mut tokens = ThemeTokens::for_kind(s.theme_kind);
    if let Some(color) = s.plugins.accent {
        tokens = tokens.with_plugin_accent(color);
    }
    let p = &Palette::from_tokens(tokens, layout);
    cx.caption_color(p.fg_secondary);
    let xs = ui_text(11., 400., 16.);
    let sm = ui_text(12., 400., 18.);
    let med = ui_text(12., 500., 18.);
    let body = ui_text(14., 400., tokens.typography.body_line_height);
    let code = ui_text(
        tokens.typography.code_size,
        400.,
        tokens.typography.code_line_height,
    )
    .mono();
    let mut root = col()
        .key("harnix-shell-root")
        .on_paste(editor_input::paste)
        .on_drop_files(files::drop_files)
        .w_full()
        .h_full()
        .fill(p.canvas)
        .child(custom_titlebar(s, p));
    let mut main = row().key("workspace-body").w_full().grow(1.).min_h(0.);
    if s.mode == AppMode::LiteSingleFile {
        main = main.child(build_center_editor(s, p, xs, sm, med, body, code));
    } else {
        if layout.rail && !layout.overlay {
            main = main.child(rail(s, p)).child(splitter(p, Split::Rail));
        }
        if !layout.maximized && (!layout.mobile || !s.mobile_panel) {
            let center_agent = rune::panic_boundary(
                "boundary-center-agent",
                (&s.agent_active_session_id, s.agent_timeline.len()),
                || build_center_agent(s, p, xs, sm, med, body, code),
                |report| {
                    panel_panic_fallback(
                        p,
                        s.locale,
                        "boundary-center-agent",
                        s.tr("对话面板暂时无法显示", "Conversation panel unavailable"),
                        report,
                    )
                },
            );
            main = main.child(center_agent);
        }
        if (layout.mobile && s.mobile_panel) || (!layout.mobile && s.drawer_open) {
            if !layout.mobile && !layout.maximized {
                main = main.child(splitter(p, Split::Drawer));
            }
            let inner = rune::panic_boundary(
                "boundary-right-drawer",
                (s.drawer_tab, s.active_tab),
                || match s.drawer_tab {
                    DrawerTab::Files => build_drawer_files(s, p, xs, sm, med, body, code),
                    DrawerTab::Review => build_drawer_review(s, p, xs, med, code),
                    DrawerTab::Subagents => turn::subagent_drawer_view(s, p, xs, sm, code),
                    DrawerTab::Remote | DrawerTab::Terminal => ssh_panel(s, p, xs, med),
                    DrawerTab::Transfer => transfer::view(s, p),
                    other => col().w_full().grow(1.).min_h(0.).px(12.).py(12.).child(
                        if other == DrawerTab::Git {
                            build_drawer_git(s, p, xs, med)
                        } else if other == DrawerTab::Lsp {
                            build_drawer_lsp(s, p, xs, med)
                        } else {
                            el()
                        },
                    ),
                },
                |report| {
                    panel_panic_fallback(
                        p,
                        s.locale,
                        "boundary-right-drawer",
                        s.tr("右侧面板暂时无法显示", "Side panel unavailable"),
                        report,
                    )
                },
            );
            let mut drawer = col()
                .key("right-drawer")
                .w(layout.drawer)
                .h_full()
                .fill(p.canvas)
                .clip_x();
            if !layout.maximized {
                drawer = drawer.child(drawer_header(s, p));
            }
            drawer = drawer.child(inner);
            if let Some(plugin_panels) = plugin_views::build_plugin_drawer_panels(s, p) {
                drawer = drawer.child(line(p)).child(plugin_panels);
            }
            main = main.child(drawer);
        }
        if layout.rail && layout.overlay {
            main = main
                .child(
                    el().absolute(0., 0.)
                        .w_full()
                        .h_full()
                        .fill(Color::BLACK.alpha(0.64))
                        .on_press(|s: &mut DesktopState| s.overlay_open = false),
                )
                .child(rail(s, p).absolute(0., 0.));
        }
    }
    root = root.child(main);
    if layout.mobile && s.mode == AppMode::FullWorkspace {
        let mut nav = row().w_full().h(44.).fill(p.panel);
        for (tab, name, ic) in [
            (None, "Agent", &i::MESSAGE),
            (
                Some(DrawerTab::Files),
                s.tr("文件 / Diff", "Files / Diff"),
                &i::FILE_CODE,
            ),
            (
                Some(DrawerTab::Remote),
                s.tr("SSH 终端", "SSH terminal"),
                &i::TERMINAL,
            ),
        ] {
            let active = if !s.mobile_panel {
                tab.is_none()
            } else if matches!(s.drawer_tab, DrawerTab::Remote | DrawerTab::Terminal) {
                tab == Some(DrawerTab::Remote)
            } else {
                tab == Some(DrawerTab::Files)
            };
            let color = if active { p.accent } else { p.fg_secondary };
            nav = nav.child(
                row()
                    .key(format!("mobile-{name}"))
                    .grow(1.)
                    .h_full()
                    .gap(5.)
                    .center()
                    .hover_fill(p.hover)
                    .press_fill(p.press)
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.terminal_max = false;
                        if let Some(t) = tab {
                            s.activate_tab(
                                if t == DrawerTab::Files && s.drawer_tab == DrawerTab::Review {
                                    DrawerTab::Review
                                } else {
                                    t
                                },
                            );
                        } else {
                            s.mobile_panel = false;
                        }
                    })
                    .child(glyph(ic, color))
                    .child(small(name, color)),
            );
        }
        root = root.child(nav);
    }
    root = root.child(statusbar(s, p));
    if s.files.pending.is_some() {
        root = root.child(files::overlay(s, p));
    } else if let Some(dialog) = &s.dialog {
        root = root.child(dialog.view(s, p));
    } else if s.command_palette_open {
        root = root.child(palette::view(s, p));
    } else if s.settings_open {
        root = root.child(rune::panic_boundary(
            "boundary-settings-modal",
            s.settings_section,
            || build_settings_modal(s, p, xs, sm, med),
            |report| {
                panel_panic_fallback(
                    p,
                    s.locale,
                    "boundary-settings-modal",
                    s.tr("设置窗口暂时无法显示", "Settings window unavailable"),
                    report,
                )
            },
        ));
    } else if s.launcher_open {
        root = root.child(rune::panic_boundary(
            "boundary-launcher-modal",
            s.workspace_root.clone(),
            || build_launcher_modal(s, p),
            |report| {
                panel_panic_fallback(
                    p,
                    s.locale,
                    "boundary-launcher-modal",
                    s.tr("工作台窗口暂时无法显示", "Workbench window unavailable"),
                    report,
                )
            },
        ));
    } else if s.global_search_open {
        root = root.child(rune::panic_boundary(
            "boundary-global-search-modal",
            s.search_input.text.clone(),
            || build_global_search_modal(s, p, xs, med),
            |report| {
                panel_panic_fallback(
                    p,
                    s.locale,
                    "boundary-global-search-modal",
                    s.tr(
                        "全局搜索窗口暂时无法显示",
                        "Global search window unavailable",
                    ),
                    report,
                )
            },
        ));
    } else if let Some(view) = workspaces::new_project_modal(s, p) {
        root = root.child(view);
    } else if let Some(overlay) = plugin_views::build_plugin_modal_and_toast(s, p) {
        root = root.child(overlay);
    }
    for layer in popover::layers(s, p) {
        root = root.child(layer);
    }
    root
}

/// 一体化无边框自定义顶栏 + 自定义菜单栏（彻底取代 Windows / Linux 默认系统菜单栏，且不含冗余 Logo 文字）。
fn custom_titlebar(s: &DesktopState, p: &Palette) -> El {
    let l = p.layout;
    let bar_bg = settings_sidebar_bg(p);
    let mut left = row()
        .key("custom-titlebar-left")
        .h_full()
        .pl(if l.title_inset > 0. {
            l.title_inset + 6.
        } else {
            10.
        })
        .pr(6.)
        .gap(2.)
        .center_y();

    let usable_w = l.titlebar_usable_width();
    let compact_menu = usable_w <= 520.;
    for (kind, key, label) in [
        (TopMenuKind::File, "top-menu-file", s.tr("文件", "File")),
        (TopMenuKind::Edit, "top-menu-edit", s.tr("编辑", "Edit")),
        (TopMenuKind::View, "top-menu-view", s.tr("视图", "View")),
        (TopMenuKind::Help, "top-menu-help", s.tr("帮助", "Help")),
    ] {
        let open = s.picker_is(&PickerMenu::TopMenu(kind));
        left = left.child(
            el().key(key)
                .label(label)
                .h(26.)
                .px(if compact_menu { 5. } else { 8. })
                .center()
                .radius(6.)
                .fill(if open { p.overlay } else { Color::TRANSPARENT })
                .hover_fill(p.hover)
                .press_fill(p.press)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.toggle_picker(PickerMenu::TopMenu(kind), tx);
                })
                .child(small(
                    label,
                    if open { p.fg_primary } else { p.fg_secondary },
                )),
        );
    }

    if s.mode == AppMode::FullWorkspace {
        left = left.child(
            tool(
                p,
                "toggle-left-btn",
                t(s.locale, TextKey::ToggleLeftRail),
                &i::PANEL,
            )
            .size(28., 28.)
            .radius(7.)
            .on_press(move |s: &mut DesktopState| {
                if l.overlay {
                    s.overlay_open = !s.overlay_open;
                } else {
                    s.left_rail_open = !s.left_rail_open;
                }
            }),
        );
    }

    let center_title = if s.mode == AppMode::LiteSingleFile {
        s.active_tab_ref()
            .map(|tab| tab.title.clone())
            .unwrap_or_else(|| s.tr("单文件编辑", "Single file").to_string())
    } else {
        s.agent_sessions
            .iter()
            .find(|x| x.session_id == s.agent_active_session_id)
            .map(|x| x.title.as_str())
            .filter(|v| !v.is_empty())
            .unwrap_or(s.tr("新会话", "New session"))
            .to_string()
    };

    let mut center = row()
        .key("agent-center-header")
        .grow(1.)
        .min_w(0.)
        .h_full()
        .px(10.)
        .gap(6.)
        .center_y()
        .window_drag_thresholded();
    if s.mode == AppMode::FullWorkspace && !compact_menu {
        center = center.child(
            small(format!("{} /", s.project()), p.fg_muted)
                .max_w((usable_w * 0.22).max(80.))
                .truncate(),
        );
    }
    center = center.child(
        text(center_title)
            .font(ui_text(12.5, 500., 18.))
            .color(p.fg_primary)
            .truncate()
            .grow(1.)
            .shrink(),
    );

    let mut right = row()
        .key("custom-titlebar-right")
        .h_full()
        .pl(6.)
        .pr(if l.chrome_insets.trailing > 0. {
            l.chrome_insets.trailing + 8.
        } else {
            10.
        })
        .gap(6.)
        .center_y();

    if s.mode == AppMode::FullWorkspace {
        if usable_w > 640. {
            let compact = |v: u64| {
                if v >= 1000 {
                    format!("{}k", v / 1000)
                } else {
                    v.to_string()
                }
            };
            let mut ctx_text = if s.agent_context_window_tokens > 0 {
                format!(
                    "{} / {}",
                    compact(s.agent_active_context_tokens.max(s.context_tokens)),
                    compact(s.agent_context_window_tokens)
                )
            } else {
                compact(s.context_tokens)
            };
            if s.agent_estimated_cost_usd >= 0.0005 {
                ctx_text.push_str(&format!(" · ${:.3}", s.agent_estimated_cost_usd));
            }
            let pct = if s.agent_context_window_tokens > 0 {
                ((s.agent_active_context_tokens.saturating_mul(100))
                    / s.agent_context_window_tokens.max(1))
                .min(100)
            } else {
                0
            };
            let ring_color = if pct >= 85 {
                p.danger
            } else if pct >= 65 {
                p.advisor
            } else {
                p.accent
            };
            let mut meter =
                row()
                    .key("ctx-window-pill")
                    .label(s.tr(
                        "当前会话上下文占用，点击可压缩历史",
                        "Session context usage, click to compact",
                    ))
                    .help(s.tr(
                        "当前会话上下文占用，点击可压缩历史",
                        "Session context usage, click to compact",
                    ))
                    .h(26.)
                    .px(9.)
                    .gap(6.)
                    .center_y()
                    .radius(999.)
                    .border(
                        1.,
                        if pct >= 65 {
                            ring_color
                        } else {
                            p.border_subtle
                        },
                    )
                    .fill(p.panel)
                    .hover_fill(p.hover)
                    .hover_border(p.border_strong)
                    .press_fill(p.press)
                    .child(el().size(12., 12.).radius(6.).border(2., ring_color))
                    .child(text(ctx_text).font(ui_text(11., 400., 16.).mono()).color(
                        if pct >= 65 {
                            ring_color
                        } else {
                            p.fg_secondary
                        },
                    ));
            if s.agent_context_window_tokens > 0 {
                meter = meter.on_press(|s: &mut DesktopState| {
                    if s.agent_running {
                        s.status_notice = s
                            .tr(
                                "任务运行中，请等待本轮结束或暂停后再压缩上下文",
                                "Task is running; wait or pause before compacting context",
                            )
                            .to_string();
                    } else if !s.whole_workspace() {
                        s.readonly_notice();
                    } else if s.agent_active_session_id.is_empty() {
                        s.status_notice = s
                            .tr(
                                "当前尚无已保存会话，发送消息后可压缩上下文",
                                "No active session yet; send a message before compacting",
                            )
                            .to_string();
                    } else {
                        s.trigger_session_compact("");
                    }
                });
            }
            right = right.child(meter);
        }

        if let Some(sub_pill) = turn::subagent_header_pill(s, p) {
            right = right.child(sub_pill);
        }

        let drawer_label = if s.drawer_open {
            s.tr("收起右侧抽屉", "Close side drawer")
        } else {
            s.tr("展开右侧抽屉", "Open side drawer")
        };
        right = right.child(
            el().key("drawer-toggle-btn")
                .label(drawer_label)
                .help(drawer_label)
                .size(28., 28.)
                .center()
                .radius(7.)
                .fill(if s.drawer_open {
                    p.overlay
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(p.hover)
                .press_fill(p.press)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    if l.mobile {
                        s.show_tab(s.drawer_tab);
                    } else {
                        s.execute_command("view.toggle_drawer", None);
                    }
                })
                .child(glyph(
                    &i::PANEL_RIGHT,
                    if s.drawer_open {
                        p.fg_primary
                    } else {
                        p.fg_secondary
                    },
                )),
        );
    }

    col()
        .key("custom-titlebar")
        .w_full()
        .h(40.)
        .fill(bar_bg)
        .child(
            row()
                .w_full()
                .h(39.)
                .center_y()
                .child(left)
                .child(center)
                .child(right),
        )
        .child(line(p))
}

fn rail(s: &DesktopState, p: &Palette) -> El {
    let overlay = p.layout.overlay;
    let nav = |ic: &'static Icon, label: &str, key: &str| {
        row()
            .key(key.to_string())
            .label(label.to_string())
            .w_full()
            .h(32.)
            .px(10.)
            .center_y()
            .gap(10.)
            .radius(8.)
            .hover_fill(p.hover)
            .press_fill(p.press)
            .child(glyph(ic, p.fg_secondary))
            .child(
                text(label)
                    .font(ui_text(12.5, 500., 18.))
                    .color(p.fg_secondary),
            )
    };
    let actions = col()
        .w_full()
        .px(10.)
        .pt(8.)
        .gap(2.)
        .child(
            nav(&i::HOME, s.tr("工作台", "Workbench"), "rail-home")
                .fill(if s.launcher_open {
                    p.overlay
                } else {
                    settings_sidebar_bg(p)
                })
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.open_launcher();
                }),
        )
        .child(
            nav(
                &i::SEARCH,
                t(s.locale, TextKey::OpenCommandPalette),
                "rail-palette",
            )
            .child(el().grow(1.))
            .child(kbd(p, "⌘K"))
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.execute_command("workbench.command_palette", Some(tx))
            }),
        )
        .child(el().h(3.))
        .child(
            row()
                .key("new-session-btn")
                .w_full()
                .h(32.)
                .px(10.)
                .gap(10.)
                .center_y()
                .radius(8.)
                .fill(p.panel)
                .border(1., p.border_subtle)
                .hover_fill(p.overlay)
                .hover_border(p.border_strong)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.start_new_session();
                    tx.focus("agent-prompt-input", false);
                })
                .child(glyph(&i::PLUS, p.accent))
                .child(
                    text(s.tr("新建会话", "New session"))
                        .font(ui_text(12.5, 500., 18.))
                        .color(p.fg_primary),
                ),
        );
    let search = el().w_full().px(10.).child(
        row()
            .key("left-session-search-box")
            .w_full()
            .h(30.)
            .px(9.)
            .gap(7.)
            .center_y()
            .radius(8.)
            .fill(p.canvas)
            .border(
                1.,
                if s.session_search_input.focused {
                    p.accent
                } else {
                    p.border_subtle
                },
            )
            .child(glyph(&i::SEARCH, p.fg_muted))
            .child(
                single_line_field(
                    &s.session_search_input,
                    ui_text(12., 400., 18.),
                    "left-session-search",
                    s.tr("筛选会话或项目", "Filter sessions or projects"),
                    p,
                    |s| &mut s.session_search_input,
                )
                .shrink(),
            ),
    );
    let project = s.project();
    let q = s.session_search_input.text.trim().to_lowercase();
    let project_match = project.to_lowercase().contains(&q);
    let mut sessions = col().w_full().gap(2.);
    let mut count = 0;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let fresh = s.agent_active_session_id.is_empty();
    let new_title = s.tr("新会话", "New session");
    let iter = fresh.then_some(("", new_title, now)).into_iter().chain(
        s.agent_sessions
            .iter()
            .map(|x| (x.session_id.as_str(), x.title.as_str(), x.updated_ms / 1000)),
    );
    for (id, title, time) in iter {
        if !project_match && !title.to_lowercase().contains(&q) {
            continue;
        }
        count += 1;
        let elapsed = now.saturating_sub(time);
        let age = match elapsed {
            0..60 => s.tr("刚刚", "now").to_string(),
            60..3600 => format!("{}{}", elapsed / 60, s.tr(" 分钟前", "m")),
            3600..86400 => format!("{}{}", elapsed / 3600, s.tr(" 小时前", "h")),
            _ => format!("{}{}", elapsed / 86400, s.tr(" 天前", "d")),
        };
        let active = id == s.agent_active_session_id;
        let session_running = (!id.is_empty() && s.active_tasks.iter().any(|t| t.session_id == id))
            || (active && s.agent_running);
        let session_pending_grant = active
            && s.agent_status
                .as_ref()
                .is_some_and(|st| st.pending_grants.iter().any(|g| g.status == "pending"));
        let id = id.to_owned();
        let mut title_row = row().w_full().center_y().gap(6.);
        if session_running {
            title_row = title_row.child(dot(p.accent));
        } else if session_pending_grant {
            title_row = title_row.child(dot(p.advisor));
        }
        title_row = title_row.child(
            text(title.to_owned())
                .font(ui_text(12.5, if active { 600. } else { 400. }, 18.))
                .color(if active { p.fg_primary } else { p.fg_secondary })
                .grow(1.)
                .shrink()
                .truncate(),
        );
        if active && !id.is_empty() {
            let target = id.clone();
            title_row = title_row.child(
                tool(
                    p,
                    "delete-session",
                    s.tr("删除会话", "Delete session"),
                    &i::TRASH,
                )
                .size(18., 18.)
                .on_press(move |s: &mut DesktopState| s.delete_session(target.clone())),
            );
        }
        let card = col()
            .key(format!("session-{id}"))
            .w_full()
            .h(54.)
            .px(9.)
            .py(8.)
            .gap(3.)
            .radius(9.)
            .fill(if active {
                p.overlay
            } else {
                settings_sidebar_bg(p)
            })
            .hover_fill(p.hover)
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                if !id.is_empty() {
                    s.select_session(id.clone());
                }
            })
            .child(title_row)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(hint(s.host(), p.fg_muted).grow(1.).shrink().truncate())
                    .child(hint(age, p.fg_muted)),
            );
        sessions = sessions.child(card);
    }
    let list = scroll_column("sessions")
        .px(8.)
        .child(
            row()
                .w_full()
                .h(28.)
                .gap(7.)
                .px(8.)
                .center_y()
                .child(glyph(&i::FOLDER, p.fg_muted))
                .child(small(project, p.fg_muted).grow(1.).shrink().truncate())
                .child(hint(count.to_string(), p.fg_muted)),
        )
        .child(sessions);
    let mut rail_out = col()
        .key("left-rail")
        .w(if overlay {
            p.layout.width.min(284.)
        } else {
            s.left_rail_width
        })
        .h_full()
        .fill(settings_sidebar_bg(p))
        .clip_x()
        .child(actions)
        .child(el().h(8.))
        .child(search)
        .child(el().h(8.))
        .child(list);
    if let Some(plugin_sb) = plugin_views::build_plugin_sidebar_sections(s, p) {
        rail_out = rail_out.child(plugin_sb).child(line(p));
    }
    rail_out.child(line(p)).child(
        el().w_full().px(8.).py(7.).child(
            nav(&i::SETTINGS, s.tr("设置", "Settings"), "rail-settings")
                .child(el().grow(1.))
                .child(kbd(p, "⌘,"))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.open_settings(s.settings_section);
                }),
        ),
    )
}
impl DrawerTab {
    fn meta(self, s: &DesktopState) -> (&'static Icon, &'static str, &'static str, &'static str) {
        match self {
            Self::Launcher => (
                &i::HOME,
                s.tr("入口", "Home"),
                s.tr("工作台", "Workbench"),
                "",
            ),
            Self::Files => (
                &i::FILE_CODE,
                s.tr("文件", "Files"),
                s.tr("浏览文件", "Browse files"),
                "⌘P",
            ),
            Self::Review => (
                &i::DIFF,
                s.tr("审阅", "Review"),
                s.tr("审阅改动", "Review changes"),
                "⌘⇧R",
            ),
            Self::Subagents => (
                &i::BRANCH,
                s.tr("子任务", "Subagents"),
                s.tr("子任务详情", "Subagent details"),
                "",
            ),
            Self::Search => (
                &i::SEARCH,
                s.tr("搜索", "Search"),
                s.tr("全文搜索", "Search workspace"),
                "⌘⇧F",
            ),
            Self::Remote => (&i::TERMINAL, "SSH", s.tr("SSH 终端", "SSH terminal"), "⌘⌥T"),
            Self::Transfer => (
                &i::TRANSFER,
                s.tr("传输", "Transfer"),
                s.tr("文件传输 (SFTP)", "File transfer (SFTP)"),
                "⌘⌥F",
            ),
            Self::Settings => (
                &i::SETTINGS,
                s.tr("设置", "Settings"),
                s.tr("设置与扩展", "Settings & extensions"),
                "⌘,",
            ),
            Self::Terminal => (
                &i::TERMINAL,
                s.tr("终端", "Terminal"),
                s.tr("终端", "Terminal"),
                "⌘`",
            ),
            Self::Git => (&i::BRANCH, "Git", "Git", "⌘⇧G"),
            Self::Lsp => (&i::ZAP, "LSP", s.tr("LSP 诊断", "LSP diagnostics"), ""),
        }
    }
}
fn count_badge(p: &Palette, n: usize) -> El {
    el().h(17.)
        .px(5.)
        .center()
        .radius(9.)
        .fill(p.advisor.alpha(0.13))
        .child(hint(n.to_string(), p.advisor))
}
fn drawer_header(s: &DesktopState, p: &Palette) -> El {
    let mut strip = row()
        .key("drawer-tab-strip")
        .grow(1.)
        .min_w(0.)
        .h_full()
        .scroll_x()
        .clip_x();
    let mut tabs = s.drawer_tabs.clone();
    tabs.retain(|t| {
        !matches!(
            t,
            DrawerTab::Settings | DrawerTab::Launcher | DrawerTab::Search
        )
    });
    let active_is_drawer = !matches!(
        s.drawer_tab,
        DrawerTab::Settings | DrawerTab::Launcher | DrawerTab::Search
    );
    if active_is_drawer && !tabs.contains(&s.drawer_tab) {
        tabs.push(s.drawer_tab);
    }
    // 窄抽屉里优先露出当前标签。
    if active_is_drawer
        && (tabs
            .iter()
            .position(|t| *t == s.drawer_tab)
            .unwrap_or_default()
            + 1) as f32
            * 90.
            > p.layout.drawer - 90.
    {
        tabs.retain(|t| *t != s.drawer_tab);
        tabs.insert(0, s.drawer_tab);
    }
    for tab in tabs {
        let (ic, name, label, _) = tab.meta(s);
        let active = s.drawer_tab == tab;
        let color = if active { p.fg_primary } else { p.fg_secondary };
        let mut title = row()
            .key(format!("drawer-tab-{tab:?}"))
            .label(label)
            .h(33.)
            .px(8.)
            .gap(5.)
            .center_y()
            .radius(8.)
            .hover_fill(p.hover)
            .press_fill(p.press)
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.activate_tab(tab);
            })
            .child(glyph(ic, color))
            .child(small(name, color));
        if tab == DrawerTab::Review && s.pending_count() > 0 {
            title = title.child(count_badge(p, s.pending_count()));
        }
        if tab == DrawerTab::Files && s.tabs.iter().any(|t| t.doc.is_dirty()) {
            title = title.child(dot(p.advisor));
        }
        let close = tool(
            p,
            &format!("close-{tab:?}"),
            s.tr("关闭标签", "Close tab"),
            &i::CLOSE,
        )
        .size(20., 22.)
        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
            s.blur_text_inputs(Some(tx));
            let index = s.drawer_tabs.iter().position(|t| *t == tab).unwrap_or(0);
            s.drawer_tabs.retain(|t| *t != tab);
            if s.drawer_tab == tab {
                if let Some(next) = s.drawer_tabs.get(index).or(s.drawer_tabs.last()).copied() {
                    s.show_tab(next);
                } else {
                    s.close_panel();
                    s.drawer_tab = DrawerTab::Files;
                }
            }
        });
        strip = strip
            .child(
                row()
                    .key(format!("drawer-head-{tab:?}"))
                    .h_full()
                    .px(3.)
                    .py(6.)
                    .center_y()
                    .child(
                        row()
                            .h(33.)
                            .center_y()
                            .radius(9.)
                            .fill(if active { p.elevated } else { p.panel })
                            .child(title)
                            .child(close)
                            .child(el().w(4.)),
                    ),
            )
            .child(divider(p).key(format!("tab-line-{tab:?}")));
    }
    let mut header = row().w_full().h(45.).fill(p.panel).center_y();
    header = header.child(strip).child(
        tool(p, "drawer-add", s.tr("快捷入口", "Quick actions"), &i::PLUS).on_press(
            |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.open_launcher();
            },
        ),
    );
    if !p.layout.mobile {
        header = header.child(
            tool(
                p,
                "drawer-wide",
                s.tr("切换宽度", "Toggle width"),
                &i::WIDTH,
            )
            .on_press(DesktopState::toggle_drawer_width),
        );
    }
    col()
        .key("drawer-header")
        .w_full()
        .child(
            header
                .child(
                    tool(
                        p,
                        "drawer-close",
                        s.tr("关闭抽屉", "Close panel"),
                        &i::CLOSE,
                    )
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.blur_text_inputs(Some(tx));
                        s.close_panel();
                    }),
                )
                .child(el().w(6.)),
        )
        .child(line(p))
}

fn build_launcher_modal(s: &DesktopState, p: &Palette) -> El {
    const RADIUS: f32 = 18.;
    const BORDER: f32 = 1.;
    let modal_w = (p.layout.width - 96.).clamp(320., 760.);
    col()
        .key("launcher-modal-backdrop")
        .modal(false, |s: &mut DesktopState| s.close_launcher())
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .center()
        .px(((p.layout.width - modal_w) / 2.).max(12.))
        .py(24.)
        .child(with_backdrop_blur(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .fill(Color::BLACK.alpha(0.64))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.close_launcher();
                }),
            p,
            8.,
        ))
        .child(
            col()
                .key("launcher-modal")
                .w(modal_w)
                .h_full()
                .max_h(660.)
                .min_h(0.)
                .radius(RADIUS)
                .border(BORDER, p.border_strong)
                .border_layout()
                .fill(p.canvas)
                .shadow(28., 72., Color::BLACK.alpha(0.55))
                // 卡片自己吞掉空白处点击，避免穿透到后面的遮罩把弹窗关掉。
                .on_press(|_: &mut DesktopState, _: &mut Tx| {})
                .child(
                    col()
                        .w_full()
                        .grow(1.)
                        .min_h(0.)
                        .clip_rounded(RADIUS - BORDER)
                        .child(
                            row()
                                .key("launcher-modal-header")
                                .w_full()
                                .h(46.)
                                .px(16.)
                                .center_y()
                                .gap(8.)
                                .child(
                                    text(s.tr("工作台", "Workbench").to_string())
                                        .font(ui_text(13.5, 600., 19.))
                                        .color(p.fg_primary),
                                )
                                .child(el().grow(1.))
                                .child(
                                    tool(
                                        p,
                                        "launcher-close-btn",
                                        s.tr("关闭工作台", "Close workbench"),
                                        &i::CLOSE,
                                    )
                                    .on_press(
                                        |s: &mut DesktopState, tx: &mut Tx| {
                                            s.blur_text_inputs(Some(tx));
                                            s.close_launcher();
                                        },
                                    ),
                                ),
                        )
                        .child(line(p))
                        .child(launcher_body(s, p)),
                ),
        )
}

fn build_global_search_modal(s: &DesktopState, p: &Palette, xs: TextStyle, med: TextStyle) -> El {
    const RADIUS: f32 = 18.;
    const BORDER: f32 = 1.;
    let modal_w = (p.layout.width - 96.).clamp(320., 820.);
    col()
        .key("global-search-modal-backdrop")
        .modal(false, |s: &mut DesktopState| {
            s.close_global_search();
        })
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .center()
        .px(((p.layout.width - modal_w) / 2.).max(12.))
        .py(24.)
        .child(with_backdrop_blur(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .fill(Color::BLACK.alpha(0.64))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.close_global_search();
                }),
            p,
            8.,
        ))
        .child(
            col()
                .key("global-search-modal")
                .w(modal_w)
                .h_full()
                .max_h(680.)
                .min_h(0.)
                .radius(RADIUS)
                .border(BORDER, p.border_strong)
                .border_layout()
                .fill(p.canvas)
                .shadow(28., 72., Color::BLACK.alpha(0.55))
                // 卡片自己吞掉空白处点击，避免穿透到后面的遮罩把弹窗关掉。
                .on_press(|_: &mut DesktopState, _: &mut Tx| {})
                .child(
                    col()
                        .w_full()
                        .grow(1.)
                        .min_h(0.)
                        .clip_rounded(RADIUS - BORDER)
                        .child(
                            row()
                                .key("global-search-modal-header")
                                .w_full()
                                .h(46.)
                                .px(16.)
                                .center_y()
                                .gap(8.)
                                .child(
                                    text(s.tr("全局搜索", "Global search").to_string())
                                        .font(ui_text(13.5, 600., 19.))
                                        .color(p.fg_primary),
                                )
                                .child(el().grow(1.))
                                .child(
                                    tool(
                                        p,
                                        "global-search-close-btn",
                                        s.tr("关闭全局搜索", "Close global search"),
                                        &i::CLOSE,
                                    )
                                    .on_press(
                                        |s: &mut DesktopState, tx: &mut Tx| {
                                            s.blur_text_inputs(Some(tx));
                                            s.close_global_search();
                                        },
                                    ),
                                ),
                        )
                        .child(line(p))
                        .child(build_drawer_search(s, p, xs, med)),
                ),
        )
}

fn launcher_body(s: &DesktopState, p: &Palette) -> El {
    let branch = s
        .git_status
        .as_ref()
        .map(|g| g.branch.as_str())
        .filter(|b| !b.is_empty());
    let host = s.host();
    let heading = row()
        .key("launcher-workspace")
        .w_full()
        .h(48.)
        .px(6.)
        .center_y()
        .gap(12.)
        .child(
            el().size(42., 42.)
                .key("file-menu")
                .label(s.tr("文件与项目", "Files and projects"))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| files::command(s, "file.menu", tx))
                .radius(12.)
                .fill(p.accent_soft)
                .border(1., p.accent.alpha(0.30))
                .hover_fill(p.hover)
                .hover_border(p.accent)
                .press_fill(p.press)
                .center()
                .child(rune::icon(&i::FOLDER_OPEN, 22.).color(p.accent)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(4.)
                .child(
                    text(s.project())
                        .font(ui_text(18., 600., 24.))
                        .color(p.fg_primary)
                        .truncate(),
                )
                .child(
                    row()
                        .key("launcher-git-branch")
                        .px(7.)
                        .py(2.)
                        .gap(6.)
                        .radius(8.)
                        .center_y()
                        .hover_fill(p.hover)
                        .press_fill(p.press)
                        .help(s.tr("查看 Git 状态", "View Git status"))
                        .on_press(|s: &mut DesktopState| {
                            s.activate_tab(DrawerTab::Git);
                        })
                        .child(glyph(&i::BRANCH, p.fg_secondary))
                        .child(
                            small(
                                branch.map_or_else(|| host.clone(), |b| format!("{b} · {host}")),
                                p.fg_secondary,
                            )
                            .shrink()
                            .truncate(),
                        ),
                ),
        );
    let mut view = scroll_column("launcher-content")
        .px(18.)
        .py(16.)
        .child(heading)
        .child(el().h(19.))
        .child(
            row()
                .key("launcher-search")
                .h(40.)
                .w_full()
                .px(11.)
                .gap(10.)
                .center_y()
                .fill(p.panel)
                .border(1., p.border_subtle)
                .hover_border(p.accent)
                .radius(12.)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.execute_command("workbench.command_palette", Some(tx))
                })
                .child(glyph(&i::SEARCH, p.fg_secondary))
                .child(
                    small(
                        s.tr("搜索会话、文件或命令", "Search sessions, files or commands"),
                        p.fg_secondary,
                    )
                    .grow(1.)
                    .shrink()
                    .truncate(),
                )
                .child(kbd(p, "⌘K")),
        )
        .child(el().h(17.))
        .child(
            el().px(10.)
                .h(31.)
                .center_y()
                .child(small(s.tr("快捷操作", "Quick actions"), p.fg_secondary)),
        );
    for tab in [
        DrawerTab::Files,
        DrawerTab::Review,
        DrawerTab::Search,
        DrawerTab::Remote,
        DrawerTab::Transfer,
        DrawerTab::Settings,
    ] {
        let (ic, _, name, key) = tab.meta(s);
        let mut item = row()
            .key(format!("launcher-{tab:?}"))
            .label(name)
            .w_full()
            .h(40.)
            .px(12.)
            .gap(12.)
            .center_y()
            .radius(10.)
            .hover_fill(p.hover)
            .press_fill(p.press)
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                if tab == DrawerTab::Search {
                    s.open_global_search_with_focus(Some(tx), false);
                } else {
                    s.blur_text_inputs(Some(tx));
                    s.activate_tab(tab);
                }
            })
            .child(glyph(ic, p.fg_secondary))
            .child(
                text(name)
                    .font(ui_text(13., 400., 19.))
                    .color(p.fg_primary)
                    .shrink()
                    .truncate(),
            );
        if tab == DrawerTab::Review && s.pending_count() > 0 {
            item = item.child(count_badge(p, s.pending_count()));
        }
        view = view.child(item.child(el().grow(1.)).child(kbd(p, key)));
    }
    view = view
        .child(el().h(16.))
        .child(
            el().px(10.)
                .h(31.)
                .center_y()
                .child(small(s.tr("最近文件", "Recent files"), p.fg_secondary)),
        )
        .child(line(p))
        .child(el().h(4.));
    if s.tabs.is_empty() {
        view = view.child(
            el().px(12.)
                .py(12.)
                .child(small(s.tr("暂无最近文件", "No recent files"), p.fg_muted)),
        );
    }
    for (idx, tab) in s.tabs.iter().enumerate().rev() {
        let path = tab
            .path
            .strip_prefix(&s.workspace_root)
            .unwrap_or(&tab.path);
        let mut file = row()
            .key(format!("recent-{idx}"))
            .label(tab.path.to_string_lossy().into_owned())
            .w_full()
            .h(40.)
            .gap(10.)
            .px(12.)
            .center_y()
            .radius(10.)
            .hover_fill(p.hover)
            .press_fill(p.press)
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.active_tab = idx;
                s.show_tab(DrawerTab::Files);
                s.sync_active_tab_to_lsp("open");
            })
            .child(glyph(
                if tab.highlighter.language() == LanguageId::Markdown {
                    &i::FILE_TEXT
                } else {
                    &i::FILE_CODE
                },
                p.fg_secondary,
            ))
            .child(small(tab.title.clone(), p.fg_primary).shrink().truncate())
            .child(
                hint(
                    path.parent().unwrap_or(Path::new("")).display().to_string(),
                    p.fg_muted,
                )
                .grow(1.)
                .shrink()
                .truncate(),
            );
        if tab.doc.is_dirty() {
            file = file.child(badge(p, "M", p.advisor));
        }
        if tab.highlighter.is_degraded() {
            file = file.child(badge(p, s.tr("大文件", "Large file"), p.advisor));
        }
        view = view.child(file);
    }
    if !s.last_module_output.is_empty() {
        view = view.child(small(s.last_module_output.clone(), p.safe));
    }
    view
}

fn statusbar(s: &DesktopState, p: &Palette) -> El {
    let lite = s.mode == AppMode::LiteSingleFile;
    let snap = &s.snapshot;
    let (label, color) = if lite {
        (
            s.tr(
                "轻量模式 · 本地直写 · 未启动 harnixd",
                "Lite · Local file · harnixd offline",
            )
            .to_owned(),
            p.safe,
        )
    } else if snap.connected {
        (
            if snap.sftp_only {
                "SFTP".to_owned()
            } else if snap.is_remote {
                format!("SSH · {}", s.remote_name())
            } else {
                s.tr("本机 · 已连接", "Local · Connected").to_owned()
            },
            if snap.is_remote { p.remote } else { p.safe },
        )
    } else {
        (
            snap.status_label.clone(),
            if snap.connecting || snap.reconnecting {
                p.advisor
            } else {
                p.danger
            },
        )
    };
    let mut bar = row()
        .w_full()
        .h(23.)
        .px(12.)
        .gap(12.)
        .center_y()
        .fill(p.panel)
        .child(
            row()
                .key("connection-status")
                .h(21.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(6.)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .help(s.tr("查看远程主机与连接", "View remote hosts and connection"))
                .on_press(|s: &mut DesktopState| {
                    if s.mode == AppMode::FullWorkspace {
                        s.activate_tab(DrawerTab::Remote);
                    }
                })
                .child(dot(color))
                .child(
                    hint(label, if lite { p.fg_secondary } else { color })
                        .shrink()
                        .truncate(),
                )
                .shrink(),
        );
    if !lite {
        if let Some(g) = &s.git_status {
            bar = bar.child(
                row()
                    .key("status-git-branch")
                    .label(g.branch.clone())
                    .h(21.)
                    .px(8.)
                    .center_y()
                    .radius(6.)
                    .hover_fill(p.hover)
                    .press_fill(p.press)
                    .shrink()
                    .on_press(|s: &mut DesktopState| {
                        s.activate_tab(DrawerTab::Git);
                    })
                    .child(hint(g.branch.clone(), p.fg_secondary).shrink().truncate()),
            );
        }
        if s.pending_count() > 0 {
            bar = bar.child(
                row()
                    .key("status-pending")
                    .h(21.)
                    .px(8.)
                    .center_y()
                    .radius(6.)
                    .hover_fill(p.hover)
                    .press_fill(p.press)
                    .shrink()
                    .on_press(|s: &mut DesktopState| {
                        s.activate_tab(DrawerTab::Review);
                    })
                    .child(hint(
                        format!("● {} {}", s.pending_count(), s.tr("个文件待审", "pending")),
                        p.advisor,
                    )),
            );
        }
        if !s.lsp_diagnostics.is_empty() {
            bar = bar.child(
                row()
                    .key("status-lsp")
                    .h(21.)
                    .px(8.)
                    .center_y()
                    .radius(6.)
                    .hover_fill(p.hover)
                    .press_fill(p.press)
                    .shrink()
                    .on_press(|s: &mut DesktopState| {
                        s.activate_tab(DrawerTab::Lsp);
                    })
                    .child(hint(format!("LSP {}", s.lsp_diagnostics.len()), p.advisor)),
            );
        }
    }
    if let Some(plugin_st) = plugin_views::build_plugin_statusbar_items(s, p) {
        bar = bar.child(plugin_st);
    }
    bar = bar.child(
        hint(s.status_notice.clone(), p.fg_secondary)
            .key("status-notice")
            .grow(1.)
            .shrink()
            .truncate(),
    );
    if let Some(tab) = s.active_tab_ref() {
        let pos = tab.caret_pos();
        let info = if tab.markdown_preview {
            s.tr("预览模式", "Preview").to_owned()
        } else {
            format!("Ln {}, Col {} (UTF-16)", pos.line + 1, pos.column_utf16 + 1)
        };
        bar = bar.child(
            text(info)
                .font(ui_text(11., 400., 16.).mono())
                .color(p.fg_secondary)
                .shrink()
                .truncate(),
        );
        if !p.layout.mobile {
            use harnix_editor::{LineEnding, TextEncoding};
            let encoding = match tab.doc.encoding() {
                TextEncoding::Utf8 => "UTF-8",
                TextEncoding::Utf8Bom => "UTF-8 BOM",
                TextEncoding::Utf16LeBom => "UTF-16 LE",
                TextEncoding::Utf16BeBom => "UTF-16 BE",
            };
            let eol = match tab.doc.line_ending() {
                LineEnding::Lf => "LF",
                LineEnding::Crlf => "CRLF",
            };
            bar = bar.child(hint(format!("{encoding}  ·  {eol}"), p.fg_secondary));
        }
    }
    col()
        .key("statusbar")
        .w_full()
        .h(p.tokens.layout.statusbar_height)
        .child(line(p))
        .child(bar)
}

fn ssh_panel(s: &DesktopState, p: &Palette, xs: TextStyle, med: TextStyle) -> El {
    let mut panel = col().w_full().grow(1.).min_h(0.).fill(p.panel);
    let active = s.snapshot.connected;
    let host = if s.snapshot.is_remote {
        s.remote_name()
    } else {
        s.tr("选择 SSH 主机", "Select SSH host").to_string()
    };
    let color = if active { p.remote } else { p.danger };
    let mut title = row()
        .w_full()
        .h(42.)
        .gap(8.)
        .px(14.)
        .center_y()
        .child(glyph(&i::SERVER, color))
        .child(
            row()
                .key("ssh-host-picker")
                .center_y()
                .gap(6.)
                .shrink()
                .h(30.)
                .px(8.)
                .radius(8.)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .help(s.tr("选择 SSH 主机", "Select SSH host"))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| s.open_hosts(Some(tx)))
                .child(
                    text(host)
                        .font(ui_text(15., 600., 21.))
                        .color(p.fg_primary)
                        .truncate()
                        .shrink(),
                )
                .child(glyph(&i::CHEVRON_DOWN, p.fg_secondary)),
        )
        .child(dot(color))
        .child(
            hint(s.snapshot.status_label.clone(), color)
                .grow(1.)
                .shrink()
                .truncate(),
        );
    if s.snapshot.is_remote {
        title = title.child(
            small(
                if active {
                    s.tr("断开", "Disconnect")
                } else {
                    s.tr("连接", "Connect")
                },
                p.fg_secondary,
            )
            .key("ssh-toggle")
            .h(26.)
            .px(8.)
            .center_y()
            .radius(8.)
            .hover_fill(p.hover)
            .press_fill(p.press)
            .help(s.tr("连接或断开远程主机", "Connect or disconnect remote host"))
            .disabled(s.snapshot.connecting || s.snapshot.reconnecting)
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                if s.snapshot.connected {
                    s.disconnect_remote();
                } else if let Some(client) = &s.client {
                    client.reconnect();
                }
            }),
        );
    }
    panel = panel.child(title);
    if s.access.managed
        && (!s.whole_workspace()
            || s.access
                .state
                .as_ref()
                .is_some_and(|state| state.ticket != 0))
    {
        if let Some(applicant) = access::applicant(s, p) {
            panel = panel.child(
                row()
                    .key("ssh-lease-applicant")
                    .w_full()
                    .h(26.)
                    .px(14.)
                    .center_y()
                    .child(applicant),
            );
        }
        panel = panel.child(
            row()
                .key("ssh-lease-actions")
                .w_full()
                .h(32.)
                .px(14.)
                .center_y()
                .child(access::controls(s, p, "ssh")),
        );
    }
    if !p.layout.maximized {
        panel = panel
            .child(
                el().px(14.).h(25.).child(
                    small(
                        format!(
                            "{}    {}",
                            s.snapshot.endpoint_label,
                            s.workspace_root_str()
                        ),
                        p.fg_secondary,
                    )
                    .truncate(),
                ),
            )
            .child(
                row()
                    .px(14.)
                    .h(40.)
                    .center_y()
                    .gap(16.)
                    .child(
                        row()
                            .key("ssh-details")
                            .gap(6.)
                            .center_y()
                            .on_press(|s: &mut DesktopState| s.ssh_details = !s.ssh_details)
                            .child(glyph(
                                if s.ssh_details {
                                    &i::CHEVRON_DOWN
                                } else {
                                    &i::CHEVRON_RIGHT
                                },
                                p.fg_secondary,
                            ))
                            .child(small(
                                s.tr("连接详情", "Connection details"),
                                p.fg_secondary,
                            )),
                    )
                    .child(
                        row()
                            .gap(6.)
                            .center_y()
                            .on_press(|s: &mut DesktopState| {
                                s.activate_tab(DrawerTab::Transfer);
                            })
                            .child(glyph(&i::TRANSFER, p.fg_secondary))
                            .child(small(s.tr("文件传输", "Transfer"), p.fg_secondary)),
                    ),
            );
        if s.ssh_details {
            panel = panel.child(
                col()
                    .h(248.)
                    .w_full()
                    .px(12.)
                    .child(build_drawer_remote(s, p, xs, med)),
            );
        }
    }
    panel.child(line(p)).child(terminal::view(s, p, xs, med))
}
