use super::*;
use icons as i;

mod grid;
mod input;

pub(super) const KEYS: [&str; 2] = ["pty-screen", "pty-screen-split"];

#[derive(Default)]
pub(super) struct TerminalView {
    pub split: Option<u64>,
    pub grids: [grid::Grid; 2],
    pub input: TextEdit,
    pub drafts: HashMap<u64, String>,
    pub tools: bool,
    pub page: usize,
    focused: Option<bool>,
    selected: bool,
    preedit: String,
    pub focus_on_open: Option<bool>,
}

impl DesktopState {
    fn selected_pane(&self) -> bool {
        self.terminal.selected && self.terminal.split.is_some()
    }

    fn terminal_session(&self, second: bool) -> Option<u64> {
        if second {
            self.terminal.split
        } else {
            self.pty_session_id.filter(|_| self.pty_attached)
        }
    }

    fn terminal_ready(&self, second: bool) -> bool {
        self.snapshot.connected
            && self.whole_workspace()
            && !self.snapshot.sftp_only
            && self.terminal_session(second).is_some()
            && self.files.pending.is_none()
            && self.dialog.is_none()
            && !self.command_palette_open
    }

    pub(super) fn send_terminal(&mut self, second: bool, bytes: Vec<u8>) {
        if self.terminal_ready(second)
            && let Some(id) = self.terminal_session(second)
            && let Some(client) = &self.client
        {
            self.terminal.grids[second as usize].bottom();
            client.pty_send_input(id, bytes);
        }
    }

    pub(super) fn sync_terminal_size(&self, second: bool) {
        if !self.whole_workspace() {
            return;
        }
        if let Some(id) = self.terminal_session(second)
            && let Some(client) = &self.client
        {
            let (cols, rows) = self.terminal.grids[second as usize].dimensions();
            client.pty_resize(id, cols.into(), rows.into());
        }
    }

    pub(super) fn attach_terminal(&mut self, second: bool, history: &[u8]) {
        self.terminal.grids[second as usize].attach(history);
        self.sync_terminal_size(second);
        if let Some(client) = &self.client {
            client.pty_list(self.workspace_root_str());
        }
    }

    pub(super) fn remember_split(&mut self) {
        if let Some(id) = self.terminal.split.take() {
            self.terminal
                .drafts
                .insert(id, self.terminal.input.text.clone());
            self.terminal.input = TextEdit::new("");
            self.terminal.selected = false;
        }
    }

    pub(super) fn toggle_split(&mut self) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        if self.terminal.split.is_some() {
            self.remember_split();
            if let Some(client) = &self.client {
                client.pty_split(None);
            }
        } else if self.whole_workspace() && self.snapshot.connected && self.pty_attached {
            let id = self
                .pty_sessions
                .iter()
                .find(|x| x.alive && Some(x.session_id) != self.pty_session_id)
                .map_or(0, |x| x.session_id);
            self.terminal.focus_on_open = Some(true);
            let (cols, rows) = self.terminal.grids[1].dimensions();
            client.pty_split(Some(PtyOpenReq {
                session_id: id,
                workspace_root: self.workspace_root_str(),
                cols: cols.into(),
                rows: rows.into(),
                shell: String::new(),
            }));
        }
    }

    pub(super) fn send_draft(&mut self, second: bool) {
        if !self.terminal_ready(second) || self.client.is_none() {
            return;
        }
        let draft = if second {
            &mut self.terminal.input
        } else {
            &mut self.pty_cmd_input
        };
        let bytes = format!("{}\r", draft.text).into_bytes();
        *draft = TextEdit::new("");
        self.send_terminal(second, bytes);
    }
}

pub(super) fn ime(s: &mut DesktopState, ime: &Ime, tx: &mut Tx) -> bool {
    let Some(index) = KEYS.iter().position(|key| Some(*key) == tx.focused()) else {
        return false;
    };
    let second = index == 1;
    if !s.terminal_ready(second) {
        return false;
    }
    match HarnixImeEvent::from(ime) {
        HarnixImeEvent::Preedit { text, .. } => s.terminal.preedit = text,
        HarnixImeEvent::Commit(text) => {
            s.terminal.preedit.clear();
            if !text.is_empty() {
                s.send_terminal(second, text.into_bytes());
            }
        }
        HarnixImeEvent::Disabled => s.terminal.preedit.clear(),
        _ => {}
    }
    true
}

fn pane(s: &DesktopState, p: &Palette, second: bool) -> El {
    let index = second as usize;
    let id = if second {
        s.terminal.split
    } else {
        s.pty_session_id
    };
    let grid = &s.terminal.grids[index];
    let ready = s.terminal_ready(second);
    let style = ui_text(13., 400., grid::LINE).mono();
    let cell = advance("M", style).max(1.);
    let focused = ready && s.terminal.focused == Some(second);
    let key = KEYS[index];
    let mut pane = col()
        .key(format!("pty-{second}"))
        .grow(1.)
        .min_w(0.)
        .min_h(0.)
        .px(14.)
        .py(14.)
        .fill(p.canvas);
    if s.terminal.split.is_some() {
        pane = pane.child(
            hint(
                format!("pts/{}", id.unwrap_or_default()),
                if focused { p.remote } else { p.fg_secondary },
            )
            .h(22.),
        );
    }
    let mut area = el()
        .key(key)
        .label(s.tr("终端输入", "Terminal input"))
        .w_full()
        .grow(1.)
        .min_h(0.)
        .min_w(0.)
        .clip_x()
        .clip_y()
        .focusable(ready)
        .on_layout_tx(move |s: &mut DesktopState, [_, _, w, h], tx| {
            if s.terminal.grids[index].resize(w, h, cell) {
                s.sync_terminal_size(second);
            } else {
                tx.live_only();
            }
        })
        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
            if s.terminal_ready(second) {
                tx.focus(key, false);
            }
        })
        .on_focus_change(move |s: &mut DesktopState, active, _| {
            if active {
                s.terminal.focused = Some(second);
                s.terminal.selected = second;
            } else if s.terminal.focused == Some(second) {
                s.terminal.focused = None;
                s.terminal.preedit.clear();
            }
        })
        .on_key_preview(move |s: &mut DesktopState, ev, _| input::key(s, second, ev))
        .on_paste(move |s: &mut DesktopState, text, _| input::paste(s, second, text))
        .on_wheel(move |s: &mut DesktopState, ev, _| {
            s.terminal.grids[index].scroll(ev.dy);
            true
        });
    if let Some(screen) = grid.screen() {
        area = grid::render(area, screen, focused, p, style, cell);
        if focused {
            let (y, x) = screen.cursor_position();
            let left = f32::from(x.min(screen.size().1.get() - 1)) * cell;
            let top = f32::from(y) * grid::LINE;
            area = area.child(
                el().key("pty-ime-caret")
                    .absolute(left, top)
                    .size(2., grid::LINE)
                    .ime_cursor(),
            );
            if !s.terminal.preedit.is_empty() {
                area = area.child(
                    text(s.terminal.preedit.clone())
                        .absolute(left, top)
                        .font(style)
                        .fill(p.elevated)
                        .color(p.remote),
                );
            }
        }
    } else if !ready {
        area = area.child(small(
            if !s.writer() && s.snapshot.connected {
                s.tr(
                    "只读旁观，等待终端输出",
                    "Observing. Waiting for terminal output.",
                )
            } else if s.snapshot.sftp_only {
                s.tr("SFTP 工具模式不提供终端", "SFTP only")
            } else {
                s.tr("点击 + 新建终端", "Select + to open a terminal")
            },
            p.fg_muted,
        ));
    }
    pane = pane.child(area);
    if !s.terminal.tools {
        return pane;
    }
    let draft = if second {
        &s.terminal.input
    } else {
        &s.pty_cmd_input
    };
    let field = single_line_field(
        draft,
        style,
        if second {
            "secondary-input"
        } else {
            "pty-cmd-input"
        },
        s.tr("命令草稿，回车执行", "Draft command, Enter to run"),
        p,
        move |s| {
            if second {
                &mut s.terminal.input
            } else {
                &mut s.pty_cmd_input
            }
        },
    )
    .shrink()
    .on_focus_change(move |s: &mut DesktopState, focused, _| {
        if focused {
            s.terminal.selected = second;
        }
    })
    .disabled(!ready)
    .on_input_key(move |s: &mut DesktopState, ev: &KeyEvent, _: &mut Tx| {
        if ev.key != Key::Enter {
            return false;
        }
        s.send_draft(second);
        true
    });
    pane.child(
        row()
            .w_full()
            .h(36.)
            .gap(7.)
            .center_y()
            .child(small("$", p.remote).font(style))
            .child(field)
            .child(
                tool(
                    p,
                    if second {
                        "secondary-send"
                    } else {
                        "pty-send-btn"
                    },
                    s.tr("执行", "Run"),
                    &i::ARROW_RIGHT,
                )
                .disabled(!ready)
                .on_press(move |s: &mut DesktopState| s.send_draft(second)),
            ),
    )
}

pub(super) fn view(s: &DesktopState, p: &Palette, xs: TextStyle, med: TextStyle) -> El {
    let mut tabs = row()
        .key("pty-tabs")
        .h_full()
        .grow(1.)
        .min_w(0.)
        .center_y()
        .scroll_x();
    let mut ids: Vec<_> = s
        .pty_sessions
        .iter()
        .filter(|x| x.alive)
        .map(|x| x.session_id)
        .collect();
    if let Some(id) = s.pty_session_id
        && !ids.contains(&id)
    {
        ids.push(id);
    }
    for id in ids {
        let active = Some(id) == s.pty_session_id;
        let selected = active || Some(id) == s.terminal.split;
        tabs = tabs.child(
            col()
                .key(format!("pty-tab-{id}"))
                .h_full()
                .fill(if selected { p.canvas } else { p.panel })
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    if Some(id) == s.terminal.split {
                        tx.focus(KEYS[1], false);
                    } else if active && s.pty_attached {
                        tx.focus(KEYS[0], false);
                    } else {
                        s.terminal.focus_on_open = Some(false);
                        s.trigger_pty_open_or_reattach(id);
                    }
                })
                .child(
                    el().w_full()
                        .h(2.)
                        .fill(if selected { p.remote } else { p.panel }),
                )
                .child(
                    row()
                        .h(35.)
                        .center_y()
                        .px(12.)
                        .gap(6.)
                        .child(glyph(&i::TERMINAL, p.fg_secondary))
                        .child(small(
                            format!("{} {id}", s.tr("终端", "Terminal")),
                            if selected {
                                p.fg_primary
                            } else {
                                p.fg_secondary
                            },
                        )),
                ),
        );
    }
    tabs = tabs.child(
        tool(
            p,
            "pty-open-btn",
            s.tr("新建终端", "New terminal"),
            &i::PLUS,
        )
        .disabled(!s.whole_workspace() || !s.snapshot.connected || s.snapshot.sftp_only)
        .on_press(|s: &mut DesktopState| {
            s.terminal.focus_on_open = Some(false);
            s.trigger_pty_open_or_reattach(0);
        }),
    );
    let mut panel = col().key("drawer-terminal").w_full().grow(1.).min_h(0.);
    if s.terminal.page == 0 {
        let controls = row()
            .w_full()
            .h(37.)
            .pr(6.)
            .gap(4.)
            .center_y()
            .child(tabs)
            .child(
                tool(
                    p,
                    "pty-tools",
                    s.tr("终端操作", "Terminal actions"),
                    &i::DOTS,
                )
                .on_press(|s: &mut DesktopState| s.terminal.tools = !s.terminal.tools),
            )
            .child(
                tool(
                    p,
                    "pty-split",
                    s.tr("切换分屏", "Toggle split"),
                    &i::SPLIT_PANE,
                )
                .disabled((!s.whole_workspace() || !s.pty_attached) && s.terminal.split.is_none())
                .on_press(DesktopState::toggle_split),
            )
            .child(
                tool(
                    p,
                    "pty-max",
                    s.tr("最大化或还原", "Maximize or restore"),
                    if s.terminal_max {
                        &i::RESTORE_PANE
                    } else {
                        &i::EXPAND_PANE
                    },
                )
                .on_press(|s: &mut DesktopState| s.terminal_max = !s.terminal_max),
            );
        panel = panel.child(controls).child(line(p));
        if s.terminal.tools {
            let action = |key: &str, label: &str| {
                small(label, p.fg_secondary)
                    .key(key)
                    .px(7.)
                    .py(4.)
                    .hover_fill(p.hover)
            };
            panel = panel.child(
                row()
                    .w_full()
                    .scroll_x()
                    .gap(6.)
                    .child(
                        action("pty-detach-btn", s.tr("断开保活", "Detach")).on_press(
                            |s: &mut DesktopState| {
                                if let Some(c) = &s.client
                                    && let Some(id) = s.terminal_session(s.selected_pane())
                                {
                                    c.pty_detach(id);
                                }
                            },
                        ),
                    )
                    .child(
                        action("pty-ctrlc-btn", "Ctrl+C").on_press(|s: &mut DesktopState| {
                            let second = s.selected_pane();
                            s.send_terminal(second, vec![3]);
                        }),
                    )
                    .child(action("pty-clear-btn", s.tr("清屏", "Clear")).on_press(
                        |s: &mut DesktopState| {
                            let second = s.selected_pane();
                            let grid = &mut s.terminal.grids[second as usize];
                            grid.bottom();
                            grid.process(b"\x1b[2J\x1b[H");
                        },
                    ))
                    .child(
                        action("pty-kill-btn", s.tr("关闭终端", "Kill terminal"))
                            .disabled(!s.whole_workspace())
                            .color(p.danger)
                            .on_press(|s: &mut DesktopState| {
                                let second = s.selected_pane();
                                if let Some(id) = s.terminal_session(second)
                                    && let Some(client) = &s.client
                                {
                                    client.pty_kill(id);
                                    if second {
                                        s.terminal.split = None;
                                        s.terminal.input = TextEdit::new("");
                                    } else {
                                        s.pty_session_id = None;
                                        s.pty_attached = false;
                                        s.pty_cmd_input = TextEdit::new("");
                                    }
                                    s.terminal.grids[second as usize].reset();
                                    s.terminal.drafts.remove(&id);
                                    s.pty_sessions.retain(|x| x.session_id != id);
                                }
                            }),
                    ),
            );
        }
        if s.terminal.split.is_some() {
            let across = p.layout.drawer >= 740.;
            let split = if across { row() } else { col() };
            panel = panel.child(
                split
                    .w_full()
                    .grow(1.)
                    .min_h(0.)
                    .child(pane(s, p, false))
                    .child(if across { divider(p) } else { line(p) })
                    .child(pane(s, p, true)),
            );
        } else {
            panel = panel.child(pane(s, p, false));
        }
    } else if s.terminal.page == 1 {
        panel = panel.child(
            col()
                .w_full()
                .grow(1.)
                .min_h(0.)
                .px(10.)
                .py(8.)
                .child(build_drawer_lsp(s, p, xs, med)),
        );
    } else {
        panel = panel.child(
            scroll_column("audit")
                .px(12.)
                .py(10.)
                .child(audit_panel(s, p, xs)),
        );
    }
    let mut nav = row().w_full().h(37.).px(8.).gap(4.).center_y();
    for (page, label) in [
        s.tr("终端", "Terminal"),
        s.tr("LSP 诊断", "LSP diagnostics"),
        s.tr("审计", "Audit"),
    ]
    .into_iter()
    .enumerate()
    {
        let selected = page == s.terminal.page;
        nav = nav.child(
            el().key(format!("terminal-page-{page}"))
                .px(10.)
                .h(26.)
                .radius(5.)
                .center()
                .fill(if selected { p.elevated } else { p.panel })
                .hover_fill(p.hover)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.terminal.page = page;
                    if page == 1 {
                        s.trigger_lsp_query("diagnostics", String::new());
                    } else if page == 2 {
                        s.trigger_agent_refresh();
                    }
                })
                .child(small(
                    label,
                    if selected {
                        p.fg_primary
                    } else {
                        p.fg_secondary
                    },
                )),
        );
    }
    if let Some(id) = s.pty_session_id {
        nav = nav
            .child(el().grow(1.))
            .child(hint(format!("PTY #{id} · pid {}", s.pty_pid), p.fg_secondary).truncate());
    }
    panel.child(line(p)).child(nav)
}
