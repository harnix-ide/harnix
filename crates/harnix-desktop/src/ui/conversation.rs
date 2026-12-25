use super::*;
use icons as i;

fn egress_mode_label(s: &DesktopState) -> &'static str {
    match s.agent_egress_mode.as_str() {
        "cloud_direct" => s.tr("云端直连", "Cloud direct"),
        "client_proxy" => s.tr("经客户端代理", "Client proxy"),
        "local_only" => s.tr("仅限本机", "Local only"),
        _ => s.tr("未知策略", "Unknown"),
    }
}

pub(super) fn stage_header(s: &DesktopState, p: &Palette) -> El {
    let l = p.layout;
    let mut row = row()
        .key("agent-center-header")
        .h(45.)
        .w_full()
        .px(l.gutter())
        .gap(6.)
        .center_y()
        .window_drag_thresholded();
    if !l.rail || l.overlay {
        row = row.child(el().w(p.layout.title_inset)).child(
            tool(
                p,
                "stage-show-left-btn",
                t(s.locale, TextKey::ToggleLeftRail),
                &i::PANEL,
            )
            .on_press(move |s: &mut DesktopState| {
                if l.overlay {
                    s.overlay_open = true
                } else {
                    s.left_rail_open = true
                }
            }),
        );
    }
    let title = s
        .agent_sessions
        .iter()
        .find(|x| x.session_id == s.agent_active_session_id)
        .map(|x| x.title.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(s.tr("新会话", "New session"));
    let mut row = row
        .child(
            small(format!("{} /", s.project()), p.fg_secondary)
                .max_w(l.stage * 0.32)
                .truncate(),
        )
        .child(
            text(title.to_string())
                .font(ui_text(13., 600., 20.))
                .color(p.fg_primary)
                .truncate()
                .grow(1.)
                .shrink(),
        );
    if l.stage > 400. {
        let compact = |v: u64| {
            if v >= 1000 {
                format!("{}k", v / 1000)
            } else {
                v.to_string()
            }
        };
        row = row.child(
            rune::row()
                .key("budget")
                .label(s.tr("会话累计用量", "Session usage"))
                .px(10.)
                .h(26.)
                .center_y()
                .gap(6.)
                .radius(999.)
                .border(1., p.border_subtle)
                .fill(p.panel)
                .child(el().size(12., 12.).radius(6.).border(2., p.accent))
                .child(
                    text(compact(s.context_tokens))
                        .font(ui_text(11., 400., 16.).mono())
                        .color(p.fg_secondary),
                ),
        );
        if s.agent_context_window_tokens > 0 && l.stage > 520. {
            let pct = ((s.agent_active_context_tokens.saturating_mul(100))
                / s.agent_context_window_tokens.max(1))
            .min(100);
            let ctx_color = if pct >= 85 {
                p.danger
            } else if pct >= 65 {
                p.advisor
            } else {
                p.accent
            };
            row = row.child(
                rune::row()
                    .key("ctx-window-pill")
                    .label(s.tr(
                        "当前上下文窗口占用，点击压缩历史",
                        "Active context window usage, click to compact",
                    ))
                    .px(10.)
                    .h(26.)
                    .center_y()
                    .gap(5.)
                    .radius(999.)
                    .border(
                        1.,
                        if pct >= 65 {
                            ctx_color
                        } else {
                            p.border_subtle
                        },
                    )
                    .fill(p.panel)
                    .hover_fill(p.hover)
                    .hover_border(p.border_strong)
                    .press_fill(p.press)
                    .on_press(|s: &mut DesktopState| {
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
                    })
                    .child(dot(ctx_color))
                    .child(
                        text(format!("{} {pct}%", s.tr("上下文", "Ctx")))
                            .font(ui_text(11., 400., 16.).mono())
                            .color(if pct >= 65 { ctx_color } else { p.fg_secondary }),
                    ),
            );
        }
    }
    let label = if s.drawer_open {
        s.tr("收起抽屉", "Close panel")
    } else {
        s.tr("展开抽屉", "Open panel")
    };
    let mut toggle = rune::row()
        .key("drawer-toggle-btn")
        .label(label)
        .help(label)
        .h(28.)
        .px(10.)
        .gap(5.)
        .center_y()
        .border(1., p.border_subtle)
        .radius(9.)
        .fill(p.panel)
        .hover_fill(p.hover)
        .press_fill(p.press)
        .help(label)
        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
            s.blur_text_inputs(Some(tx));
            if l.mobile {
                s.show_tab(s.drawer_tab);
            } else {
                s.execute_command("view.toggle_drawer", None)
            }
        })
        .child(glyph(&i::PANEL_RIGHT, p.fg_primary));
    if l.stage > 590. {
        toggle = toggle.child(small(label, p.fg_secondary));
    }
    col().w_full().child(row.child(toggle)).child(line(p))
}

pub(super) fn welcome(s: &DesktopState, p: &Palette) -> El {
    let narrow = p.layout.stage <= 480.;
    let action = |key: usize, ic: &'static rune::Icon, title: &'static str| {
        row()
            .key(format!("starter-{key}"))
            .disabled(!s.whole_workspace())
            .h(38.)
            .grow(1.)
            .min_w(0.)
            .px(10.)
            .gap(7.)
            .center_y()
            .fill(p.panel)
            .radius(12.)
            .border(1., p.border_subtle)
            .hover_fill(p.overlay)
            .hover_border(p.border_strong)
            .press_fill(p.press)
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.agent_prompt_input = TextEdit::new(title);
                tx.focus("agent-prompt-input", false);
            })
            .child(glyph(ic, p.fg_secondary))
            .child(small(title, p.fg_secondary).shrink().truncate())
    };
    let mode = if !s.whole_workspace() {
        s.tr(
            "当前为只读旁观，申请接管后可输入",
            "Read-only observer. Request takeover to type.",
        )
    } else if s.agent_exec_mode == "plan" {
        s.tr(
            "规划模式（只读调研并输出方案）",
            "Plan mode (read-only research & plan)",
        )
    } else if s.agent_exec_mode == "execute" {
        s.tr("执行模式", "Execute mode")
    } else {
        s.tr(
            "顾问模式先生成待审补丁",
            "Advisor mode proposes patches first",
        )
    };
    let mut welcome = col()
        .key("agent-welcome")
        .w_full()
        .px(12.)
        .center_y()
        .gap(8.)
        .child(el().h(if narrow { 6. } else { 32. }))
        .child(
            el().size(34., 34.)
                .center()
                .radius(10.)
                .fill(p.accent_soft)
                .border(1., p.accent.alpha(0.4))
                .child(glyph(&i::MESSAGE, p.accent)),
        )
        .child(
            el().h(30.).center().child(
                text(s.tr("在这个工作区里做什么？", "What would you like to do?"))
                    .font(ui_text(16., 600., 23.))
                    .color(p.fg_primary),
            ),
        )
        .child(
            small(
                format!("{} · {} · {mode}", s.project(), s.host()),
                p.fg_secondary,
            )
            .truncate(),
        )
        .child(el().h(4.));
    let actions = [
        (
            &i::SEARCH,
            s.tr(
                "梳理这个仓库的模块与入口",
                "Map the modules and entry points",
            ),
        ),
        (
            &i::DIFF,
            s.tr("审阅当前待批补丁的改动", "Review pending patches"),
        ),
        (
            &i::TERMINAL,
            s.tr("在沙箱里跑一遍检查", "Run checks in the sandbox"),
        ),
        (
            &i::SHIELD,
            s.tr(
                "核对沙箱与数据出端策略",
                "Check sandbox and egress policies",
            ),
        ),
    ];
    for (idx, pair) in actions.chunks(2).enumerate() {
        welcome = welcome.child(
            row()
                .w_full()
                .gap(8.)
                .child(action(idx * 2, pair[0].0, pair[0].1))
                .child(action(idx * 2 + 1, pair[1].0, pair[1].1)),
        );
    }
    if !narrow {
        let mut keys = row().center_y().gap(6.);
        for (k, v) in [
            ("Enter", s.tr("发送", "Send")),
            ("Shift+Enter", s.tr("换行", "New line")),
            ("/", s.tr("命令", "Commands")),
            ("@", s.tr("引用文件", "Files")),
            ("⌘K", s.tr("搜索", "Search")),
        ] {
            keys = keys.child(kbd(p, k)).child(hint(v, p.fg_secondary));
        }
        welcome = welcome.child(el().h(2.)).child(keys);
    }
    welcome
}

pub(super) fn speaker(s: &DesktopState, p: &Palette, idx: usize, item: &AgentTimelineEntry) -> El {
    let mut head = row().gap(8.).center_y().child(mark(p, 22.)).child(
        text("Harnix")
            .font(ui_text(13., 600., 19.))
            .color(p.fg_primary),
    );
    let open = s.expanded_steps.contains(&idx);
    if !item.reasoning.is_empty() {
        head = head.child(
            row()
                .key(format!("steps-{idx}"))
                .gap(4.)
                .center_y()
                .h(24.)
                .px(8.)
                .radius(8.)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .on_press(move |s: &mut DesktopState| {
                    if !s.expanded_steps.remove(&idx) {
                        s.expanded_steps.insert(idx);
                    }
                })
                .child(glyph(
                    if open {
                        &i::CHEVRON_DOWN
                    } else {
                        &i::CHEVRON_RIGHT
                    },
                    p.fg_secondary,
                ))
                .child(small(s.tr("思考过程", "Reasoning"), p.fg_secondary)),
        );
    }
    let mut title = col().w_full().gap(6.).child(head);
    if open {
        title = title.child(small(item.reasoning.clone(), p.fg_secondary));
    }
    title
}

pub(super) fn composer(s: &DesktopState, p: &Palette) -> El {
    let compact = p.layout.stage <= 480.;
    let host_color = if !s.snapshot.connected {
        if s.snapshot.connecting {
            p.advisor
        } else {
            p.danger
        }
    } else if s.snapshot.is_remote {
        p.remote
    } else {
        p.fg_secondary
    };
    let can_send = s.whole_workspace();
    let mut controls = row()
        .w(0.)
        .grow(1.)
        .shrink()
        .min_w(0.)
        .h_full()
        .gap(12.)
        .center_y()
        .scroll_x()
        .child(
            row()
                .key("composer-host-pill")
                .h(28.)
                .px(10.)
                .gap(6.)
                .center_y()
                .radius(999.)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .help(s.tr("选择主机", "Select host"))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| s.open_hosts(Some(tx)))
                .child(dot(host_color))
                .child(small(s.host(), host_color).max_w(145.).truncate())
                .child(glyph(&i::CHEVRON_DOWN, host_color)),
        );
    if !compact {
        controls = controls.child(hint(
            if s.snapshot.connected {
                s.tr("已连接", "Connected")
            } else if s.snapshot.connecting {
                s.tr("连接中", "Connecting")
            } else {
                s.tr("已断开", "Disconnected")
            },
            host_color,
        ));
    }
    controls = controls.child(
        row()
            .key("composer-project")
            .h(28.)
            .px(10.)
            .gap(6.)
            .center_y()
            .radius(999.)
            .hover_fill(p.hover)
            .press_fill(p.press)
            .help(s.tr("选择项目", "Select project"))
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.toggle_picker(PickerMenu::Workspace, tx);
            })
            .child(glyph(
                if s.no_project {
                    &i::CUBE
                } else if s.remote.is_some() {
                    &i::GLOBE
                } else {
                    &i::FOLDER
                },
                p.fg_secondary,
            ))
            .child(small(s.project(), p.fg_secondary).max_w(106.).truncate())
            .child(glyph(&i::CHEVRON_DOWN, p.fg_secondary)),
    );
    let top = row()
        .w_full()
        .h(38.)
        .px(11.)
        .center_y()
        .gap(6.)
        .child(access::applicant(s, p).unwrap_or(controls))
        .child(access::controls(s, p, "composer"));
    let placeholder = if !can_send {
        s.tr(
            "只读旁观，接管后可发送指令",
            "Read only. Request control to send a message.",
        )
    } else if s.agent_running {
        s.tr(
            "输入插话纠偏指令（Enter 发送插话），或加入下一轮队列…",
            "Send guidance (Enter) or queue for next turn…",
        )
    } else if s.no_project {
        s.tr(
            "输入问题，或输入 / 使用快捷命令…",
            "Ask anything, or use / for commands…",
        )
    } else {
        s.tr(
            "输入指令，@ 引用文件，/ 使用快捷命令…",
            "Enter a prompt, @ for files, / for commands…",
        )
    };
    let input = el()
        .key("agent-prompt-box")
        .disabled(!can_send)
        .w_full()
        .min_h(48.)
        .max_h(160.)
        .child(
            text_input(&s.agent_prompt_input, ui_text(13.5, 400., 22.))
                .wrap()
                .key("agent-prompt-input")
                .disabled(!can_send)
                .w_full()
                .min_h(48.)
                .max_h(160.)
                .px(14.)
                .py(10.)
                .label(placeholder)
                .placeholder(placeholder, p.fg_muted)
                .color(p.fg_primary)
                .caret_color(p.accent)
                .on_edit(|s: &mut DesktopState| &mut s.agent_prompt_input)
                .on_input_key(|s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx| {
                    if (ev.mods.cmd || ev.mods.ctrl)
                        && matches!(ev.key, Key::Command(ch) if ch.eq_ignore_ascii_case(&'v'))
                        && s.try_paste_clipboard_image()
                    {
                        return true;
                    }
                    if matches!(ev.key, Key::Enter) && !ev.mods.shift {
                        s.blur_text_inputs(Some(tx));
                        if s.agent_running {
                            let draft = s.agent_prompt_input.text.trim().to_string();
                            if draft == "/diff" || draft == "/help" {
                                s.agent_prompt_input = TextEdit::new("");
                                s.try_handle_slash_command(&draft);
                            } else if !s.agent_attached_images.is_empty()
                                || s.agent_active_task_id.is_empty()
                            {
                                s.queue_agent_prompt();
                            } else {
                                s.trigger_agent_steer();
                            }
                        } else {
                            s.trigger_agent_run();
                        }
                        return true;
                    }
                    false
                }),
        );
    let mode = if s.agent_exec_mode == "plan" {
        s.tr("规划", "Plan")
    } else if s.agent_exec_mode == "execute" {
        s.tr("执行", "Execute")
    } else {
        s.tr("顾问", "Advisor")
    };
    let mut bottom = row()
        .key("composer-bottom-controls")
        .w_full()
        .h(48.)
        .px(if compact { 6. } else { 10. })
        .gap(if compact { 3. } else { 9. })
        .center_y()
        .child(
            tool(
                p,
                "composer-quick-plus",
                s.tr("添加上下文", "Add context"),
                &i::PLUS,
            )
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.toggle_picker(PickerMenu::QuickActions, tx);
            }),
        )
        .child(
            tool(
                p,
                "composer-attach-image-btn",
                s.tr("添加图片", "Attach image"),
                &i::IMAGE,
            )
            .disabled(!can_send)
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                let options = rune::FileDialogOptions {
                    directory: Some(s.workspace_root.clone()),
                    ..Default::default()
                };
                tx.open_files(options, |s: &mut DesktopState, result, _| match result {
                    Ok(Some(paths)) => s.attach_workspace_image_paths(paths),
                    Err(e) => s.status_notice = e.to_string(),
                    _ => {}
                });
            }),
        )
        .child(
            row()
                .key("agent-mode-toggle-btn")
                .disabled(!can_send)
                .h(28.)
                .px(10.)
                .gap(2.)
                .center_y()
                .radius(999.)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .help(s.tr("切换执行模式", "Switch execution mode"))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.toggle_picker(PickerMenu::Mode, tx);
                })
                .child(small(mode, p.fg_secondary))
                .child(glyph(&i::CHEVRON_DOWN, p.fg_secondary)),
        )
        .child(
            row()
                .key("agent-role-cycle-btn")
                .disabled(!can_send)
                .h(28.)
                .px(10.)
                .center_y()
                .gap(2.)
                .radius(999.)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .help(s.tr("切换角色", "Switch role"))
                .shrink()
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.toggle_picker(PickerMenu::Role, tx);
                })
                .child(
                    small(s.agent_role.clone(), p.fg_secondary)
                        .max_w(120.)
                        .shrink()
                        .truncate(),
                )
                .child(glyph(&i::CHEVRON_DOWN, p.fg_secondary)),
        );
    if !compact {
        let label = s.session_model_button_label();
        let full_label = if s.agent_connections.is_empty() {
            "配置模型".to_string()
        } else if s.is_auto_model() {
            if s.agent_auto_resolved_label.is_empty() {
                format!("自动选型 · {}", label)
            } else {
                format!("自动选型 → {} · {}", s.agent_auto_resolved_label, label)
            }
        } else {
            format!("{} · {}", s.active_role_display_model(), label)
        };
        bottom = bottom.child(
            row()
                .key("agent-model-picker-btn")
                .label(full_label.clone())
                .help(full_label)
                .h(28.)
                .px(10.)
                .gap(5.)
                .center_y()
                .radius(999.)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .shrink()
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.toggle_picker(PickerMenu::Model, tx);
                })
                .child(glyph(
                    if s.is_auto_model() { &i::ZAP } else { &i::CUBE },
                    if s.is_auto_model() {
                        p.accent
                    } else {
                        p.fg_secondary
                    },
                ))
                .child(
                    text(label)
                        .font(ui_text(11., 400., 18.).mono())
                        .color(if s.is_auto_model() {
                            p.accent
                        } else {
                            p.fg_secondary
                        })
                        .max_w(190.)
                        .shrink()
                        .truncate(),
                )
                .child(glyph(&i::CHEVRON_DOWN, p.fg_muted)),
        );
    }
    let mut sandbox = row()
        .key("composer-security")
        .h(28.)
        .px(10.)
        .gap(5.)
        .center_y()
        .radius(999.)
        .hover_fill(p.hover)
        .press_fill(p.press)
        .help(s.tr("沙箱与网络出端设置", "Sandbox and network egress settings"))
        .on_press(|s: &mut DesktopState| s.open_settings(SettingsSection::Security))
        .child(glyph(&i::SHIELD, p.safe));
    if !compact {
        sandbox = sandbox.child(hint(s.tr("沙箱", "Sandbox"), p.safe));
    }
    if p.layout.stage > 590. {
        sandbox =
            sandbox.child(hint(egress_mode_label(s), p.fg_muted).key("composer-egress-label"));
    }
    let send = if s.agent_running {
        el().key("agent-cancel-btn")
            .label(s.tr("停止", "Stop"))
            .help(s.tr("停止当前任务", "Stop the current task"))
            .fill(c(p.tokens.colors.action.danger))
            .hover_fill(c(p.tokens.colors.action.danger_hover))
            .press_fill(c(p.tokens.colors.action.danger_hover))
            .on_press(|s: &mut DesktopState| s.trigger_agent_cancel())
            .child(glyph(&i::STOP, Color::WHITE))
    } else {
        el().key("agent-send-btn")
            .label(s.tr("发送", "Send"))
            .help(s.tr("发送消息", "Send message"))
            .fill(p.blue)
            .hover_fill(c(p.tokens.colors.action.primary_hover))
            .press_fill(c(p.tokens.colors.action.primary_hover))
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.blur_text_inputs(Some(tx));
                s.trigger_agent_run();
            })
            .child(glyph(&i::SEND, Color::WHITE))
    };
    if s.agent_running {
        bottom = bottom.child(el().grow(1.)).child(sandbox).child(
            row()
                .gap(5.)
                .center_y()
                .child(
                    el().key("agent-steer-btn")
                        .label(s.tr("插话", "Steer"))
                        .h(32.)
                        .px(12.)
                        .center()
                        .radius(999.)
                        .border(1., p.border_subtle)
                        .fill(p.panel)
                        .hover_fill(p.hover)
                        .press_fill(p.press)
                        .disabled(!can_send)
                        .opacity(if can_send { 1. } else { 0.45 })
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.trigger_agent_steer();
                        })
                        .child(small(s.tr("插话", "Steer"), p.accent)),
                )
                .child(
                    el().key("agent-queue-btn")
                        .label(s.tr("排队", "Queue"))
                        .h(32.)
                        .px(12.)
                        .center()
                        .radius(999.)
                        .border(1., p.border_subtle)
                        .fill(p.panel)
                        .hover_fill(p.hover)
                        .press_fill(p.press)
                        .disabled(!can_send)
                        .opacity(if can_send { 1. } else { 0.45 })
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.queue_agent_prompt();
                        })
                        .child(small(s.tr("排队", "Queue"), p.fg_primary)),
                )
                .child(
                    el().key("agent-pause-btn")
                        .label(s.tr("暂停", "Pause"))
                        .h(32.)
                        .px(12.)
                        .center()
                        .radius(999.)
                        .border(1., p.border_subtle)
                        .fill(p.panel)
                        .hover_fill(p.hover)
                        .press_fill(p.press)
                        .disabled(!can_send)
                        .opacity(if can_send { 1. } else { 0.45 })
                        .on_press(|s: &mut DesktopState| s.trigger_agent_pause())
                        .child(small(s.tr("暂停", "Pause"), p.fg_primary)),
                )
                .child(
                    send.size(30., 30.)
                        .center()
                        .radius(999.)
                        .disabled(!can_send)
                        .opacity(if can_send { 1. } else { 0.45 }),
                ),
        );
    } else {
        bottom = bottom.child(el().grow(1.)).child(sandbox).child(
            send.size(32., 32.)
                .center()
                .radius(999.)
                .disabled(!can_send)
                .opacity(if can_send { 1. } else { 0.45 }),
        );
    }
    let mut card = col()
        .key("composer-card")
        .w_full()
        .radius(16.)
        .fill(p.panel)
        .border(
            1.,
            if s.agent_prompt_input.focused {
                p.accent
            } else {
                p.border_subtle
            },
        );
    card = if p.tokens.kind == ThemeKind::Dark {
        card.shadow(10., 32., Color::BLACK.alpha(0.38))
    } else {
        card.shadow(6., 24., p.fg_primary.alpha(0.07))
    };
    let mut card_final = card.child(top).child(line(p));
    if !s.agent_attached_images.is_empty() {
        let mut bar = row()
            .key("composer-image-bar")
            .w_full()
            .px(12.)
            .py(6.)
            .gap(6.)
            .scroll_x()
            .center_y();
        for (idx, img) in s.agent_attached_images.iter().enumerate() {
            let name = img.display_name.clone();
            let chip = row()
                .key(format!("composer-image-chip-{idx}"))
                .h(24.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(999.)
                .fill(p.elevated)
                .border(1., p.border_subtle)
                .child(glyph(&i::IMAGE, p.fg_secondary))
                .child(small(name, p.fg_primary).max_w(140.).truncate())
                .child(
                    el().key(format!("composer-image-remove-{idx}"))
                        .size(20., 20.)
                        .center()
                        .radius(999.)
                        .hover_fill(p.hover)
                        .press_fill(p.press)
                        .label(s.tr("移除图片", "Remove image"))
                        .help(s.tr("移除图片", "Remove image"))
                        .on_press(move |s: &mut DesktopState| s.remove_attached_image(idx))
                        .child(glyph(&i::CLOSE, p.fg_muted)),
                );
            bar = bar.child(chip);
        }
        card_final = card_final.child(bar);
    }
    card_final.child(input).child(bottom)
}

// 只把已经配对的标记替换成文字样式，流式回复中未闭合的标记保留原样。
pub(super) fn inline(source: &str, p: &Palette) -> El {
    let mut remaining = source;
    let mut plain = String::new();
    let mut spans = Vec::new();
    while let Some(start) = remaining.find(['`', '*']) {
        let marker = if remaining[start..].starts_with("**") {
            "**"
        } else if remaining[start..].starts_with('`') {
            "`"
        } else {
            plain.push_str(&remaining[..=start]);
            remaining = &remaining[start + 1..];
            continue;
        };
        let rest = &remaining[start + marker.len()..];
        let Some(end) = rest.find(marker) else {
            plain.push_str(&remaining[..start + marker.len()]);
            remaining = rest;
            continue;
        };
        if end == 0 {
            plain.push_str(&remaining[..start + marker.len() * 2]);
            remaining = &rest[marker.len()..];
            continue;
        }
        plain.push_str(&remaining[..start]);
        let lo = plain.len();
        plain.push_str(&rest[..end]);
        let span = Span::new(lo, plain.len()).color(p.fg_primary);
        spans.push(if marker == "**" {
            span.weight(600.)
        } else {
            span.mono().size(12.).bg(p.elevated, 2.)
        });
        remaining = &rest[end + marker.len()..];
    }
    plain.push_str(remaining);
    rich(plain, spans).wrap_anywhere()
}

pub(super) enum Dialog {
    Rename,
    Hosts,
    Help,
    Memory,
    Rewind {
        index: usize,
        snapshot: Option<String>,
    },
    Rollback(String),
}

pub(super) fn shortcuts(s: &DesktopState, p: &Palette) -> El {
    let mut card = col()
        .key("settings-shortcuts-card")
        .w_full()
        .radius(12.)
        .fill(p.panel)
        .border(1., p.border_subtle);
    for (key, label) in [
        (
            "⌘K",
            s.tr(
                "搜索会话、文件与命令",
                "Search sessions, files and commands",
            ),
        ),
        ("⌘P", s.tr("文件面板", "Files panel")),
        ("⌘O", s.tr("打开文件", "Open files")),
        ("⌘⌥O", s.tr("打开文件夹", "Open folder")),
        ("⌘N", s.tr("新建文件", "New file")),
        ("⌘G", s.tr("跳转到行", "Go to line")),
        ("⌘⇧S", s.tr("另存为", "Save as")),
        ("⌘⌥S", s.tr("全部保存", "Save all")),
        ("⌘⇧R", s.tr("打开 Diff 与审阅", "Open diff and review")),
        ("⌘⇧F", s.tr("全文搜索", "Full-text search")),
        ("⌘⌥T", s.tr("SSH 与保活终端", "SSH and live terminal")),
        ("⌘⌥F", s.tr("文件传输 (SFTP)", "File transfer (SFTP)")),
        ("⌘,", s.tr("设置", "Settings")),
        ("Enter / Shift+Enter", s.tr("发送 / 换行", "Send / newline")),
        ("@", s.tr("引用工作区文件", "Mention a workspace file")),
        ("⌘S", s.tr("保存当前文件", "Save file")),
        ("⌘F", s.tr("查找与替换", "Find and replace")),
        ("F2", t(s.locale, TextKey::LspRenameCmd)),
        ("⌥↓", s.tr("多光标向下扩展", "Add cursor below")),
        ("⌘W", s.tr("关闭当前标签", "Close tab")),
        ("/compact", s.tr("压缩历史对话", "Compact conversation")),
        ("/mode", s.tr("切换顾问和执行模式", "Switch mode")),
        ("/role", s.tr("切换角色", "Switch role")),
        ("/diff", s.tr("审阅补丁", "Review patches")),
        ("/mcp", s.tr("打开扩展设置", "Open extensions")),
        ("/new", s.tr("新建会话", "New session")),
        ("/undo", s.tr("确认回滚快照", "Review rollback")),
        ("/help", s.tr("显示帮助", "Show help")),
    ] {
        card = card.child(
            row()
                .key(format!("help-{}", key.trim_start_matches('/')))
                .w_full()
                .center_y()
                .px(10.)
                .py(7.)
                .gap(5.)
                .child(small(label, p.fg_primary).grow(1.).shrink().wrap())
                .child(kbd(p, key)),
        );
    }
    card
}

impl Dialog {
    pub(super) fn view(&self, s: &DesktopState, p: &Palette) -> El {
        let title = match self {
            Self::Rename => return rename::view(s, p),
            Self::Hosts => return hosts::view(s, p),
            Self::Help => s.tr("快捷键与斜杠命令", "Shortcuts and slash commands"),
            Self::Memory => s.tr("长期记忆", "Persistent memory"),
            Self::Rewind { .. } => s.tr("回退与分叉", "Rewind and fork"),
            Self::Rollback(_) => s.tr("恢复写前快照", "Restore snapshot"),
        };
        let header = row()
            .w_full()
            .h(38.)
            .center_y()
            .gap(8.)
            .child(glyph(
                if matches!(self, Self::Help | Self::Memory) {
                    &i::INFO
                } else {
                    &i::REWIND
                },
                p.fg_primary,
            ))
            .child(
                text(title)
                    .font(ui_text(15., 600., 22.))
                    .color(p.fg_primary),
            )
            .child(el().grow(1.))
            .child(
                tool(p, "dialog-close", s.tr("关闭", "Close"), &i::CLOSE)
                    .on_press(|s: &mut DesktopState| s.dialog = None),
            );
        let mut body = col()
            .key("dialog-content")
            .w_full()
            .min_h(0.)
            .max_h(460.)
            .shrink()
            .gap(8.)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        let available = s.whole_workspace()
            && s.snapshot.connected
            && !s.snapshot.sftp_only
            && !s.agent_running;
        match self {
            Self::Hosts | Self::Rename => unreachable!(),
            Self::Help => body = body.child(shortcuts(s, p)),
            Self::Memory => {
                let mem = s
                    .agent_status
                    .as_ref()
                    .map(|st| st.memory_summary.as_str())
                    .unwrap_or("")
                    .trim();
                let display = if mem.is_empty() {
                    s.tr(
                        "当前项目和个人暂未保存长期记忆",
                        "No persistent memory saved yet",
                    )
                    .to_string()
                } else {
                    mem.to_string()
                };
                body = body.child(
                    col()
                        .key("memory-dialog")
                        .w_full()
                        .px(12.)
                        .py(10.)
                        .radius(12.)
                        .fill(p.panel)
                        .border(1., p.border_subtle)
                        .child(small(display, p.fg_primary).wrap_anywhere()),
                );
            }
            Self::Rewind { index, snapshot } => {
                let index = *index;
                let generation = s.session_generation;
                let dirty_files = s.dirty_tab_paths();
                if !dirty_files.is_empty() {
                    let preview = dirty_files.join(", ");
                    body = body.child(
                        col()
                            .key("rewind-dirty-warning")
                            .w_full()
                            .gap(6.)
                            .px(12.)
                            .py(10.)
                            .radius(12.)
                            .fill(p.advisor.alpha(0.14))
                            .border(1., p.advisor)
                            .child(
                                hint(
                                    format!(
                                        "以下文件有未保存改动：{preview}。恢复代码前请先保存。"
                                    ),
                                    p.advisor,
                                )
                                .wrap_anywhere(),
                            )
                            .child(
                                row().child(
                                    files::button(
                                        p,
                                        "rewind-save-all-btn",
                                        s.tr("先保存全部文件", "Save all first"),
                                    )
                                    .on_press(
                                        |s: &mut DesktopState, tx: &mut Tx| {
                                            s.execute_command("file.save_all", Some(tx));
                                        },
                                    ),
                                ),
                            ),
                    );
                }
                for (action, label, detail, restore) in [
                    (
                        "fork",
                        s.tr("分叉为新会话", "Fork into a new session"),
                        s.tr(
                            "复制到此轮的对话，保留原会话和工作区文件。",
                            "Copy the conversation up to this turn.",
                        ),
                        false,
                    ),
                    (
                        "rewind_conversation",
                        s.tr("仅回退对话", "Rewind conversation only"),
                        s.tr(
                            "回到此轮，保留工作区文件。",
                            "Keep workspace files as they are.",
                        ),
                        false,
                    ),
                    (
                        "restore_code_only",
                        s.tr("仅恢复代码到本轮快照", "Restore code only"),
                        s.tr(
                            "先保存当前文件，再恢复本轮写前快照。",
                            "Back up current files and restore the pre-edit snapshot.",
                        ),
                        true,
                    ),
                    (
                        "rewind_both",
                        s.tr("同时回退对话与代码", "Rewind conversation and code"),
                        s.tr(
                            "保留回退前快照，再恢复对话和文件。",
                            "Back up current files, then rewind messages and files.",
                        ),
                        true,
                    ),
                ] {
                    let expected = snapshot.clone();
                    let blocked = restore && (snapshot.is_none() || !dirty_files.is_empty());
                    body = body.child(
                        col()
                            .key(format!("rewind-{action}"))
                            .w_full()
                            .gap(4.)
                            .px(14.)
                            .py(11.)
                            .fill(p.panel)
                            .radius(12.)
                            .border(1., p.border_subtle)
                            .hover_fill(p.overlay)
                            .hover_border(p.accent)
                            .disabled(!available || blocked)
                            .on_press(move |s: &mut DesktopState| {
                                s.dialog = None;
                                if generation == s.session_generation
                                    && !s.agent_running
                                    && s.snapshot.connected
                                    && !s.snapshot.sftp_only
                                    && (!restore || s.dirty_tab_paths().is_empty())
                                    && s.agent_timeline.iter().any(|msg| {
                                        msg.message_index == Some(index)
                                            && (!restore
                                                || expected.is_some()
                                                    && msg.checkpoint_snapshot_id == expected)
                                    })
                                {
                                    s.trigger_session_branch(index, action);
                                }
                            })
                            .child(small(label, p.fg_primary))
                            .child(hint(detail, p.fg_secondary).wrap()),
                    );
                }
            }
            Self::Rollback(id) => {
                let id = id.clone();
                let dirty = s.tabs.iter().any(|t| t.doc.is_dirty());
                body = body
                    .child(small(id.clone(), p.fg_primary).wrap_anywhere())
                    .child(
                        hint(
                            if dirty {
                                s.tr("请先保存未保存的改动。", "Save pending edits first.")
                            } else {
                                s.tr(
                                    "恢复后，工作区文件会回到快照中的版本。",
                                    "Workspace files will revert to this snapshot.",
                                )
                            },
                            p.advisor,
                        )
                        .wrap(),
                    )
                    .child(
                        primary(p, s.tr("恢复快照", "Restore snapshot"))
                            .key("restore-snapshot")
                            .disabled(!available || dirty)
                            .on_press(move |s: &mut DesktopState| {
                                s.dialog = None;
                                if s.whole_workspace()
                                    && s.snapshot.connected
                                    && !s.snapshot.sftp_only
                                    && !s.agent_running
                                    && s.dirty_tab_paths().is_empty()
                                    && s.agent_status.as_ref().is_some_and(|st| {
                                        st.snapshots.iter().any(|snap| snap.id == id)
                                    })
                                    && let Some(client) = &s.client
                                {
                                    client.request_agent_rollback(AgentRollbackReq {
                                        workspace_root: s.workspace_root_str(),
                                        snapshot_id: id.clone(),
                                        is_trusted_input: true,
                                    });
                                }
                            }),
                    );
            }
        }
        col()
            .key("dialog-backdrop")
            .modal(false, |s: &mut DesktopState| s.dialog = None)
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .px(((p.layout.width - 520.) / 2.).max(12.))
            .py(24.)
            .child(with_backdrop_blur(
                el().absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .fill(Color::BLACK.alpha(0.64))
                    .on_press(|s: &mut DesktopState| s.dialog = None),
                p,
                5.,
            ))
            .child(
                col()
                    .key("agent-dialog")
                    .w_full()
                    .min_h(0.)
                    .shrink()
                    .px(20.)
                    .py(18.)
                    .gap(10.)
                    .radius(18.)
                    .border(1., p.border_subtle)
                    .fill(p.panel)
                    .shadow(24., 64., Color::BLACK.alpha(0.5))
                    .child(header)
                    .child(body),
            )
    }
}
