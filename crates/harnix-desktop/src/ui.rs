//! M0 Agent 优先桌面壳界面（基于 `rune` + `harnix-theme`）。

use std::time::{Duration, Instant};

use harnix_theme::{Rgba, ThemeKind, ThemeTokens};
use rune::{App, AppSpec, Color, Cx, El, PresentedOutcome, TextStyle, Tx, col, el, row, text};

use crate::client::{ConnectionSnapshot, DaemonClientHandle};
use crate::launch::AppMode;

/// 桌面窗口整体状态。
pub struct DesktopState {
    pub theme_kind: ThemeKind,
    pub mode: AppMode,
    pub left_rail_open: bool,
    pub drawer_open: bool,
    pub left_rail_width: f32,
    pub drawer_width: f32,
    pub snapshot: ConnectionSnapshot,
    pub pending_ping: bool,
    pub client: Option<DaemonClientHandle>,
    pub measure_startup: bool,
    pub startup_armed: bool,
    pub proc_start: Instant,
}

impl DesktopState {
    /// 构造带默认主题与布局参数的桌面状态。
    pub fn new(
        mode: AppMode,
        client: Option<DaemonClientHandle>,
        measure_startup: bool,
        proc_start: Instant,
    ) -> Self {
        let theme = ThemeTokens::dark();
        Self {
            theme_kind: ThemeKind::Dark,
            mode,
            left_rail_open: true,
            drawer_open: true,
            left_rail_width: theme.layout.left_rail_default,
            drawer_width: theme.layout.drawer_default,
            snapshot: ConnectionSnapshot::default(),
            pending_ping: false,
            client,
            measure_startup,
            startup_armed: false,
            proc_start,
        }
    }
}

fn to_color(c: Rgba) -> Color {
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn ui_text(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh)
}

/// 构建 M0 桌面壳完整界面树。
pub fn view_desktop(s: &DesktopState, _: &mut Cx<DesktopState>) -> El {
    let t = ThemeTokens::for_kind(s.theme_kind);
    let canvas = to_color(t.colors.surface.canvas);
    let panel = to_color(t.colors.surface.panel);
    let elevated = to_color(t.colors.surface.elevated);
    let border_subtle = to_color(t.colors.border.subtle);
    let border_strong = to_color(t.colors.border.strong);
    let fg_primary = to_color(t.colors.text.primary);
    let fg_secondary = to_color(t.colors.text.secondary);
    let fg_muted = to_color(t.colors.text.muted);
    let accent = to_color(t.colors.signal.accent_primary);
    let safe = to_color(t.colors.signal.safe);
    let advisor = to_color(t.colors.signal.advisor);
    let danger = to_color(t.colors.signal.danger);

    let style_xs = ui_text(t.typography.ui_xs, 400.0, 16.0);
    let style_sm = ui_text(t.typography.ui_sm, 400.0, 18.0);
    let style_sm_med = ui_text(t.typography.ui_sm, 500.0, 18.0);
    let style_base = ui_text(t.typography.ui_base, 400.0, t.typography.body_line_height);
    let style_title = ui_text(t.typography.ui_title, 600.0, 20.0);

    let status_dot = if s.snapshot.connected {
        safe
    } else if s.snapshot.connecting {
        advisor
    } else {
        danger
    };

    let topbar = row()
        .key("topbar")
        .w_full()
        .h(t.layout.topbar_height)
        .px(12.0)
        .gap(10.0)
        .center_y()
        .justify_between()
        .fill(panel)
        .border(1.0, border_subtle)
        .child(
            row()
                .key("topbar-left")
                .gap(8.0)
                .center_y()
                .child(
                    el().key("toggle-left-btn")
                        .px(8.0)
                        .py(4.0)
                        .radius(t.layout.radius_sm)
                        .fill(elevated)
                        .border(1.0, border_subtle)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.left_rail_open = !s.left_rail_open;
                        })
                        .child(
                            text(if s.left_rail_open {
                                "收起左栏"
                            } else {
                                "展开左栏"
                            })
                            .font(style_xs)
                            .color(fg_secondary),
                        ),
                )
                .child(
                    text("harnix / M0 架构地基")
                        .font(style_title)
                        .color(fg_primary),
                ),
        )
        .child(
            row()
                .key("topbar-right")
                .gap(8.0)
                .center_y()
                .child(
                    el().key("theme-toggle-btn")
                        .px(10.0)
                        .py(4.0)
                        .radius(t.layout.radius_pill)
                        .fill(elevated)
                        .border(1.0, border_subtle)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.theme_kind = s.theme_kind.toggle();
                        })
                        .child(
                            text(format!("主题: {}", s.theme_kind.label()))
                                .font(style_xs)
                                .color(fg_secondary),
                        ),
                )
                .child(
                    el().key("drawer-toggle-btn")
                        .px(10.0)
                        .py(4.0)
                        .radius(t.layout.radius_sm)
                        .fill(if s.drawer_open {
                            accent.alpha(0.18)
                        } else {
                            elevated
                        })
                        .border(1.0, if s.drawer_open { accent } else { border_subtle })
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.drawer_open = !s.drawer_open;
                        })
                        .child(
                            text(if s.drawer_open {
                                "收起工作抽屉"
                            } else {
                                "展开工作抽屉"
                            })
                            .font(style_xs)
                            .color(fg_primary),
                        ),
                ),
        );

    let left_rail = col()
        .key("left-rail")
        .w(s.left_rail_width)
        .h_full()
        .px(12.0)
        .py(12.0)
        .gap(12.0)
        .fill(panel)
        .border(1.0, border_subtle)
        .child(text("HARNIX WORKSPACE").font(style_xs).color(fg_muted))
        .child(
            col()
                .key("session-list")
                .w_full()
                .gap(6.0)
                .child(
                    el().key("session-m0")
                        .w_full()
                        .px(10.0)
                        .py(8.0)
                        .radius(t.layout.radius_sm)
                        .fill(elevated)
                        .border(1.0, border_strong)
                        .child(
                            text("● M0 握手与通道验证")
                                .font(style_sm_med)
                                .color(fg_primary),
                        ),
                )
                .child(
                    el().key("nav-settings")
                        .w_full()
                        .px(10.0)
                        .py(7.0)
                        .radius(t.layout.radius_sm)
                        .fill(canvas)
                        .border(1.0, border_subtle)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.theme_kind = s.theme_kind.toggle();
                        })
                        .child(
                            text(format!("外观切换（当前 {}）", s.theme_kind.label()))
                                .font(style_sm)
                                .color(fg_secondary),
                        ),
                ),
        )
        .child(el().key("left-spacer").grow(1.0))
        .child(
            text("左侧设置与会话栏 · M1 将补齐目录树与配置")
                .font(style_xs)
                .color(fg_muted),
        );

    let rtt_display = s
        .snapshot
        .last_ping_rtt_ms
        .map_or_else(|| "待探测".to_string(), |ms| format!("{ms:.2} ms"));

    let center_stage = col()
        .key("center-stage")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .px(20.0)
        .py(20.0)
        .gap(16.0)
        .fill(canvas)
        .child(
            col()
                .key("agent-conversation-area")
                .w_full()
                .grow(1.0)
                .gap(12.0)
                .child(
                    col()
                        .key("m0-welcome-card")
                        .w_full()
                        .px(16.0)
                        .py(16.0)
                        .gap(8.0)
                        .radius(t.layout.radius_md)
                        .fill(panel)
                        .border(1.0, border_subtle)
                        .child(
                            text("Agent 主视角已就位（M0 控制链路实跑中）")
                                .font(style_title)
                                .color(fg_primary),
                        )
                        .child(
                            text(format!(
                                "连接状态：{} | 服务端 PID：{} | 协议版本：v{} | 往返延迟：{}",
                                s.snapshot.status_label,
                                s.snapshot
                                    .server_pid
                                    .map_or_else(|| "-".to_string(), |p| p.to_string()),
                                s.snapshot.protocol_version,
                                rtt_display,
                            ))
                            .font(style_base)
                            .color(fg_secondary),
                        )
                        .child(
                            text("客户端仅通过 0600 UDS + yamux + protobuf 控制帧与无头 harnixd 通信。")
                                .font(style_sm)
                                .color(fg_muted),
                        ),
                ),
        )
        .child(
            col()
                .key("composer-card")
                .w_full()
                .px(12.0)
                .py(12.0)
                .gap(10.0)
                .radius(t.layout.radius_lg)
                .fill(panel)
                .border(1.0, border_strong)
                .child(
                    row()
                        .key("composer-top")
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            row()
                                .key("composer-context")
                                .gap(8.0)
                                .center_y()
                                .child(
                                    el()
                                        .key("endpoint-chip")
                                        .px(8.0)
                                        .py(3.0)
                                        .radius(t.layout.radius_pill)
                                        .fill(elevated)
                                        .border(1.0, border_subtle)
                                        .child(
                                            text(s.snapshot.endpoint_label.clone())
                                                .font(style_xs)
                                                .color(fg_secondary),
                                        ),
                                )
                                .child(
                                    el()
                                        .key("project-chip")
                                        .px(8.0)
                                        .py(3.0)
                                        .radius(t.layout.radius_pill)
                                        .fill(elevated)
                                        .border(1.0, border_subtle)
                                        .child(text("harnix").font(style_xs).color(fg_secondary)),
                                ),
                        )
                        .child(
                            el()
                                .key("control-authority-pill")
                                .px(10.0)
                                .py(3.0)
                                .radius(t.layout.radius_pill)
                                .fill(if s.snapshot.connected {
                                    accent.alpha(0.16)
                                } else {
                                    elevated
                                })
                                .border(1.0, if s.snapshot.connected { accent } else { border_subtle })
                                .child(
                                    text(if s.snapshot.connected {
                                        "● 控制权: 可写"
                                    } else {
                                        "○ 控制权: 待连接"
                                    })
                                    .font(style_xs)
                                    .color(if s.snapshot.connected { accent } else { fg_muted }),
                                ),
                        ),
                )
                .child(
                    text("在此向 harnixd 发起控制探测；M2 阶段接入完整 Agent 多线程会话与输入框")
                        .font(style_base)
                        .color(fg_muted),
                )
                .child(
                    row()
                        .key("composer-bottom")
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            text("模式：M0 协议通道验证")
                                .font(style_xs)
                                .color(fg_secondary),
                        )
                        .child(
                            el()
                                .key("send-ping-btn")
                                .px(12.0)
                                .py(5.0)
                                .radius(t.layout.radius_sm)
                                .fill(accent)
                                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                                    if let Some(client) = &s.client {
                                        s.pending_ping = true;
                                        client.request_ping();
                                        tx.wake_after(Duration::from_millis(20));
                                    }
                                })
                                .child(text("发送 Ping 探针").font(style_sm_med).color(canvas)),
                        ),
                ),
        );

    let mut logs_col = col().key("drawer-logs").w_full().gap(4.0);
    for (idx, line) in s.snapshot.frame_logs.iter().rev().take(8).enumerate() {
        logs_col = logs_col.child(
            text(line.clone())
                .key(format!("log-{idx}"))
                .font(style_xs)
                .color(fg_secondary),
        );
    }

    let right_drawer = col()
        .key("right-drawer")
        .w(s.drawer_width)
        .h_full()
        .px(12.0)
        .py(12.0)
        .gap(12.0)
        .fill(panel)
        .border(1.0, border_subtle)
        .child(
            row()
                .key("drawer-header")
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("工作抽屉 · ServerInfo")
                        .font(style_sm_med)
                        .color(fg_primary),
                )
                .child(text("M0 协议状态").font(style_xs).color(fg_muted)),
        )
        .child(
            col()
                .key("server-info-card")
                .w_full()
                .px(10.0)
                .py(10.0)
                .gap(6.0)
                .radius(t.layout.radius_sm)
                .fill(elevated)
                .border(1.0, border_subtle)
                .child(
                    text(format!("服务端版本: {}", s.snapshot.server_version))
                        .font(style_xs)
                        .color(fg_secondary),
                )
                .child(
                    text(format!("系统架构: {}", s.snapshot.os_arch))
                        .font(style_xs)
                        .color(fg_secondary),
                )
                .child(
                    text(format!("运行时间: {} ms", s.snapshot.uptime_ms))
                        .font(style_xs)
                        .color(fg_secondary),
                )
                .child(
                    text(format!("最近序列号: #{}", s.snapshot.last_ping_seq))
                        .font(style_xs)
                        .color(fg_secondary),
                ),
        )
        .child(text("近期控制帧记录").font(style_xs).color(fg_muted))
        .child(logs_col);

    let mut body = row().key("workspace-body").w_full().grow(1.0).min_h(0.0);
    if s.left_rail_open {
        body = body.child(left_rail);
    }
    body = body.child(center_stage);
    if s.drawer_open {
        body = body.child(right_drawer);
    }

    let statusbar = row()
        .key("statusbar")
        .w_full()
        .h(t.layout.statusbar_height)
        .px(12.0)
        .justify_between()
        .center_y()
        .fill(panel)
        .border(1.0, border_subtle)
        .child(
            row()
                .key("statusbar-left")
                .gap(8.0)
                .center_y()
                .child(
                    el().key("status-dot")
                        .w(7.0)
                        .h(7.0)
                        .radius(t.layout.radius_pill)
                        .fill(status_dot),
                )
                .child(
                    text(format!(
                        "{} · {} · {}",
                        s.snapshot.status_label,
                        s.snapshot.endpoint_label,
                        s.mode.label()
                    ))
                    .font(style_xs)
                    .color(fg_secondary),
                ),
        )
        .child(
            text(format!(
                "{} | 协议 v{} | RTT {}",
                s.theme_kind.label(),
                s.snapshot.protocol_version,
                rtt_display
            ))
            .font(style_xs)
            .color(fg_muted),
        );

    col()
        .key("harnix-shell-root")
        .w_full()
        .h_full()
        .fill(canvas)
        .child(topbar)
        .child(body)
        .child(statusbar)
}

fn arm_startup_probe(tx: &mut Tx, attempt: u32) {
    tx.after_presented::<DesktopState>(move |app, outcome, tx| {
        let presented = matches!(outcome, PresentedOutcome::Presented(_));
        if (presented && !app.snapshot.connecting) || attempt >= 16 {
            let ms = app.proc_start.elapsed().as_secs_f64() * 1000.0;
            println!(
                "STARTUP_MS={ms:.2} ATTEMPT={attempt} CONNECTED={} PID={} RTT_MS={:.2} OUTCOME={outcome:?}",
                app.snapshot.connected,
                app.snapshot.server_pid.unwrap_or(0),
                app.snapshot.last_ping_rtt_ms.unwrap_or(-1.0),
            );
            std::process::exit(if app.snapshot.connected && presented { 0 } else { 1 });
        }
        tx.wake_after(Duration::from_millis(20));
        arm_startup_probe(tx, attempt + 1);
    });
}

fn poll_desktop(s: &mut DesktopState, _t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(client) = &s.client
        && let Some(latest) = client.drain_latest()
    {
        s.snapshot = latest;
        s.pending_ping = false;
        changed = true;
    }

    if s.measure_startup && !s.startup_armed {
        s.startup_armed = true;
        arm_startup_probe(tx, 1);
        changed = true;
    } else if s.measure_startup && s.startup_armed && !s.snapshot.connecting {
        changed = true;
    }

    if s.snapshot.connecting || s.pending_ping {
        tx.wake_after(Duration::from_millis(25));
    }

    changed
}

/// 启动桌面窗口主循环。
pub fn run_window(state: DesktopState) {
    let spec = AppSpec {
        poll: Some(poll_desktop),
        ..AppSpec::without_init("Harnix", (1280.0, 800.0), view_desktop)
    };
    App::new(spec).with_state(state).args(Vec::new()).run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn headless_runtime_renders_dark_and_light_layouts() {
        let mut state = DesktopState::new(AppMode::FullWorkspace, None, false, Instant::now());
        state.snapshot.connecting = false;
        state.snapshot.connected = true;
        state.snapshot.server_pid = Some(12345);
        state.snapshot.protocol_version = 1;
        state.snapshot.last_ping_rtt_ms = Some(0.42);

        let mut rt = Runtime::new(state, view_desktop, (1280.0, 800.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.state.theme_kind = ThemeKind::Light;
        rt.frame(1.0 / 60.0);
        rt.state.drawer_open = false;
        rt.state.left_rail_open = false;
        rt.frame(1.0 / 60.0);
    }
}
