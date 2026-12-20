use super::*;
use harnix_protocol::{LspLocation, LspQueryResp};

const PAGE_SIZE: usize = 50;

#[derive(Default)]
pub(super) struct Matches {
    pub(super) entries: Vec<LspLocation>,
    references: bool,
    visible: usize,
}

impl DesktopState {
    pub(super) fn show_lsp_result(&mut self, kind: &str, resp: LspQueryResp) {
        self.lsp_last_ms = resp.elapsed_ms;
        self.lsp_indexing = resp.indexing;
        if kind == "diagnostics" || !resp.diagnostics.is_empty() {
            self.lsp_diagnostics = resp.diagnostics;
        }
        let indexing = self.tr("正在建立索引，请稍后再试", "Indexing, try again shortly");
        match kind {
            "hover" => {
                self.lsp_hover = if !resp.hover_markdown.is_empty() {
                    resp.hover_markdown
                } else if resp.indexing == Some(true) {
                    indexing.into()
                } else {
                    self.tr("无悬停文档", "No hover documentation").into()
                };
            }
            "workspace_symbol" => {
                self.lsp_matches = Matches::default();
                self.lsp_symbols = resp.symbols;
            }
            "definition" | "references" => {
                self.lsp_matches = Matches::default();
                self.lsp_symbols.clear();
                self.lsp_hover.clear();
                match resp.locations.as_slice() {
                    [] => {
                        self.status_notice = if resp.indexing == Some(true) {
                            indexing
                        } else {
                            self.tr("未找到目标", "No matches found")
                        }
                        .into();
                    }
                    [loc] if kind == "definition" => {
                        self.status_notice.clear();
                        self.jump_to_file_location(&loc.file_path, loc.line, loc.col_utf16, None);
                    }
                    _ => {
                        if kind == "definition" {
                            self.show_tab(DrawerTab::Lsp);
                        }
                        self.status_notice.clear();
                        self.lsp_matches = Matches {
                            entries: resp.locations,
                            references: kind == "references",
                            visible: PAGE_SIZE,
                        };
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn build_drawer_lsp(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let status_line = s.lsp_status.as_ref().map_or_else(
        || s.tr("代码导航", "Code navigation").to_string(),
        |st| {
            let trust = if st.trusted {
                s.tr("已信任", "Trusted")
            } else {
                s.tr("受限", "Restricted")
            };
            let state = if s.lsp_indexing == Some(true) {
                s.tr("正在建立索引", "Indexing")
            } else {
                trust
            };
            format!(
                "{} · {state} · {} ms · PID {}",
                st.language, s.lsp_last_ms, st.pid
            )
        },
    );
    let mut actions = row().key("lsp-actions").w_full().gap(6.0);
    for (key, label, kind) in [
        (
            "lsp-def-btn",
            s.tr("定义 F12", "Definition F12"),
            "definition",
        ),
        ("lsp-ref-btn", s.tr("引用", "References"), "references"),
        ("lsp-hover-btn", s.tr("悬停", "Hover"), "hover"),
        (
            "lsp-sym-btn",
            s.tr("工作区符号", "Symbols"),
            "workspace_symbol",
        ),
    ] {
        actions = actions.child(
            el().key(key)
                .px(6.0)
                .py(3.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .hover_fill(p.accent.alpha(0.12))
                .on_press(move |s: &mut DesktopState| {
                    let query = if kind == "workspace_symbol" {
                        s.search_input.text.clone()
                    } else {
                        String::new()
                    };
                    s.trigger_lsp_query(kind, query);
                })
                .child(text(label).font(style_xs).color(p.fg_primary)),
        );
    }
    let mut panel = col()
        .key("drawer-lsp")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(
            text(status_line)
                .key("lsp-status")
                .font(style_sm_med)
                .color(p.fg_primary)
                .truncate(),
        );
    if let Some(st) = &s.lsp_status {
        let builds = if st.build_scripts_enabled {
            s.tr("构建脚本已开启", "Build scripts enabled")
        } else {
            s.tr("构建脚本已关闭", "Build scripts disabled")
        };
        let restarts = s.tr("重启次数", "Restarts");
        panel = panel.child(
            text(format!("{builds} · {restarts} {}", st.restarted_count))
                .key("lsp-details")
                .font(style_xs)
                .color(p.fg_secondary)
                .truncate(),
        );
    }
    panel = panel.child(actions);

    if !s.lsp_hover.is_empty() {
        panel = panel.child(
            col()
                .key("lsp-hover-box")
                .w_full()
                .px(8.0)
                .py(6.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .child(
                    text(s.lsp_hover.clone())
                        .font(style_xs)
                        .color(p.fg_secondary),
                ),
        );
    }

    let mut list = col()
        .key("lsp-diag-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let matches = &s.lsp_matches;
    if !matches.entries.is_empty() {
        let label = if matches.references {
            s.tr("引用（含声明）", "References including declaration")
        } else {
            s.tr("定义", "Definitions")
        };
        let note = if s.lsp_indexing == Some(true) {
            s.tr(" · 正在建立索引", " · Indexing")
        } else {
            ""
        };
        list = list.child(
            text(format!("{label} · {}{note}", matches.entries.len()))
                .key("lsp-matches-title")
                .font(style_sm_med)
                .color(p.fg_primary),
        );
        let root = s.workspace_root_str();
        for (idx, loc) in matches.entries.iter().take(matches.visible).enumerate() {
            let file = loc.file_path.clone();
            let path = Path::new(&file);
            let name = path.strip_prefix(&root).unwrap_or(path).display();
            let line = loc.line;
            let col = loc.col_utf16;
            let label = format!(
                "{}:{}  {name}",
                line.saturating_add(1),
                col.saturating_add(1)
            );
            list = list.child(
                el().key(format!("lsp-location-{idx}"))
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .hover_fill(p.accent.alpha(0.12))
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.jump_to_file_location(&file, line, col, Some(tx));
                    })
                    .child(text(label).font(style_xs).color(p.accent).truncate()),
            );
        }
        if matches.entries.len() > matches.visible {
            list = list.child(
                el().key("lsp-show-more")
                    .w_full()
                    .py(6.0)
                    .on_press(|s: &mut DesktopState| s.lsp_matches.visible += PAGE_SIZE)
                    .child(
                        text(s.tr("显示更多", "Show more"))
                            .font(style_xs)
                            .color(p.accent),
                    ),
            );
        }
    }
    for (idx, d) in s.lsp_diagnostics.iter().take(60).enumerate() {
        let file = d.file_path.clone();
        let line = d.line;
        let col_u16 = d.col_utf16;
        list = list.child(
            el().key(format!("diag-{idx}"))
                .w_full()
                .px(8.0)
                .py(4.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.jump_to_file_location(&file, line, col_u16, Some(tx));
                })
                .child(
                    text(format!(
                        "[{}] {}:{} - {}",
                        d.severity,
                        d.line + 1,
                        d.col_utf16 + 1,
                        d.message
                    ))
                    .font(style_xs)
                    .color(if d.severity == "error" {
                        p.danger
                    } else {
                        p.advisor
                    })
                    .truncate(),
                ),
        );
    }
    for (idx, sym) in s.lsp_symbols.iter().take(40).enumerate() {
        if let Some(loc) = &sym.location {
            let file = loc.file_path.clone();
            let line = loc.line;
            let col_u16 = loc.col_utf16;
            list = list.child(
                el().key(format!("sym-{idx}"))
                    .w_full()
                    .px(8.0)
                    .py(3.0)
                    .radius(p.tokens.layout.radius_sm)
                    .fill(p.elevated)
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.jump_to_file_location(&file, line, col_u16, Some(tx));
                    })
                    .child(
                        text(format!("{} · {}:{}", sym.name, loc.file_path, loc.line + 1))
                            .font(style_xs)
                            .color(p.accent)
                            .truncate(),
                    ),
            );
        }
    }
    panel.child(list)
}
