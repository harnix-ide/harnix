//! 根层浮层：输入框、内联改写和设置里的选择器都贴着触发按钮弹出。
//!
//! 选择菜单统一做成参考稿那种富下拉卡片：顶部小标题，每项带图标、粗体标题、
//! 一行说明和右侧选中勾。

use super::*;
use rune::{Align, Side};

const GAP: f32 = 6.0;
const QUICK_MENU_W: f32 = 248.0;
const COMPOSER_MENU_W: f32 = 380.0;
const MODEL_MENU_W: f32 = 380.0;
const INLINE_MODEL_W: f32 = 340.0;
const SETTINGS_MENU_W: f32 = 340.0;
const SETTINGS_ROLE_W: f32 = 380.0;

fn menu_surface(key: impl Into<String> + rune::IntoMemoKey, width: f32, p: &Palette) -> El {
    col()
        .key(key)
        .w(width)
        .min_w(0.0)
        .min_h(0.0)
        .shrink()
        .px(6.0)
        .py(6.0)
        .gap(2.0)
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .radius(14.0)
        .shadow(
            20.0,
            48.0,
            if p.tokens.kind == ThemeKind::Dark {
                Color::BLACK.alpha(0.48)
            } else {
                p.fg_primary.alpha(0.12)
            },
        )
}

fn menu_header(label: impl Into<String>, p: &Palette) -> El {
    el().w_full().px(10.0).pt(5.0).pb(4.0).child(
        text(label.into())
            .font(ui_text(11.5, 500.0, 16.0))
            .color(p.fg_muted)
            .truncate(),
    )
}

struct ExecModeOpt {
    value: &'static str,
    icon: &'static rune::Icon,
    icon_color: Option<Color>,
    title: &'static str,
    tag: Option<&'static str>,
    description: &'static str,
}

#[allow(clippy::too_many_arguments)]
fn rich_row_tagged(
    key: impl Into<String> + rune::IntoMemoKey,
    icon: &'static rune::Icon,
    icon_color_override: Option<Color>,
    title: impl Into<String>,
    tag: Option<&'static str>,
    description: impl Into<String>,
    selected: bool,
    p: &Palette,
) -> El {
    let description = description.into();
    let mut title_row = row().w_full().min_w(0.0).gap(6.0).center_y().child(
        text(title.into())
            .font(ui_text(13.0, 600.0, 19.0))
            .color(p.fg_primary)
            .truncate(),
    );
    if let Some(tag_label) = tag {
        title_row = title_row.child(
            el().px(6.0)
                .h(18.0)
                .radius(999.0)
                .center()
                .fill(p.elevated)
                .child(hint(tag_label, p.fg_secondary)),
        );
    }
    let mut copy = col().grow(1.0).min_w(0.0).gap(2.0).child(title_row);
    if !description.is_empty() {
        copy = copy.child(
            text(description)
                .font(ui_text(11.5, 400.0, 16.5))
                .color(p.fg_muted)
                .wrap(),
        );
    }
    let ico_color = icon_color_override.unwrap_or(if selected {
        p.fg_primary
    } else {
        p.fg_secondary
    });
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .radius(10.0)
        .fill(if selected { p.overlay } else { p.panel })
        .hover_fill(p.overlay)
        .press_fill(p.press)
        .child(
            el().size(18.0, 18.0)
                .center()
                .shrink()
                .child(glyph(icon, ico_color)),
        )
        .child(copy)
        .child(el().w(16.0).center().shrink().child(if selected {
            glyph(&icons::CHECK, p.fg_primary)
        } else {
            el().size(16.0, 16.0)
        }))
}

fn rich_row(
    key: impl Into<String> + rune::IntoMemoKey,
    icon: &'static rune::Icon,
    title: impl Into<String>,
    description: impl Into<String>,
    selected: bool,
    p: &Palette,
) -> El {
    rich_row_tagged(key, icon, None, title, None, description, selected, p)
}

fn compact_row(
    key: impl Into<String> + rune::IntoMemoKey,
    icon: &'static rune::Icon,
    label: impl Into<String>,
    shortcut: Option<&str>,
    p: &Palette,
) -> El {
    let mut row = row()
        .key(key)
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(9.0)
        .center_y()
        .radius(8.0)
        .hover_fill(p.overlay)
        .press_fill(p.press)
        .child(glyph(icon, p.fg_secondary))
        .child(
            text(label.into())
                .font(ui_text(13.0, 500.0, 18.0))
                .color(p.fg_primary)
                .grow(1.0)
                .truncate(),
        );
    if let Some(shortcut) = shortcut {
        row = row.child(kbd(p, shortcut));
    }
    row
}

fn role_icon(role: &str) -> &'static rune::Icon {
    match role {
        "designer" => &icons::ROLE_DESIGN,
        "implementer" => &icons::ROLE_CODE,
        "diagnoser" => &icons::ROLE_DIAGNOSE,
        "fixer" => &icons::ROLE_FIX,
        "reviewer" => &icons::ROLE_REVIEW,
        _ => &icons::CIRCLE_CHECK,
    }
}

fn exec_mode_options(s: &DesktopState, p: &Palette) -> [ExecModeOpt; 3] {
    [
        ExecModeOpt {
            value: "advisor",
            icon: &icons::LOCK,
            icon_color: None,
            title: s.tr("询问审核", "Request Review"),
            tag: None,
            description: s.tr(
                "命令在沙箱中运行，涉及文件写入或敏感命令前先询问确认。",
                "Run in sandbox; ask before file writes or sensitive commands.",
            ),
        },
        ExecModeOpt {
            value: "execute",
            icon: &icons::SHIELD,
            icon_color: None,
            title: s.tr("自动判断", "Auto"),
            tag: Some(s.tr("默认", "Default")),
            description: s.tr(
                "按安全策略自动放行常规操作，仅高风险或越界命令暂停确认。",
                "Auto-allow safe actions; pause for risky or out-of-scope commands.",
            ),
        },
        ExecModeOpt {
            value: "full",
            icon: &icons::SHIELD_ALERT,
            icon_color: Some(p.advisor),
            title: s.tr("完全放行", "Full Auto"),
            tag: None,
            description: s.tr(
                "不再逐条确认，直接放行全部命令与改动（仅建议用于可信项目）。",
                "Run all commands and edits without prompts (trusted repos only).",
            ),
        },
    ]
}

fn anchor_click_popup(
    surface: El,
    anchor: &str,
    side: Side,
    align: Align,
    role: &'static str,
    label: impl Into<String>,
) -> El {
    surface
        .anchored_fit(anchor, side, align, GAP)
        .role(role)
        .label(label)
        .modal_tx(true, |s: &mut DesktopState, tx: &mut Tx| {
            s.close_picker(Some(tx));
        })
}

fn composer_visible(s: &DesktopState, p: &Palette) -> bool {
    s.mode != AppMode::LiteSingleFile
        && !p.layout.maximized
        && !(p.layout.mobile && s.mobile_panel)
        && !s.settings_open
        && !s.launcher_open
        && !s.global_search_open
        && !s.command_palette_open
        && s.dialog.is_none()
        && s.new_project.is_none()
        && s.files.pending.is_none()
}

fn inline_edit_visible(s: &DesktopState, p: &Palette) -> bool {
    if !s.editor_visible()
        || s.command_palette_open
        || s.launcher_open
        || s.global_search_open
        || s.dialog.is_some()
        || s.new_project.is_some()
        || s.files.pending.is_some()
    {
        return false;
    }
    let Some(ie) = s.inline_edit.as_ref() else {
        return false;
    };
    let Some(tab) = s.active_tab_ref() else {
        return false;
    };
    if tab.id != ie.tab_id {
        return false;
    }
    let split = s.mode == AppMode::LiteSingleFile
        && s.split_preview
        && tab.cached_markdown.is_some()
        && p.layout.width > 760.;
    !tab.markdown_preview || split
}

/// 所有点击类浮层和输入联想浮层都在这里按当前状态生成，挂到窗口根节点上。
pub(super) fn layers(s: &DesktopState, p: &Palette) -> Vec<El> {
    let mut out = Vec::new();
    if s.files.pending.is_some()
        || s.dialog.is_some()
        || s.new_project.is_some()
        || s.command_palette_open
        || s.launcher_open
        || s.global_search_open
    {
        return out;
    }
    // 设置页里的选择器跟设置弹窗共用同一套中性深色配色。
    let settings_picker = matches!(
        &s.picker_menu,
        PickerMenu::SettingsRoleModel(_)
            | PickerMenu::SettingsExecMode
            | PickerMenu::SettingsDefaultRole
            | PickerMenu::SettingsLocale
            | PickerMenu::ConnectionKind
    );
    let sp = settings_palette(p);
    let p = if settings_picker { &sp } else { p };
    match &s.picker_menu {
        PickerMenu::None => {
            if composer_visible(s, p)
                && let Some(popup) = autocomplete_popup(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::TopMenu(kind) => {
            if let Some(popup) = top_menu_popup(s, p, *kind) {
                out.push(popup);
            }
        }
        PickerMenu::QuickActions => {
            if composer_visible(s, p)
                && let Some(popup) = composer_quick_actions(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::Workspace => {
            if composer_visible(s, p)
                && let Some(popup) = workspaces::switcher(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::WorkspaceAccess(prefix) => {
            if let Some(popup) = workspace_access_picker(s, p, prefix) {
                out.push(popup);
            }
        }
        PickerMenu::Mode | PickerMenu::Role => {
            if composer_visible(s, p)
                && let Some(popup) = composer_picker(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::Model => {
            if composer_visible(s, p)
                && p.layout.stage > 480.0
                && let Some(popup) = composer_model_picker(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::InlineEditModel => {
            if inline_edit_visible(s, p)
                && let Some(popup) = inline_edit_model_picker(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::SettingsRoleModel(role_name) => {
            if let Some(popup) = settings_role_model_picker(s, p, role_name) {
                out.push(popup);
            }
        }
        PickerMenu::SettingsExecMode => {
            if s.settings_open
                && s.settings_section == SettingsSection::Preferences
                && let Some(popup) = settings_exec_mode_picker(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::SettingsDefaultRole => {
            if s.settings_open
                && s.settings_section == SettingsSection::Preferences
                && let Some(popup) = settings_default_role_picker(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::SettingsLocale => {
            if s.settings_open
                && s.settings_section == SettingsSection::Appearance
                && let Some(popup) = settings_locale_picker(s, p)
            {
                out.push(popup);
            }
        }
        PickerMenu::ConnectionKind => {
            if s.settings_open
                && matches!(
                    s.settings_section,
                    SettingsSection::Models | SettingsSection::Providers
                )
                && let Some(popup) = connection_kind_picker(s, p)
            {
                out.push(popup);
            }
        }
    }
    out
}

fn insert_prompt_trigger(s: &mut DesktopState, tx: &mut Tx, trigger: char) {
    s.close_picker(Some(tx));
    s.blur_text_inputs(Some(tx));
    let mut next = s.agent_prompt_input.text.trim_end().to_string();
    if !next.is_empty() {
        next.push(' ');
    }
    next.push(trigger);
    s.agent_prompt_input = TextEdit::new(next);
    s.agent_prompt_input.focused = true;
    tx.focus("agent-prompt-input", true);
}

fn insert_slash_trigger(s: &mut DesktopState, tx: &mut Tx) {
    if !s.agent_prompt_input.text.trim().is_empty() {
        s.close_picker(Some(tx));
        s.blur_text_inputs(Some(tx));
        s.agent_prompt_input.focused = true;
        tx.focus("agent-prompt-input", true);
        s.status_notice = s
            .tr(
                "快捷命令需要空输入框；请先清空草稿，再输入 /",
                "Actions need an empty prompt. Clear the draft, then type /.",
            )
            .into();
        return;
    }
    insert_prompt_trigger(s, tx, '/');
}

fn open_drawer_from_menu(s: &mut DesktopState, tx: &mut Tx, tab: DrawerTab) {
    s.close_picker(Some(tx));
    if tab == DrawerTab::Search {
        s.open_global_search_with_focus(Some(tx), false);
    } else {
        s.blur_text_inputs(Some(tx));
        s.activate_tab(tab);
    }
}

/// 输入框左侧的 `+`：贴着按钮上方弹出添加上下文和快捷操作菜单，不再直接打开右侧抽屉。
fn composer_quick_actions(s: &DesktopState, p: &Palette) -> Option<El> {
    let mut panel = menu_surface("composer-quick-actions-panel", QUICK_MENU_W, p)
        .max_h(360.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(menu_header(s.tr("添加上下文", "Add context"), p));
    let can_edit_prompt = s.whole_workspace();
    let has_project = !s.no_project;
    panel = panel
        .child(
            compact_row(
                "quick-action-mentions",
                &icons::AT,
                s.tr("引用文件", "Mentions"),
                Some("@"),
                p,
            )
            .disabled(!can_edit_prompt || !has_project)
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                insert_prompt_trigger(s, tx, '@');
            }),
        )
        .child(
            compact_row(
                "quick-action-slash",
                &icons::SLASH,
                s.tr("快捷命令", "Actions"),
                Some("/"),
                p,
            )
            .disabled(!can_edit_prompt)
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                insert_slash_trigger(s, tx);
            }),
        )
        .child(
            compact_row(
                "quick-action-files",
                &icons::FILE_CODE,
                s.tr("文件", "Files"),
                Some("⌘P"),
                p,
            )
            .disabled(!has_project)
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                open_drawer_from_menu(s, tx, DrawerTab::Files);
            }),
        )
        .child(
            compact_row(
                "quick-action-review",
                &icons::DIFF,
                s.tr("审阅", "Review"),
                Some("⌘⇧R"),
                p,
            )
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                open_drawer_from_menu(s, tx, DrawerTab::Review);
            }),
        )
        .child(
            compact_row(
                "quick-action-search",
                &icons::SEARCH,
                s.tr("搜索", "Search"),
                Some("⌘⇧F"),
                p,
            )
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                open_drawer_from_menu(s, tx, DrawerTab::Search);
            }),
        )
        .child(
            compact_row(
                "quick-action-more",
                &icons::DOTS,
                s.tr("更多快捷操作", "More actions"),
                None,
                p,
            )
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                open_drawer_from_menu(s, tx, DrawerTab::Launcher);
            }),
        );
    Some(anchor_click_popup(
        panel,
        "composer-quick-plus",
        Side::Top,
        Align::Start,
        "menu",
        s.tr("添加上下文", "Add context"),
    ))
}

fn workspace_access_picker(s: &DesktopState, p: &Palette, prefix: &'static str) -> Option<El> {
    if !s.snapshot.connected || s.snapshot.sftp_only {
        return None;
    }
    let anchor = format!("{prefix}-lease-pill");
    let writer = s.writer();
    let managed = s.access.managed && s.access.state.is_some();
    let panel = menu_surface("workspace-access-picker-panel", 336.0, p)
        .child(menu_header(s.tr("当前工作区", "This Workspace"), p))
        .child(
            rich_row(
                "lease-opt-writable",
                &icons::SHIELD_CHECK,
                s.tr("可写模式", "Writable"),
                s.tr(
                    "允许编辑文件、运行命令并审批改动。",
                    "Edit files, run commands, and approve changes.",
                ),
                writer,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                if !s.writer() && managed {
                    s.access_action("request", 0);
                }
                s.close_picker(Some(tx));
            }),
        )
        .child(
            rich_row(
                "lease-opt-readonly",
                &icons::SHIELD,
                s.tr("只读旁观", "Read-only"),
                s.tr(
                    "仅查看对话和代码，不改文件、不执行命令。",
                    "View only; no edits or command execution.",
                ),
                !writer,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                if s.writer() && managed {
                    s.access_action("release", 0);
                }
                s.close_picker(Some(tx));
            }),
        );
    Some(anchor_click_popup(
        panel,
        &anchor,
        if prefix == "composer" {
            Side::Top
        } else {
            Side::Bottom
        },
        Align::End,
        "menu",
        s.tr("工作区写入权限", "Workspace access"),
    ))
}

fn top_menu_item(key: &str, label: &str, shortcut: Option<&str>, p: &Palette) -> El {
    let mut item = row()
        .key(key.to_string())
        .w_full()
        .h(28.0)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .radius(7.0)
        .hover_fill(p.hover)
        .press_fill(p.press)
        .child(small(label, p.fg_primary).grow(1.0).shrink().truncate());
    if let Some(sc) = shortcut {
        item = item.child(kbd(p, sc));
    }
    item
}

fn top_menu_sep(p: &Palette) -> El {
    el().w_full().px(6.0).py(4.0).child(line(p))
}

fn top_menu_popup(s: &DesktopState, p: &Palette, kind: TopMenuKind) -> Option<El> {
    let (anchor, panel_key, label) = match kind {
        TopMenuKind::File => (
            "top-menu-file",
            "top-menu-file-panel",
            s.tr("文件菜单", "File menu"),
        ),
        TopMenuKind::Edit => (
            "top-menu-edit",
            "top-menu-edit-panel",
            s.tr("编辑菜单", "Edit menu"),
        ),
        TopMenuKind::View => (
            "top-menu-view",
            "top-menu-view-panel",
            s.tr("视图菜单", "View menu"),
        ),
        TopMenuKind::Help => (
            "top-menu-help",
            "top-menu-help-panel",
            s.tr("帮助菜单", "Help menu"),
        ),
    };
    let mut panel = menu_surface(panel_key, 224.0, p);
    let is_lite = s.mode == AppMode::LiteSingleFile;
    let has_tab = !s.tabs.is_empty();
    let can_edit_buf = has_tab && s.editor_visible();
    match kind {
        TopMenuKind::File => {
            if !is_lite {
                panel = panel.child(
                    top_menu_item(
                        "menu-act-new-session",
                        s.tr("新建会话", "New session"),
                        None,
                        p,
                    )
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.close_picker(Some(tx));
                        s.blur_text_inputs(Some(tx));
                        s.start_new_session();
                        tx.focus("agent-prompt-input", false);
                    }),
                );
            }
            panel = panel
                .child(
                    top_menu_item(
                        "menu-act-open-folder",
                        s.tr("打开项目文件夹…", "Open folder…"),
                        Some("⌘⌥O"),
                        p,
                    )
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.close_picker(Some(tx));
                        s.execute_command("file.open_folder", Some(tx));
                    }),
                )
                .child(
                    top_menu_item(
                        "menu-act-open-file",
                        s.tr("打开文件…", "Open file…"),
                        Some("⌘O"),
                        p,
                    )
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.close_picker(Some(tx));
                        s.execute_command("file.open", Some(tx));
                    }),
                )
                .child(top_menu_sep(p))
                .child(
                    top_menu_item(
                        "menu-act-save",
                        s.tr("保存当前文件", "Save file"),
                        Some("⌘S"),
                        p,
                    )
                    .disabled(!has_tab)
                    .opacity(if has_tab { 1.0 } else { 0.45 })
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.close_picker(Some(tx));
                        s.execute_command("file.save", Some(tx));
                    }),
                )
                .child(
                    top_menu_item(
                        "menu-act-save-all",
                        s.tr("保存全部", "Save all"),
                        Some("⌘⌥S"),
                        p,
                    )
                    .disabled(!has_tab)
                    .opacity(if has_tab { 1.0 } else { 0.45 })
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.close_picker(Some(tx));
                        s.execute_command("file.save_all", Some(tx));
                    }),
                );
            if !is_lite {
                panel = panel.child(top_menu_sep(p)).child(
                    top_menu_item("menu-act-settings", s.tr("设置", "Settings"), Some("⌘,"), p)
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.close_picker(Some(tx));
                            s.blur_text_inputs(Some(tx));
                            s.open_settings(s.settings_section);
                        }),
                );
            }
        }
        TopMenuKind::Edit => {
            panel = panel
                .child(
                    top_menu_item("menu-act-undo", s.tr("撤销", "Undo"), Some("⌘Z"), p)
                        .disabled(!can_edit_buf)
                        .opacity(if can_edit_buf { 1.0 } else { 0.45 })
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.close_picker(Some(tx));
                            s.execute_command("editor.undo", Some(tx));
                        }),
                )
                .child(
                    top_menu_item("menu-act-redo", s.tr("重做", "Redo"), Some("⌘⇧Z"), p)
                        .disabled(!can_edit_buf)
                        .opacity(if can_edit_buf { 1.0 } else { 0.45 })
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.close_picker(Some(tx));
                            s.execute_command("editor.redo", Some(tx));
                        }),
                )
                .child(top_menu_sep(p));
            if !is_lite {
                let can_search = !s.no_project;
                panel = panel.child(
                    top_menu_item(
                        "menu-act-search",
                        s.tr("全局全文搜索", "Search workspace"),
                        Some("⌘⇧F"),
                        p,
                    )
                    .disabled(!can_search)
                    .opacity(if can_search { 1.0 } else { 0.45 })
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.close_picker(Some(tx));
                        s.open_global_search_with_focus(Some(tx), false);
                    }),
                );
            }
            panel = panel.child(
                top_menu_item(
                    "menu-act-palette",
                    s.tr("命令面板", "Command palette"),
                    Some("⌘K"),
                    p,
                )
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.close_picker(Some(tx));
                    s.execute_command("workbench.command_palette", Some(tx));
                }),
            );
        }
        TopMenuKind::View => {
            if !is_lite {
                panel = panel
                    .child(
                        top_menu_item(
                            "menu-act-toggle-sidebar",
                            s.tr("切换左侧会话栏", "Toggle sidebar"),
                            Some("⌘B"),
                            p,
                        )
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.close_picker(Some(tx));
                            s.execute_command("view.toggle_left_rail", Some(tx));
                        }),
                    )
                    .child(
                        top_menu_item(
                            "menu-act-toggle-drawer",
                            s.tr("切换右侧工作抽屉", "Toggle side drawer"),
                            Some("⌘J"),
                            p,
                        )
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.close_picker(Some(tx));
                            s.execute_command("view.toggle_drawer", Some(tx));
                        }),
                    )
                    .child(
                        top_menu_item(
                            "menu-act-toggle-float",
                            s.tr("切换右上角悬浮任务窗", "Toggle floating task panel"),
                            None,
                            p,
                        )
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                            s.close_picker(Some(tx));
                            s.toggle_corner_task_dock();
                        }),
                    )
                    .child(top_menu_sep(p));
            }
            panel = panel.child(
                top_menu_item(
                    "menu-act-toggle-theme",
                    s.tr("切换深色 / 浅色主题", "Toggle dark / light theme"),
                    Some("⌘T"),
                    p,
                )
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.close_picker(Some(tx));
                    s.execute_command("view.toggle_theme", Some(tx));
                }),
            );
        }
        TopMenuKind::Help => {
            panel = panel.child(
                top_menu_item(
                    "menu-act-shortcuts",
                    s.tr("快捷键速查", "Keyboard shortcuts"),
                    Some("F1"),
                    p,
                )
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.close_picker(Some(tx));
                    s.dialog = Some(conversation::Dialog::Help);
                }),
            );
            if !is_lite {
                panel = panel.child(
                    top_menu_item(
                        "menu-act-audit",
                        s.tr("检查审计记录", "Verify audit log"),
                        None,
                        p,
                    )
                    .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                        s.close_picker(Some(tx));
                        s.execute_command("agent.audit_verify", None);
                        s.activate_tab(DrawerTab::Review);
                    }),
                );
            }
            panel = panel.child(top_menu_sep(p)).child(
                top_menu_item(
                    "menu-act-about",
                    s.tr("关于 Harnix", "About Harnix"),
                    None,
                    p,
                )
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.close_picker(Some(tx));
                    s.status_notice = format!(
                        "Harnix v{} · {}",
                        env!("CARGO_PKG_VERSION"),
                        s.tr("跨平台无边框工作台", "Cross-platform frameless IDE")
                    );
                }),
            );
        }
    }
    Some(anchor_click_popup(
        panel,
        anchor,
        Side::Bottom,
        Align::Start,
        "menu",
        label,
    ))
}

fn composer_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let mode = s.picker_is(&PickerMenu::Mode);
    let (anchor, label, header) = if mode {
        (
            "agent-mode-toggle-btn",
            s.tr("选择执行权限", "Choose execution permissions"),
            s.tr(
                "执行权限 · 当前会话",
                "Execution permissions · This session",
            ),
        )
    } else {
        (
            "agent-role-cycle-btn",
            s.tr("选择助手角色", "Choose assistant role"),
            s.tr("助手角色", "Assistant role"),
        )
    };
    let mut panel = menu_surface("composer-picker-panel", COMPOSER_MENU_W, p)
        .max_h(360.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    panel = panel.child(menu_header(header, p));
    if mode {
        for opt in exec_mode_options(s, p) {
            let selected = s.agent_exec_mode == opt.value;
            let value = opt.value;
            panel = panel.child(
                rich_row_tagged(
                    format!("mode-opt-{value}"),
                    opt.icon,
                    opt.icon_color,
                    opt.title,
                    opt.tag,
                    opt.description,
                    selected,
                    p,
                )
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.set_exec_mode(value);
                    s.close_picker(Some(tx));
                }),
            );
        }
    } else {
        for opt in s.agent_role_options() {
            let selected = s.agent_role == opt.name;
            let pick = opt.name.clone();
            panel = panel.child(
                rich_row(
                    format!("role-opt-{}", opt.name),
                    role_icon(&opt.name),
                    opt.title,
                    opt.description,
                    selected,
                    p,
                )
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.select_agent_role(pick.clone());
                    s.close_picker(Some(tx));
                }),
            );
        }
    }
    Some(anchor_click_popup(
        panel,
        anchor,
        Side::Top,
        Align::Start,
        "menu",
        label,
    ))
}

fn kind_display_name(s: &DesktopState, kind: &str) -> String {
    s.agent_presets
        .iter()
        .find(|p| p.id == kind)
        .map(|p| p.display_name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| kind.to_string())
}

fn model_matches_query(
    s: &DesktopState,
    conn: &AgentProviderConnectionProto,
    m: &AgentAvailableModelProto,
    query: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    let kind_label = kind_display_name(s, &conn.kind).to_ascii_lowercase();
    m.id.to_ascii_lowercase().contains(query)
        || m.display_name.to_ascii_lowercase().contains(query)
        || conn.display_name.to_ascii_lowercase().contains(query)
        || conn.id.to_ascii_lowercase().contains(query)
        || conn.kind.to_ascii_lowercase().contains(query)
        || kind_label.contains(query)
}

fn connection_model_groups(
    s: &DesktopState,
    query: &str,
) -> Vec<(AgentProviderConnectionProto, Vec<AgentAvailableModelProto>)> {
    let catalog = s.catalog_models();
    let mut groups = Vec::new();
    for conn in &s.agent_connections {
        let mut seen = HashSet::new();
        let mut models = Vec::new();
        for m in &catalog {
            if m.provider != conn.id {
                continue;
            }
            if !seen.insert(m.id.clone()) {
                continue;
            }
            if model_matches_query(s, conn, m, query) {
                models.push(m.clone());
            }
        }
        if !models.is_empty() {
            groups.push((conn.clone(), models));
        }
    }
    groups
}

fn auto_matches_query(query: &str) -> bool {
    query.is_empty() || "自动".contains(query) || query.contains("自动") || "auto".contains(query)
}

fn model_group_header(conn: &AgentProviderConnectionProto, count: usize, p: &Palette) -> El {
    row()
        .w_full()
        .px(10.)
        .pt(8.)
        .pb(3.)
        .gap(6.)
        .center_y()
        .child(
            text(conn.display_name.clone())
                .font(ui_text(11.5, 600., 16.))
                .color(p.fg_secondary)
                .truncate(),
        )
        .child(
            text(format!("· {count}"))
                .font(ui_text(11., 500., 16.))
                .color(p.fg_muted),
        )
}

fn menu_search_box(s: &DesktopState, p: &Palette, placeholder: &str) -> El {
    el().w_full()
        .h(32.)
        .px(9.)
        .radius(8.)
        .fill(p.canvas)
        .border(1., p.border_subtle)
        .child(single_line_field(
            &s.model_search_input,
            ui_text(12., 400., 18.),
            "model-picker-search",
            placeholder,
            p,
            |s| &mut s.model_search_input,
        ))
}

fn model_manage_button(s: &DesktopState, p: &Palette) -> El {
    let label = if s.agent_connections.is_empty() {
        s.tr("添加供应商", "Add provider")
    } else {
        s.tr("管理供应商", "Manage providers")
    };
    el().key("model-manage-btn")
        .w_full()
        .h(34.)
        .center()
        .radius(9.)
        .fill(p.canvas)
        .border(1., p.border_subtle)
        .hover_border(p.accent)
        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
            s.blur_text_inputs(Some(tx));
            s.open_settings(SettingsSection::Models);
            if !s.has_connections() {
                s.begin_new_connection();
            }
        })
        .child(small(label, p.fg_primary))
}

/// 输入框里的模型选择菜单：按连接分组、可搜索、自动行和模型行可展开四个推理等级。
fn composer_model_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let query = s.model_search_input.text.trim().to_ascii_lowercase();
    let mut panel = menu_surface("model-picker-panel", MODEL_MENU_W, p)
        .gap(4.)
        .max_h(460.);

    let header = row()
        .w_full()
        .gap(4.)
        .center_y()
        .child(
            el().grow(1.).min_w(0.).child(
                text(s.tr("选择模型", "Select model"))
                    .font(ui_text(11.5, 500.0, 16.0))
                    .color(p.fg_muted)
                    .truncate(),
            ),
        )
        .child(
            el().key("model-picker-refresh")
                .size(24., 24.)
                .center()
                .radius(6.)
                .hover_fill(p.hover)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.request_models_refresh();
                })
                .child(glyph(&icons::REFRESH, p.fg_muted)),
        );
    panel = panel.child(header);
    panel = panel.child(el().w_full().px(2.).child(menu_search_box(
        s,
        p,
        s.tr("搜索模型、连接或类型…", "Search models or connections…"),
    )));

    let mut list = col().w_full().max_h(330.).gap(1.).scroll(ScrollSpec {
        stick_bottom: false,
    });

    let auto_active = s.is_auto_model();
    let auto_expanded = s.model_menu_effort_row.as_deref() == Some("auto");
    let show_auto = auto_matches_query(&query);
    if show_auto {
        let row_id = "auto".to_string();
        let row_id_toggle = row_id.clone();
        let expanded = auto_expanded;
        let effort_text = effort_label(&s.selected_reasoning_effort);
        let mut main = el()
            .key("model-opt-auto")
            .grow(1.)
            .min_w(0.)
            .h(38.)
            .px(8.)
            .gap(8.)
            .center_y()
            .radius(8.)
            .hover_fill(p.overlay)
            .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                s.select_active_model("auto", "auto");
                s.close_picker(Some(tx));
            })
            .child(glyph(&icons::ZAP, p.accent))
            .child(
                col().grow(1.).min_w(0.).gap(0.).child(
                    text(s.tr("自动选型", "Auto"))
                        .font(ui_text(13.5, 600., 19.))
                        .color(p.fg_primary),
                ),
            );
        if auto_active {
            main = main.child(glyph(&icons::CHECK, p.fg_primary));
        }
        let arrow = el()
            .key("model-effort-toggle-auto")
            .h(30.)
            .px(7.)
            .gap(4.)
            .center_y()
            .radius(8.)
            .hover_fill(p.overlay)
            .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                if s.model_menu_effort_row.as_deref() == Some(row_id_toggle.as_str()) {
                    s.model_menu_effort_row = None;
                } else {
                    s.model_menu_effort_row = Some(row_id_toggle.clone());
                }
            })
            .child(small(effort_text, p.fg_secondary))
            .child(glyph(&icons::CHEVRON_DOWN, p.fg_muted));
        list = list.child(
            row()
                .key("model-row-auto")
                .w_full()
                .px(2.)
                .radius(8.)
                .fill(if expanded { p.overlay } else { p.panel })
                .center_y()
                .child(main)
                .child(arrow),
        );
        if expanded {
            list = list.child(effort_options_row(s, p, true, None, None));
        }
    }

    let groups = connection_model_groups(s, &query);
    for (conn, models) in &groups {
        list = list.child(model_group_header(conn, models.len(), p));
        for m in models {
            let row_id = format!("{}\0{}", conn.id, m.id);
            let expanded = s.model_menu_effort_row.as_deref() == Some(row_id.as_str());
            let selected =
                !auto_active && s.selected_connection_id == conn.id && s.selected_model == m.id;
            let conn_id = conn.id.clone();
            let model_id = m.id.clone();
            let mut main = el()
                .key(format!("model-opt-{}-{}", conn.id, m.id))
                .grow(1.)
                .min_w(0.)
                .h(38.)
                .px(8.)
                .gap(8.)
                .center_y()
                .radius(8.)
                .hover_fill(p.overlay)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.select_active_model(&conn_id, &model_id);
                    s.close_picker(Some(tx));
                })
                .child(glyph(&icons::CUBE, p.fg_secondary))
                .child(
                    col().grow(1.).min_w(0.).gap(0.).child(
                        text(m.id.clone())
                            .font(ui_text(13.5, 600., 19.))
                            .color(p.fg_primary)
                            .truncate(),
                    ),
                );
            if selected {
                main = main.child(glyph(&icons::CHECK, p.fg_primary));
            }
            let mut row_builder = row()
                .key(format!("model-row-{}-{}", conn.id, m.id))
                .w_full()
                .px(2.)
                .radius(8.)
                .fill(if expanded { p.overlay } else { p.panel })
                .center_y()
                .child(main);
            if m.supports_reasoning_effort {
                let row_id_toggle = row_id.clone();
                row_builder = row_builder.child(
                    el().key(format!("model-effort-toggle-{}-{}", conn.id, m.id))
                        .h(30.)
                        .px(7.)
                        .gap(4.)
                        .center_y()
                        .radius(8.)
                        .hover_fill(p.overlay)
                        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                            if s.model_menu_effort_row.as_deref() == Some(row_id_toggle.as_str()) {
                                s.model_menu_effort_row = None;
                            } else {
                                s.model_menu_effort_row = Some(row_id_toggle.clone());
                            }
                        })
                        .child(small(
                            effort_label(&s.selected_reasoning_effort),
                            p.fg_secondary,
                        ))
                        .child(glyph(&icons::CHEVRON_DOWN, p.fg_muted)),
                );
            } else {
                row_builder = row_builder.child(
                    el().h(30.)
                        .px(8.)
                        .center_y()
                        .child(small(s.tr("默认", "Default"), p.fg_muted)),
                );
            }
            list = list.child(row_builder);
            if expanded {
                list = list.child(effort_options_row(
                    s,
                    p,
                    false,
                    Some(conn.id.clone()),
                    Some(m.id.clone()),
                ));
            }
        }
    }

    if groups.is_empty() && !show_auto {
        list = list.child(
            el().w_full().px(10.).py(14.).child(
                hint(
                    if query.is_empty() && s.agent_connections.is_empty() {
                        s.tr("还没有配置模型供应商", "No configured providers yet")
                    } else {
                        s.tr("没有匹配的模型", "No matching models")
                    },
                    p.fg_muted,
                )
                .wrap_anywhere(),
            ),
        );
    } else if s.agent_connections.is_empty() && query.is_empty() {
        list = list.child(
            el().w_full().px(10.).py(10.).child(
                hint(
                    s.tr(
                        "添加供应商后就能在这里选择模型",
                        "Add a provider to pick models here",
                    ),
                    p.fg_muted,
                )
                .wrap_anywhere(),
            ),
        );
    }

    panel = panel.child(list);
    panel = panel.child(el().w_full().px(2.).pt(2.).child(model_manage_button(s, p)));

    Some(anchor_click_popup(
        panel,
        "agent-model-picker-btn",
        Side::Top,
        Align::Start,
        "listbox",
        s.tr("选择模型", "Select model"),
    ))
}

fn effort_options_row(
    s: &DesktopState,
    p: &Palette,
    is_auto: bool,
    conn_id: Option<String>,
    model_id: Option<String>,
) -> El {
    let levels = ["auto", "low", "medium", "high"];
    let mut col_builder = col()
        .key(if is_auto {
            "model-effort-opt-auto".to_string()
        } else {
            format!(
                "model-effort-opt-{}-{}",
                conn_id.as_deref().unwrap_or(""),
                model_id.as_deref().unwrap_or("")
            )
        })
        .w_full()
        .px(10.)
        .pb(6.)
        .gap(2.);
    for level in levels {
        let active = s.selected_reasoning_effort == level
            || (level == "auto" && s.selected_reasoning_effort.trim().is_empty());
        let conn_pick = conn_id.clone();
        let model_pick = model_id.clone();
        let mut item = row()
            .key(format!("model-effort-{level}"))
            .w_full()
            .h(30.)
            .px(9.)
            .radius(7.)
            .gap(8.)
            .center_y()
            .hover_fill(p.overlay)
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                if let (Some(c), Some(m)) = (conn_pick.as_deref(), model_pick.as_deref()) {
                    s.select_active_model(c, m);
                } else {
                    s.select_active_model("auto", "auto");
                }
                s.set_reasoning_effort(level);
                s.close_picker(Some(tx));
            })
            .child(
                text(effort_label(level))
                    .font(ui_text(12.5, if active { 600. } else { 400. }, 18.))
                    .color(if active { p.fg_primary } else { p.fg_secondary })
                    .grow(1.),
            );
        if active {
            item = item.child(glyph(&icons::CHECK, p.fg_primary));
        }
        col_builder = col_builder.child(item);
    }
    col_builder
}

fn inline_edit_model_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let ie = s.inline_edit.as_ref()?;
    let auto_active = ie.provider == "auto" || ie.model == "auto";
    let mut panel = menu_surface("inline-edit-model-picker", INLINE_MODEL_W, p)
        .max_h(320.0)
        .gap(1.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(menu_header(s.tr("改写模型", "Rewrite model"), p));

    panel = panel.child(
        rich_row(
            "inline-edit-model-opt-auto",
            &icons::ZAP,
            s.tr("自动选型", "Auto"),
            s.tr("优先快速代码模型", "Fast coding model"),
            auto_active,
            p,
        )
        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
            if let Some(ie) = s.inline_edit.as_mut() {
                ie.provider = "auto".to_string();
                ie.model = "auto".to_string();
            }
            s.close_picker(Some(tx));
        }),
    );

    for (conn, models) in connection_model_groups(s, "") {
        panel = panel.child(model_group_header(&conn, models.len(), p));
        for m in models {
            let active = !auto_active && ie.provider == conn.id && ie.model == m.id;
            let mp = conn.id.clone();
            let mid = m.id.clone();
            panel = panel.child(
                rich_row(
                    format!("inline-edit-model-opt-{}-{}", conn.id, m.id),
                    &icons::CUBE,
                    m.id.clone(),
                    conn.display_name.clone(),
                    active,
                    p,
                )
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    if let Some(ie) = s.inline_edit.as_mut() {
                        ie.provider = mp.clone();
                        ie.model = mid.clone();
                    }
                    s.close_picker(Some(tx));
                }),
            );
        }
    }

    Some(anchor_click_popup(
        panel,
        "inline-edit-model-btn",
        Side::Bottom,
        Align::Start,
        "listbox",
        s.tr("选择模型", "Select model"),
    ))
}

fn settings_role_model_picker(s: &DesktopState, p: &Palette, role_name: &str) -> Option<El> {
    if !s.settings_open || s.settings_section != SettingsSection::Models {
        return None;
    }
    if !s.agent_roles.iter().any(|r| r.name == role_name) {
        return None;
    }
    let binding = s
        .agent_role_binding_inputs
        .get(role_name)
        .map(|te| te.text.trim().to_string())
        .unwrap_or_default();
    let query = s.model_search_input.text.trim().to_ascii_lowercase();
    let mut panel = menu_surface(format!("role-picker-panel-{role_name}"), SETTINGS_ROLE_W, p)
        .max_h(400.0)
        .gap(4.)
        .child(menu_header(
            format!("{} / {}", s.tr("角色模型", "Role model"), role_name),
            p,
        ))
        .child(el().w_full().px(2.).child(menu_search_box(
            s,
            p,
            s.tr("搜索模型或连接…", "Search models or connections…"),
        )));

    let mut list = col().w_full().max_h(300.).gap(1.).scroll(ScrollSpec {
        stick_bottom: false,
    });

    let show_follow = query.is_empty()
        || "跟随".contains(&query)
        || query.contains("跟随")
        || "自动".contains(&query)
        || query.contains("自动")
        || "follow".contains(&query)
        || "auto".contains(&query);
    if show_follow {
        let rn = role_name.to_string();
        list = list.child(
            rich_row(
                "role-model-opt-follow",
                &icons::REFRESH,
                s.tr("跟随会话（自动选型）", "Follow session (auto)"),
                s.tr(
                    "由会话当前选择或任务自动选型决定",
                    "Use the session selection or task routing",
                ),
                binding.is_empty() || binding == "auto",
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.agent_role_binding_inputs
                    .insert(rn.clone(), TextEdit::new(""));
                s.close_picker(Some(tx));
            }),
        );
    }

    let groups = connection_model_groups(s, &query);
    for (conn, models) in &groups {
        list = list.child(model_group_header(conn, models.len(), p));
        for m in models {
            let spec = format!("{}::{}", conn.id, m.id);
            let selected = binding == spec;
            let rn_pick = role_name.to_string();
            let spec_pick = spec.clone();
            list = list.child(
                rich_row(
                    format!("role-model-opt-{}-{}-{}", role_name, conn.id, m.id),
                    &icons::CUBE,
                    m.id.clone(),
                    format!(
                        "{} · {}",
                        conn.display_name,
                        kind_display_name(s, &conn.kind)
                    ),
                    selected,
                    p,
                )
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.agent_role_binding_inputs
                        .insert(rn_pick.clone(), TextEdit::new(&spec_pick));
                    s.close_picker(Some(tx));
                }),
            );
        }
    }
    if groups.is_empty() && !show_follow {
        list = list.child(
            el().key("role-model-empty")
                .w_full()
                .px(10.)
                .py(14.)
                .child(hint(
                    s.tr("没有匹配的模型", "No matching models"),
                    p.fg_muted,
                )),
        );
    } else if s.agent_connections.is_empty() && query.is_empty() {
        list = list.child(
            el().key("role-model-empty")
                .w_full()
                .px(10.)
                .py(12.)
                .child(hint(
                    s.tr("还没有配置模型供应商", "No configured providers yet"),
                    p.fg_muted,
                )),
        );
    }

    panel = panel.child(list);
    panel = panel.child(el().w_full().px(2.).pt(2.).child(model_manage_button(s, p)));

    Some(anchor_click_popup(
        panel,
        &format!("role-pick-btn-{role_name}"),
        Side::Bottom,
        Align::Start,
        "listbox",
        format!("选择 {role_name} 模型"),
    ))
}

fn connection_kind_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    if !s.settings_open {
        return None;
    }
    let mut panel = menu_surface("connection-kind-picker-panel", SETTINGS_MENU_W, p)
        .max_h(320.0)
        .gap(1.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(menu_header(s.tr("选择供应商类型", "Provider type"), p));
    let current = s
        .connection_editor
        .as_ref()
        .map(|ed| ed.kind.clone())
        .unwrap_or_default();
    if s.agent_presets.is_empty() {
        panel = panel.child(el().w_full().px(10.).py(12.).child(hint(
            s.tr("尚无供应商类型模板", "No provider types available"),
            p.fg_muted,
        )));
    }
    for preset in &s.agent_presets {
        let id = preset.id.clone();
        panel = panel.child(
            rich_row(
                format!("connection-kind-opt-{}", preset.id),
                &icons::CUBE,
                if preset.display_name.is_empty() {
                    preset.id.clone()
                } else {
                    preset.display_name.clone()
                },
                if preset.default_base_url.is_empty() {
                    preset.default_model.clone()
                } else {
                    format!("{} · {}", preset.default_base_url, preset.default_model)
                },
                current == preset.id,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                if let Some(ed) = s.connection_editor.as_mut() {
                    ed.kind = id.clone();
                    ed.kind_locked = false;
                    ed.error.clear();
                    s.provider_check.reset();
                }
                s.close_picker(Some(tx));
            }),
        );
    }
    Some(anchor_click_popup(
        panel,
        "connection-kind-field",
        Side::Bottom,
        Align::Start,
        "listbox",
        s.tr("选择供应商类型", "Provider type"),
    ))
}
fn settings_exec_mode_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let mut panel = menu_surface("settings-exec-mode-picker-panel", SETTINGS_MENU_W, p)
        .max_h(340.0)
        .child(menu_header(
            s.tr("默认执行权限", "Default execution permissions"),
            p,
        ));
    for opt in exec_mode_options(s, p) {
        let selected = s.agent_exec_mode == opt.value;
        let value = opt.value;
        panel = panel.child(
            rich_row_tagged(
                format!("settings-exec-mode-opt-{value}"),
                opt.icon,
                opt.icon_color,
                opt.title,
                opt.tag,
                opt.description,
                selected,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.set_exec_mode(value);
                s.close_picker(Some(tx));
            }),
        );
    }
    Some(anchor_click_popup(
        panel,
        "settings-exec-mode-pill",
        Side::Bottom,
        Align::Start,
        "menu",
        s.tr("默认执行权限", "Default execution permissions"),
    ))
}

fn settings_default_role_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let mut panel = menu_surface("settings-role-picker-panel", SETTINGS_ROLE_W, p)
        .max_h(360.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(menu_header(
            s.tr("默认助手角色", "Default assistant role"),
            p,
        ));
    for opt in s.agent_role_options() {
        let selected = s.agent_role == opt.name;
        let pick = opt.name.clone();
        panel = panel.child(
            rich_row(
                format!("settings-role-opt-{}", opt.name),
                role_icon(&opt.name),
                opt.title,
                opt.description,
                selected,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.select_agent_role(pick.clone());
                s.close_picker(Some(tx));
            }),
        );
    }
    Some(anchor_click_popup(
        panel,
        "settings-role-pill",
        Side::Bottom,
        Align::Start,
        "menu",
        s.tr("默认助手角色", "Default assistant role"),
    ))
}

fn settings_locale_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let mut panel = menu_surface("settings-locale-picker-panel", SETTINGS_MENU_W, p)
        .max_h(220.0)
        .child(menu_header(s.tr("界面语言", "Language"), p));
    for (key, label, description, value) in [
        (
            "zh",
            "简体中文",
            s.tr(
                "界面和提示使用简体中文",
                "Use Simplified Chinese for interface and prompts",
            ),
            Locale::ZhCn,
        ),
        (
            "en",
            "English",
            s.tr(
                "界面和提示使用英文",
                "Use English for interface and prompts",
            ),
            Locale::EnUs,
        ),
    ] {
        let selected = s.locale == value;
        panel = panel.child(
            rich_row(
                format!("settings-locale-opt-{key}"),
                &icons::GLOBE,
                label,
                description,
                selected,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                if s.locale != value {
                    s.locale = value;
                    if s.mode == AppMode::LiteSingleFile {
                        s.snapshot.status_label = t(s.locale, TextKey::ModeLite).to_string();
                    }
                }
                s.close_picker(Some(tx));
            }),
        );
    }
    Some(anchor_click_popup(
        panel,
        "settings-locale-pill",
        Side::Bottom,
        Align::Start,
        "menu",
        s.tr("界面语言", "Language"),
    ))
}

fn autocomplete_popup(s: &DesktopState, p: &Palette) -> Option<El> {
    let custom_cmds = s
        .agent_status
        .as_ref()
        .map(|st| st.custom_commands.as_slice())
        .unwrap_or(&[]);
    let mut slash_sugg =
        slash_command_suggestions(&s.agent_prompt_input.text, custom_cmds, &s.mcp_servers);
    if let Some(prefix) = s.agent_prompt_input.text.trim_start().strip_prefix('/')
        && !prefix.contains(char::is_whitespace)
    {
        for cmd in s
            .plugins
            .commands
            .all()
            .into_iter()
            .filter(|c| c.full_name.starts_with(prefix))
            .take(10)
        {
            slash_sugg.push((
                format!("/{}", cmd.full_name),
                cmd.source_label.clone(),
                true,
            ));
        }
    }
    if !slash_sugg.is_empty() {
        let mut panel = menu_surface("agent-slash-suggestions", 380.0, p)
            .px(8.0)
            .py(6.0)
            .gap(2.0)
            .max_h(260.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for (cmd, desc, needs_args) in slash_sugg {
            let cmd_owned = cmd.clone();
            panel = panel.child(
                row()
                    .key(format!("slash-opt-{cmd}"))
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(6.0)
                    .center_y()
                    .radius(8.0)
                    .fill(p.panel)
                    .hover_fill(p.overlay)
                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                        if s.plugins
                            .commands
                            .get(cmd_owned.trim_start_matches('/'))
                            .is_some()
                        {
                            s.fill_plugin_command(cmd_owned.trim_start_matches('/'));
                        } else if needs_args {
                            s.agent_prompt_input = TextEdit::new(format!("{cmd_owned} "));
                            s.agent_prompt_input.focused = true;
                        } else {
                            s.agent_prompt_input = TextEdit::new("");
                            s.try_handle_slash_command(&cmd_owned);
                        }
                    })
                    .child(
                        text(cmd.clone())
                            .font(ui_text(11., 500., 16.).mono())
                            .color(p.accent)
                            .shrink(),
                    )
                    .child(
                        text(desc)
                            .font(ui_text(11., 400., 16.))
                            .color(p.fg_secondary)
                            .grow(1.0)
                            .truncate(),
                    ),
            );
        }
        return Some(panel.anchored_fit("agent-prompt-box", Side::Top, Align::Start, GAP));
    }

    let at_sugg = at_mention_suggestions(
        &s.agent_prompt_input.text,
        s.workspace_tree.as_ref(),
        &s.mcp_servers,
    );
    if at_sugg.is_empty() {
        return None;
    }
    let mut panel = menu_surface("agent-at-suggestions", 380.0, p)
        .px(8.0)
        .py(6.0)
        .gap(2.0)
        .max_h(260.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (prefix, rel_path) in at_sugg {
        let pfx = prefix.clone();
        let target = rel_path.clone();
        panel = panel.child(
            row()
                .key(format!("at-opt-{rel_path}"))
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(6.0)
                .center_y()
                .radius(8.0)
                .fill(p.panel)
                .hover_fill(p.overlay)
                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                    let cur = s.agent_prompt_input.text.clone();
                    let needle = format!("@{pfx}");
                    if let Some(pos) = cur.rfind(&needle) {
                        let mut next = String::with_capacity(cur.len() + target.len() + 2);
                        next.push_str(&cur[..pos]);
                        next.push('@');
                        next.push_str(&target);
                        next.push(' ');
                        next.push_str(&cur[pos + needle.len()..]);
                        s.agent_prompt_input = TextEdit::new(&next);
                        s.agent_prompt_input.focused = true;
                    }
                })
                .child(
                    text(format!("@{rel_path}"))
                        .font(ui_text(11., 400., 16.).mono())
                        .color(p.accent)
                        .truncate(),
                ),
        );
    }
    Some(panel.anchored_fit("agent-prompt-box", Side::Top, Align::Start, GAP))
}
