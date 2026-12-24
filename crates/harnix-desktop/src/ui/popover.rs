//! 根层浮层：输入框、内联改写和设置里的选择器都贴着触发按钮弹出。
//!
//! 选择菜单统一做成参考稿那种富下拉卡片：顶部小标题，每项带图标、粗体标题、
//! 一行说明和右侧选中勾。

use super::*;
use rune::{Align, Side};

const GAP: f32 = 6.0;
const QUICK_MENU_W: f32 = 248.0;
const COMPOSER_MENU_W: f32 = 380.0;
const MODEL_MENU_W: f32 = 400.0;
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
        .shadow(20.0, 48.0, Color::BLACK.alpha(0.48))
}

fn menu_header(label: impl Into<String>, p: &Palette) -> El {
    el().w_full().px(10.0).pt(5.0).pb(4.0).child(
        text(label.into())
            .font(ui_text(11.5, 500.0, 16.0))
            .color(p.fg_muted)
            .truncate(),
    )
}

fn rich_row(
    key: impl Into<String> + rune::IntoMemoKey,
    icon: &'static rune::Icon,
    title: impl Into<String>,
    description: impl Into<String>,
    selected: bool,
    p: &Palette,
) -> El {
    let description = description.into();
    let mut copy = col().grow(1.0).min_w(0.0).gap(1.0).child(
        text(title.into())
            .font(ui_text(13.5, 600.0, 19.0))
            .color(p.fg_primary)
            .truncate(),
    );
    if !description.is_empty() {
        copy = copy.child(
            text(description)
                .font(ui_text(11.5, 400.0, 17.0))
                .color(p.fg_secondary)
                .truncate(),
        );
    }
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(7.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .fill(if selected { p.overlay } else { p.panel })
        .hover_fill(p.overlay)
        .child(el().size(18.0, 18.0).center().shrink().child(glyph(
            icon,
            if selected {
                p.fg_primary
            } else {
                p.fg_secondary
            },
        )))
        .child(copy)
        .child(el().w(16.0).center().shrink().child(if selected {
            glyph(&icons::CHECK, p.fg_primary)
        } else {
            el().size(16.0, 16.0)
        }))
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

fn exec_mode_options(
    s: &DesktopState,
) -> [(
    &'static str,
    &'static rune::Icon,
    &'static str,
    &'static str,
); 3] {
    [
        (
            "plan",
            &icons::FILE_TEXT,
            s.tr("规划模式", "Plan"),
            s.tr(
                "只读调研并先输出方案，确认后再动手。",
                "Read-only research; propose a plan before editing.",
            ),
        ),
        (
            "advisor",
            &icons::SHIELD_CHECK,
            s.tr("顾问模式", "Advisor"),
            s.tr(
                "代码改动先进入待审列表，由你确认后应用。",
                "Route code edits to review before applying.",
            ),
        ),
        (
            "execute",
            &icons::ZAP,
            s.tr("执行模式", "Execute"),
            s.tr(
                "常规改动自动备份后直接应用。",
                "Apply routine edits directly with backups.",
            ),
        ),
    ]
}

fn provider_line(provider: &str, provider_name: &str) -> String {
    if provider_name.is_empty() {
        provider.to_string()
    } else {
        format!("{provider_name} · {provider}")
    }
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
        && s.files.pending.is_none()
}

fn inline_edit_visible(s: &DesktopState, p: &Palette) -> bool {
    if !s.editor_visible()
        || s.command_palette_open
        || s.launcher_open
        || s.global_search_open
        || s.dialog.is_some()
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
            | PickerMenu::SettingsReasoningEffort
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
        PickerMenu::QuickActions => {
            if composer_visible(s, p)
                && let Some(popup) = composer_quick_actions(s, p)
            {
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
        PickerMenu::SettingsReasoningEffort => {
            if s.settings_open
                && s.settings_section == SettingsSection::Models
                && let Some(popup) = settings_reasoning_effort_picker(s, p)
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
    panel = panel
        .child(
            compact_row(
                "quick-action-mentions",
                &icons::AT,
                s.tr("引用文件", "Mentions"),
                Some("@"),
                p,
            )
            .disabled(!can_edit_prompt)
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

fn composer_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let mode = s.picker_is(&PickerMenu::Mode);
    let (anchor, label, header) = if mode {
        (
            "agent-mode-toggle-btn",
            s.tr("选择协作模式", "Choose collaboration mode"),
            s.tr("协作模式", "Collaboration mode"),
        )
    } else {
        (
            "agent-role-cycle-btn",
            s.tr("选择助手角色", "Choose assistant role"),
            s.tr("助手角色", "Assistant role"),
        )
    };
    let mut panel = menu_surface("composer-picker-panel", COMPOSER_MENU_W, p)
        .max_h(340.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    panel = panel.child(menu_header(header, p));
    if mode {
        for (value, icon, title, description) in exec_mode_options(s) {
            let selected = s.agent_exec_mode == value;
            panel = panel.child(
                rich_row(
                    format!("mode-opt-{value}"),
                    icon,
                    title,
                    description,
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
                    s.agent_role = pick.clone();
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

fn composer_model_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let query = s.model_search_input.text.trim().to_ascii_lowercase();
    let mut panel = menu_surface("model-picker-panel", MODEL_MENU_W, p)
        .gap(4.0)
        .max_h(420.0);

    panel = panel.child(menu_header(s.tr("选择模型", "Select model"), p));

    let toolbar = row()
        .w_full()
        .px(2.0)
        .gap(6.0)
        .center_y()
        .child(
            el().grow(1.)
                .min_w(0.)
                .h(30.)
                .px(9.)
                .radius(8.)
                .fill(p.canvas)
                .border(1., p.border_subtle)
                .child(single_line_field(
                    &s.model_search_input,
                    ui_text(12., 400., 18.),
                    "model-picker-search",
                    s.tr("筛选供应商或模型…", "Filter provider or model…"),
                    p,
                    |s| &mut s.model_search_input,
                )),
        )
        .child(
            el().key("model-picker-refresh-btn")
                .h(30.)
                .px(10.)
                .center()
                .radius(8.)
                .fill(p.canvas)
                .border(1., p.border_subtle)
                .hover_border(p.accent)
                .on_press(|s: &mut DesktopState| s.trigger_agent_models_refresh())
                .child(small(s.tr("刷新", "Refresh"), p.fg_primary)),
        )
        .child(
            el().key("agent-open-model-settings-btn")
                .h(30.)
                .px(10.)
                .center()
                .radius(8.)
                .fill(p.canvas)
                .border(1., p.border_subtle)
                .hover_border(p.accent)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.open_settings(SettingsSection::Providers);
                })
                .child(small(s.tr("管理供应商", "Providers"), p.fg_secondary)),
        );
    panel = panel.child(toolbar);

    let mut list = col()
        .w_full()
        .max_h(280.)
        .min_h(0.)
        .shrink()
        .gap(2.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    let auto_active = s.is_auto_model();
    let auto_sub = if s.agent_auto_resolved_label.is_empty() {
        s.tr(
            "按任务自动从已配置供应商中择优",
            "Auto-pick the best configured model for each task",
        )
        .to_string()
    } else {
        format!(
            "{}: {}",
            s.tr("当前推荐", "Current pick"),
            s.agent_auto_resolved_label
        )
    };
    list = list.child(
        rich_row(
            "model-opt-auto",
            &icons::ZAP,
            s.tr("自动 (Auto)", "Auto"),
            auto_sub,
            auto_active,
            p,
        )
        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
            s.select_active_model("auto", "auto");
            s.close_picker(Some(tx));
        }),
    );

    let catalog = s.catalog_models();
    let mut shown = 0usize;
    let mut last_provider = String::new();
    for m in catalog {
        if !query.is_empty()
            && !m.id.to_ascii_lowercase().contains(&query)
            && !m.provider.to_ascii_lowercase().contains(&query)
            && !m.provider_name.to_ascii_lowercase().contains(&query)
        {
            continue;
        }
        if m.provider != last_provider {
            last_provider = m.provider.clone();
            let header_label = provider_line(&m.provider, &m.provider_name);
            list = list.child(
                el().w_full()
                    .px(10.)
                    .pt(6.)
                    .pb(2.)
                    .child(hint(header_label, p.fg_muted)),
            );
        }
        let selected = !auto_active && s.agent_provider == m.provider && s.agent_model == m.id;
        let mp = m.provider.clone();
        let mid = m.id.clone();
        let mut tags = Vec::new();
        if m.supports_vision {
            tags.push(s.tr("图片", "Vision"));
        }
        if m.supports_reasoning {
            tags.push(s.tr("推理", "Reason"));
        }
        if m.source == "live" {
            tags.push(s.tr("实时", "Live"));
        }
        let mut detail = provider_line(&m.provider, &m.provider_name);
        if !tags.is_empty() {
            detail.push_str(" · ");
            detail.push_str(&tags.join(" · "));
        }
        list = list.child(
            rich_row(
                format!("model-opt-{}-{}", m.provider, m.id),
                &icons::CUBE,
                m.id.clone(),
                detail,
                selected,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.select_active_model(&mp, &mid);
                s.close_picker(Some(tx));
            }),
        );
        shown += 1;
    }

    if shown == 0 {
        let empty_msg = if query.is_empty() {
            s.tr(
                "尚未配置可用供应商，点击右上角「管理供应商」添加 API 密钥。",
                "No configured providers yet. Click Providers above to add an API key.",
            )
        } else {
            s.tr("没有匹配的模型", "No matching models")
        };
        list = list.child(
            el().w_full()
                .px(10.)
                .py(12.)
                .child(hint(empty_msg, p.fg_muted).wrap_anywhere()),
        );
    }

    Some(anchor_click_popup(
        panel.child(list),
        "agent-model-picker-btn",
        Side::Top,
        Align::Start,
        "listbox",
        s.tr("选择模型", "Select model"),
    ))
}

fn inline_edit_model_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let ie = s.inline_edit.as_ref()?;
    let auto_active = ie.provider == "auto" || ie.model == "auto";
    let mut panel = menu_surface("inline-edit-model-picker", INLINE_MODEL_W, p)
        .max_h(300.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(menu_header(s.tr("改写模型", "Rewrite model"), p));

    panel = panel.child(
        rich_row(
            "inline-edit-model-opt-auto",
            &icons::ZAP,
            s.tr("自动 (Auto)", "Auto"),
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

    for m in s.catalog_models() {
        let active = !auto_active && ie.provider == m.provider && ie.model == m.id;
        let mp = m.provider.clone();
        let mid = m.id.clone();
        let detail = provider_line(&m.provider, &m.provider_name);
        panel = panel.child(
            rich_row(
                format!("inline-edit-model-opt-{}-{}", m.provider, m.id),
                &icons::CUBE,
                m.id.clone(),
                detail,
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
    let mut panel = menu_surface(format!("role-picker-panel-{role_name}"), SETTINGS_ROLE_W, p)
        .max_h(360.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(menu_header(
            format!("{} / {}", s.tr("角色模型", "Role model"), role_name),
            p,
        ));

    let rn = role_name.to_string();
    let default_selected = binding.is_empty();
    panel = panel.child(
        rich_row(
            format!("role-opt-default-{role_name}"),
            &icons::REFRESH,
            s.tr("跟随默认", "Follow default"),
            s.tr("使用当前默认助手模型", "Use the default assistant model"),
            default_selected,
            p,
        )
        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
            s.agent_role_binding_inputs
                .insert(rn.clone(), TextEdit::new(""));
            s.close_picker(Some(tx));
        }),
    );

    let rn = role_name.to_string();
    let auto_selected = binding == "auto";
    panel = panel.child(
        rich_row(
            format!("role-opt-auto-{role_name}"),
            &icons::ZAP,
            s.tr("自动 (Auto)", "Auto"),
            s.tr(
                "按任务自动选择已配置模型",
                "Auto-pick a configured model per task",
            ),
            auto_selected,
            p,
        )
        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
            s.agent_role_binding_inputs
                .insert(rn.clone(), TextEdit::new("auto"));
            s.close_picker(Some(tx));
        }),
    );

    for item in s.catalog_models() {
        let spec = format!("{}::{}", item.provider, item.id);
        let selected = binding == spec;
        let rn_pick = role_name.to_string();
        let detail = provider_line(&item.provider, &item.provider_name);
        panel = panel.child(
            rich_row(
                format!("role-opt-{}-{}-{}", role_name, item.provider, item.id),
                &icons::CUBE,
                item.id.clone(),
                detail,
                selected,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.agent_role_binding_inputs
                    .insert(rn_pick.clone(), TextEdit::new(&spec));
                s.close_picker(Some(tx));
            }),
        );
    }

    Some(anchor_click_popup(
        panel,
        &format!("role-pick-btn-{role_name}"),
        Side::Bottom,
        Align::Start,
        "listbox",
        format!("选择 {role_name} 模型"),
    ))
}

fn settings_exec_mode_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let mut panel = menu_surface("settings-exec-mode-picker-panel", SETTINGS_MENU_W, p)
        .max_h(260.0)
        .child(menu_header(
            s.tr("默认协作模式", "Default collaboration mode"),
            p,
        ));
    for (value, icon, title, description) in exec_mode_options(s) {
        let selected = s.agent_exec_mode == value;
        panel = panel.child(
            rich_row(
                format!("settings-exec-mode-opt-{value}"),
                icon,
                title,
                description,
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
        s.tr("默认协作模式", "Default collaboration mode"),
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
                s.agent_role = pick.clone();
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

fn settings_reasoning_effort_picker(s: &DesktopState, p: &Palette) -> Option<El> {
    let mut panel = menu_surface("settings-reasoning-effort-picker-panel", SETTINGS_MENU_W, p)
        .max_h(340.0)
        .child(menu_header(s.tr("思考深度", "Reasoning effort"), p));
    for (value, icon, title, description) in [
        (
            "auto",
            &icons::REFRESH,
            s.tr("默认", "Auto"),
            s.tr("跟随模型自身设置", "Follow the model's default"),
        ),
        (
            "low",
            &icons::PLAY,
            s.tr("轻量", "Low"),
            s.tr(
                "更快响应，适合简单任务",
                "Faster responses for simple tasks",
            ),
        ),
        (
            "medium",
            &icons::ZAP,
            s.tr("均衡", "Medium"),
            s.tr("在速度和思考深度之间平衡", "Balanced speed and depth"),
        ),
        (
            "high",
            &icons::SHIELD_CHECK,
            s.tr("深度", "High"),
            s.tr(
                "更深推理，适合复杂排查",
                "Deeper reasoning for complex debugging",
            ),
        ),
    ] {
        let selected = s.agent_reasoning_effort == value
            || (value == "auto" && s.agent_reasoning_effort.is_empty());
        panel = panel.child(
            rich_row(
                format!("settings-reasoning-effort-opt-{value}"),
                icon,
                title,
                description,
                selected,
                p,
            )
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.set_reasoning_effort(value);
                s.close_picker(Some(tx));
            }),
        );
    }
    Some(anchor_click_popup(
        panel,
        "settings-reasoning-effort-btn",
        Side::Bottom,
        Align::Start,
        "menu",
        s.tr("思考深度", "Reasoning effort"),
    ))
}

/// 输入框的 `/` 命令和 `@` 文件联想：非模态上拉列表，不挡住输入框，也不改变输入框高度。
fn autocomplete_popup(s: &DesktopState, p: &Palette) -> Option<El> {
    let custom_cmds = s
        .agent_status
        .as_ref()
        .map(|st| st.custom_commands.as_slice())
        .unwrap_or(&[]);
    let slash_sugg =
        slash_command_suggestions(&s.agent_prompt_input.text, custom_cmds, &s.mcp_servers);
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
                        if needs_args {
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
