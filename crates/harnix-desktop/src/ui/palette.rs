use super::*;

#[derive(Clone)]
enum Target {
    Import,
    Manage(
        &'static str,
        Option<harnix_protocol::PluginPackageIdentityProto>,
    ),
    Plugin(String),
    Command(&'static str),
    Session(String),
    File(PathBuf),
    Tab(usize),
    Line(usize),
}
impl Target {
    fn run(&self, s: &mut DesktopState, tx: &mut Tx) {
        s.command_palette_open = false;
        s.blur_text_inputs(Some(tx));
        match self {
            Self::Import => s.choose_plugin(tx),
            Self::Manage(action, package) => s.manage_plugin(action, package.clone()),
            Self::Plugin(name) => {
                if s.fill_plugin_command(name) {
                    tx.focus("agent-prompt-input", false);
                }
            }
            Self::Command(id) => s.execute_command(id, Some(tx)),
            Self::Session(id) => s.select_session(id.clone()),
            Self::File(path) => {
                s.open_file(path);
                s.show_tab(DrawerTab::Files);
            }
            Self::Line(n) => {
                let lh = ThemeTokens::for_kind(s.theme_kind)
                    .typography
                    .code_line_height;
                if let Some(tab) = s.active_tab_mut() {
                    tab.cursors.set_single(tab.doc.line_start_byte(n - 1));
                    tab.markdown_preview = false;
                    tab.ensure_caret_visible(lh, Some(tx));
                    s.show_tab(DrawerTab::Files);
                }
            }
            Self::Tab(idx) => {
                s.active_tab = *idx;
                s.show_tab(DrawerTab::Files);
                s.sync_active_tab_to_lsp("open");
            }
        }
    }
}
struct Item {
    title: String,
    description: String,
    target: Target,
}
fn items(s: &DesktopState) -> Vec<Item> {
    let q = s.palette_input.text.trim().to_lowercase();
    let matches = |v: &str| v.to_lowercase().contains(&q);
    let mut items = Vec::new();
    if let Some((_, preview)) = &s.plugins.preview {
        let mut actions = vec![("cancel", s.tr("取消导入", "Cancel"))];
        if !preview.runs_external_code && s.can_manage_plugins() {
            actions.insert(
                0,
                ("install_enable", s.tr("安装并启用", "Install and enable")),
            );
            actions.insert(1, ("install", s.tr("仅安装", "Install only")));
        }
        return actions
            .into_iter()
            .map(|(action, title)| Item {
                title: title.into(),
                description: preview.plugin_id.clone(),
                target: Target::Manage(action, None),
            })
            .collect();
    }
    if s.can_manage_plugins() {
        let title = s.tr("从本地目录导入插件", "Import plugin from folder");
        if !s.snapshot.is_remote && (matches(title) || matches("plugin.import")) {
            items.push(Item {
                title: title.into(),
                description: "plugin.import".into(),
                target: Target::Import,
            });
        }
        for package in &s.plugins.catalog.packages {
            let (action, title) = if package.enabled {
                ("disable", s.tr("停用插件", "Disable plugin"))
            } else {
                ("enable", s.tr("启用插件", "Enable plugin"))
            };
            if !matches(title) && !matches(&package.plugin_id) && !matches(&package.name) {
                continue;
            }
            let identity = harnix_protocol::PluginPackageIdentityProto {
                plugin_id: package.plugin_id.clone(),
                source: package.source_label.clone(),
                version: package.version.clone(),
                content_sha256: package.content_sha256.clone(),
            };
            items.push(Item {
                title: format!("{title} · {}", package.name),
                description: if package.error_message.is_empty() {
                    package.plugin_id.clone()
                } else {
                    package.error_message.clone()
                },
                target: Target::Manage(action, Some(identity)),
            });
        }
    }
    for command in s.plugins.commands.search(&q) {
        items.push(Item {
            title: if command.title.is_empty() {
                format!("/{}", command.full_name)
            } else {
                command.title.clone()
            },
            description: format!("{} · {}", command.source_label, command.full_name),
            target: Target::Plugin(command.full_name.clone()),
        });
    }
    if let Some(raw) = q.strip_prefix(':')
        && let Some(tab) = s.active_tab_ref()
    {
        let limit = tab.doc.line_count();
        if let Ok(n) = raw.trim().parse::<usize>()
            && (1..=limit).contains(&n)
        {
            items.push(Item {
                title: format!("{} {n}", s.tr("跳转到行", "Go to line")),
                description: tab.title.clone(),
                target: Target::Line(n),
            });
        }
        return items;
    }
    if s.mode == AppMode::FullWorkspace {
        for x in s
            .agent_sessions
            .iter()
            .filter(|x| matches(&x.title))
            .take(8)
        {
            items.push(Item {
                title: x.title.clone(),
                description: s.project(),
                target: Target::Session(x.session_id.clone()),
            });
        }
        if !q.is_empty() && q == s.session_search_input.text.trim().to_lowercase() {
            for x in &s.session_search_hits {
                if !items
                    .iter()
                    .any(|item| matches!(&item.target,Target::Session(id) if id==&x.session_id))
                {
                    items.push(Item {
                        title: x.title.clone(),
                        description: x.matched_snippet.clone(),
                        target: Target::Session(x.session_id.clone()),
                    });
                }
            }
        }
    }
    for (index, tab) in s.tabs.iter().enumerate().filter(|(_, x)| matches(&x.title)) {
        items.push(Item {
            title: tab.title.clone(),
            description: tab.path.display().to_string(),
            target: Target::Tab(index),
        });
    }
    if let Some(tree) = &s.workspace_tree
        && !s.snapshot.is_remote
    {
        for file in tree
            .visible_rows()
            .iter()
            .filter(|x| {
                !x.is_dir && matches(&x.name) && !s.tabs.iter().any(|tab| tab.path == x.path)
            })
            .take(14)
        {
            items.push(Item {
                title: file.name.clone(),
                description: file
                    .path
                    .strip_prefix(tree.root())
                    .unwrap_or(&file.path)
                    .display()
                    .to_string(),
                target: Target::File(file.path.clone()),
            });
        }
    }
    if s.mode == AppMode::FullWorkspace {
        for (cmd, name, key) in [
            (
                "view.files",
                s.tr("打开文件与目录树", "Open files & tree"),
                "⌘P",
            ),
            ("view.ssh", s.tr("SSH 终端", "SSH terminal"), "⌘⌥T"),
            (
                "workbench.settings",
                s.tr("设置与扩展", "Settings & extensions"),
                "⌘,",
            ),
        ] {
            if matches(name) || matches(cmd) {
                items.push(Item {
                    title: name.to_string(),
                    description: key.to_string(),
                    target: Target::Command(cmd),
                });
            }
        }
    }
    for cmd in s.commands.search(&q, s.locale) {
        items.push(Item {
            title: t(s.locale, cmd.title_key).into(),
            description: cmd.shortcut_hint.into(),
            target: Target::Command(cmd.id),
        });
    }
    items
}

pub(super) fn key(s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if s.plugins.preview.is_some() {
            s.manage_plugin("cancel", None);
        }
        s.command_palette_open = false;
        s.blur_text_inputs(Some(tx));
        return true;
    }
    if !matches!(ev.key, Key::Up | Key::Down | Key::Enter) {
        s.palette_index = 0;
        return false;
    }
    let options = items(s);
    if options.is_empty() {
        return true;
    }
    let n = options.len();
    s.palette_index = match ev.key {
        Key::Down => (s.palette_index + 1) % n,
        Key::Up => (s.palette_index + n - 1) % n,
        _ => {
            options[s.palette_index.min(n - 1)].target.run(s, tx);
            return true;
        }
    };
    tx.scroll_into_view(format!("palette-item-{}", s.palette_index));
    true
}
pub(super) fn view(s: &DesktopState, p: &Palette) -> El {
    let mut list = scroll_column("palette-results").px(8.).py(6.);
    let entries = items(s);
    let current = s.palette_index.min(entries.len().saturating_sub(1));
    if entries.is_empty() {
        list = list.child(
            small(
                if s.palette_input.text.starts_with(':') {
                    format!(
                        "{} 1 – {}",
                        s.tr("输入行号", "Line number"),
                        s.active_tab_ref().map_or(1, |t| t.doc.line_count())
                    )
                } else {
                    s.tr("没有匹配项", "No results").to_owned()
                },
                p.fg_muted,
            )
            .px(10.)
            .py(14.),
        );
    }
    if let Some((_, v)) = &s.plugins.preview {
        let summary = if v.runs_external_code {
            s.tr(
                "包含可执行入口，当前版本不允许启用",
                "Executable plugins are unavailable",
            )
        } else {
            s.tr("不启动外部程序", "No external programs")
        };
        let mut lines = vec![
            format!("{} · {} · {}", v.name, v.version, summary),
            v.source.clone(),
            format!("SHA-256  {}", v.digest),
            s.workspace_root_str(),
        ];
        lines.extend(
            v.contributions
                .iter()
                .map(|x| format!("{} · {}  {}", x.kind, x.local_name, x.title)),
        );
        lines.extend(
            v.capabilities
                .iter()
                .map(|x| format!("{} · {}  {}", x.resource, x.action, x.scope.join(", "))),
        );
        for (index, label) in lines.into_iter().enumerate() {
            list = list.child(
                text(label)
                    .key(format!("plugin-preview-{index}"))
                    .font(ui_text(13., 400., 19.))
                    .color(p.fg_primary)
                    .w_full()
                    .wrap_anywhere()
                    .px(10.)
                    .py(3.),
            );
        }
    }
    let mut group = "";
    for (idx, item) in entries.into_iter().enumerate() {
        let (name, icon) = match &item.target {
            Target::Command(_) | Target::Import | Target::Manage(..) | Target::Plugin(_) => {
                (s.tr("命令", "Commands"), &icons::ZAP)
            }
            Target::Session(_) => (s.tr("会话", "Sessions"), &icons::MESSAGE),
            _ => (s.tr("文件", "Files"), &icons::FILE_CODE),
        };
        if name != group {
            list = list.child(hint(name, p.fg_muted).px(10.).py(6.));
            group = name;
        }
        list = list.child(
            row()
                .key(format!("palette-item-{idx}"))
                .label(item.title.clone())
                .w_full()
                .h(38.)
                .px(10.)
                .gap(9.)
                .center_y()
                .radius(10.)
                .fill(if current == idx { p.overlay } else { p.panel })
                .hover_fill(p.hover)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| item.target.run(s, tx))
                .child(glyph(icon, p.fg_secondary))
                .child(
                    small(item.title, p.fg_primary)
                        .max_w(p.layout.width.min(620.) * 0.58)
                        .truncate(),
                )
                .child(el().grow(1.))
                .child(hint(item.description, p.fg_secondary).shrink().truncate()),
        );
    }
    let input = row()
        .key("palette-input-box")
        .w_full()
        .h(48.)
        .px(14.)
        .gap(8.)
        .center_y()
        .child(glyph(&icons::SEARCH, p.fg_secondary))
        .child(
            single_line_field(
                &s.palette_input,
                ui_text(14., 400., 22.),
                "palette-input",
                s.tr("搜索会话、文件或命令", "Search sessions, files or commands"),
                p,
                |s| &mut s.palette_input,
            )
            .shrink()
            .on_input_key(key),
        )
        .child(kbd(p, "Esc").on_press(|s: &mut DesktopState, tx: &mut Tx| {
            if s.plugins.preview.is_some() {
                s.manage_plugin("cancel", None);
            }
            s.command_palette_open = false;
            s.blur_text_inputs(Some(tx));
        }));
    const RADIUS: f32 = 18.;
    const BORDER: f32 = 1.;
    let modal_w = (p.layout.width - 96.).clamp(320., 760.);
    let modal = col()
        .key("command-palette-modal")
        .w(modal_w)
        .h_full()
        .max_h(560.)
        .min_h(0.)
        .radius(RADIUS)
        .border(BORDER, p.border_strong)
        .fill(p.canvas)
        .shadow(28., 72., Color::BLACK.alpha(0.55))
        // 卡片自己吞掉空白处点击，避免穿透到后面的遮罩把弹窗关掉。
        .on_press(|_: &mut DesktopState, _: &mut Tx| {})
        .clip_rounded(RADIUS - BORDER)
        .child(input)
        .child(line(p))
        .child(list);
    col()
        .key("command-palette-backdrop")
        .w_full()
        .h_full()
        .absolute(0., 0.)
        .center()
        .px(((p.layout.width - modal_w) / 2.).max(12.))
        .py(24.)
        .child(with_backdrop_blur(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .fill(Color::BLACK.alpha(if s.theme_kind == ThemeKind::Dark {
                    0.64
                } else {
                    0.28
                }))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    if s.plugins.preview.is_some() {
                        s.manage_plugin("cancel", None);
                    }
                    s.command_palette_open = false;
                    s.blur_text_inputs(Some(tx));
                }),
            p,
            8.,
        ))
        .child(modal)
        .modal_tx(false, |s: &mut DesktopState, tx: &mut Tx| {
            if s.plugins.preview.is_some() {
                s.manage_plugin("cancel", None);
            }
            s.command_palette_open = false;
            s.blur_text_inputs(Some(tx));
        })
}
