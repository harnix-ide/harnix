//! 设置弹窗里的“模型”页：供应商连接、角色分工与数据发送策略。

use super::*;

pub(super) fn view(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let mut page = col().key("settings-model-page").w_full().min_w(0.).gap(14.);

    let visible_notices: Vec<String> = s
        .agent_config_notices
        .iter()
        .filter(|n| !s.dismissed_config_notices.contains(*n))
        .cloned()
        .collect();
    let visible_warnings: Vec<String> = s
        .agent_config_warnings
        .iter()
        .filter(|w| !s.dismissed_config_warnings.contains(*w))
        .cloned()
        .collect();
    if !visible_notices.is_empty()
        || !visible_warnings.is_empty()
        || !s.agent_config_errors.is_empty()
        || !s.agent_config_error.is_empty()
    {
        let mut notices = col()
            .key("connection-notices")
            .w_full()
            .gap(6.)
            .px(12.)
            .py(10.)
            .radius(12.)
            .fill(p.elevated)
            .border(1., p.border_subtle);
        for warning in visible_warnings {
            let w_copy = warning.clone();
            notices = notices.child(
                row()
                    .w_full()
                    .gap(8.)
                    .center_y()
                    .child(
                        text(warning)
                            .font(style_xs)
                            .color(p.fg_secondary)
                            .grow(1.)
                            .wrap_anywhere(),
                    )
                    .child(
                        el().key("connection-warning-dismiss")
                            .h(24.)
                            .w(24.)
                            .center()
                            .radius(6.)
                            .hover_fill(p.hover)
                            .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                s.dismissed_config_warnings.insert(w_copy.clone());
                            })
                            .child(glyph(&icons::CLOSE, p.fg_muted)),
                    ),
            );
        }
        for notice in visible_notices {
            let n_copy = notice.clone();
            notices = notices.child(
                row()
                    .w_full()
                    .gap(8.)
                    .center_y()
                    .child(
                        text(notice)
                            .font(style_xs)
                            .color(p.fg_secondary)
                            .grow(1.)
                            .wrap_anywhere(),
                    )
                    .child(
                        el().key("connection-notice-add-btn")
                            .h(26.)
                            .px(9.)
                            .center_y()
                            .radius(999.)
                            .fill(p.canvas)
                            .border(1., p.border_subtle)
                            .hover_border(p.accent)
                            .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                s.begin_new_connection();
                            })
                            .child(small("添加供应商", p.fg_primary)),
                    )
                    .child(
                        el().h(24.)
                            .w(24.)
                            .center()
                            .radius(6.)
                            .hover_fill(p.hover)
                            .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                s.dismissed_config_notices.insert(n_copy.clone());
                            })
                            .child(glyph(&icons::CLOSE, p.fg_muted)),
                    ),
            );
        }
        for (index, error) in s.agent_config_errors.iter().enumerate() {
            notices = notices.child(
                row()
                    .key(format!("connection-config-error-{index}"))
                    .w_full()
                    .gap(8.)
                    .center_y()
                    .child(glyph(&icons::ALERT, p.danger))
                    .child(
                        text(error.clone())
                            .font(style_xs)
                            .color(p.danger)
                            .grow(1.)
                            .wrap_anywhere(),
                    ),
            );
        }
        if !s.agent_config_error.is_empty() {
            notices = notices.child(
                text(s.agent_config_error.clone())
                    .key("connection-config-error")
                    .w_full()
                    .font(style_xs)
                    .color(p.danger)
                    .wrap_anywhere(),
            );
        }
        page = page.child(notices);
    }

    // 供应商区：标题行 + 连接列表 + 行内编辑表单。
    let provider_head = row()
        .w_full()
        .gap(8.)
        .center_y()
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(
                    text("模型供应商")
                        .font(ui_text(13.5, 600., 19.))
                        .color(p.fg_primary),
                )
                .child(
                    text(format!("已配置 {} 个连接", s.agent_connections.len()))
                        .font(style_xs)
                        .color(p.fg_muted),
                ),
        )
        .child(
            el().key("model-refresh-btn")
                .h(28.)
                .px(11.)
                .center_y()
                .radius(999.)
                .fill(p.elevated)
                .border(1., p.border_subtle)
                .hover_border(p.border_strong)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.request_models_refresh();
                })
                .child(small("刷新模型", p.fg_primary)),
        )
        .child(
            el().key("model-conn-add")
                .h(28.)
                .px(12.)
                .center_y()
                .radius(999.)
                .fill(p.blue)
                .hover_fill(c(p.tokens.colors.action.primary_hover))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.begin_new_connection();
                })
                .child(small("添加供应商", Color::WHITE)),
        );
    page = page.child(provider_head);

    let mut list = col()
        .key("model-conn-list")
        .w_full()
        .px(0.)
        .py(4.)
        .radius(12.)
        .fill(p.panel)
        .border(1., p.border_subtle);
    if s.agent_connections.is_empty() {
        list = list.child(
            el().w_full().px(16.).py(16.).child(
                text("还没有模型供应商，点击右上角「添加供应商」开始配置。")
                    .font(style_xs)
                    .color(p.fg_muted)
                    .wrap_anywhere(),
            ),
        );
    }
    for conn in &s.agent_connections {
        let id = conn.id.clone();
        let edit_id = conn.id.clone();
        let kind_label = preset_display_name(s, &conn.kind);
        let effective_url = if conn.base_url.trim().is_empty() {
            conn.default_base_url.as_str()
        } else {
            conn.base_url.as_str()
        };
        let status = if conn.has_credential {
            if conn.credential_source.starts_with("env:") {
                format!(
                    "密钥来自环境变量 {}",
                    conn.credential_source.trim_start_matches("env:")
                )
            } else {
                "已保存密钥".to_string()
            }
        } else if conn.is_local {
            "本机服务".to_string()
        } else {
            "未配置密钥".to_string()
        };
        let model_info = if !conn.fetch_error.is_empty() {
            format!("{} · 刷新失败：{}", status, conn.fetch_error)
        } else if !conn.fetched_models.is_empty() {
            format!("{} · {} 个模型", status, conn.fetched_models.len())
        } else {
            status
        };
        list = list.child(
            row()
                .key(format!("model-conn-row-{id}"))
                .w_full()
                .px(14.)
                .py(10.)
                .gap(10.)
                .center_y()
                .child(
                    el().size(30., 30.)
                        .center()
                        .radius(8.)
                        .fill(p.elevated)
                        .shrink()
                        .child(glyph(kind_icon(&conn.kind), p.fg_secondary)),
                )
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .gap(1.)
                        .child(
                            text(format!("{} · {}", conn.display_name, kind_label))
                                .font(style_sm_med)
                                .color(p.fg_primary)
                                .truncate(),
                        )
                        .child(
                            text(effective_url.to_string())
                                .font(style_xs)
                                .color(p.fg_secondary)
                                .truncate(),
                        )
                        .child(
                            text(model_info)
                                .font(style_xs)
                                .color(if conn.has_credential || conn.is_local {
                                    p.safe
                                } else {
                                    p.fg_muted
                                })
                                .truncate(),
                        ),
                )
                .child(
                    el().key(format!("model-conn-edit-{id}"))
                        .h(28.)
                        .px(11.)
                        .center_y()
                        .radius(999.)
                        .fill(p.elevated)
                        .border(1., p.border_subtle)
                        .hover_border(p.accent)
                        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.blur_text_inputs(Some(tx));
                            s.begin_edit_connection(&edit_id);
                        })
                        .child(small("编辑", p.fg_primary)),
                ),
        );
        list = list.child(el().w_full().h(1.).fill(p.border_subtle));
    }
    page = page.child(list);

    if s.connection_editor.is_some() {
        page = page.child(editor_panel(s, p, style_xs, style_sm, style_sm_med));
    }

    page = page
        .child(settings_group_title("角色分工与模型配置", p))
        .child(roles_panel(s, p, style_xs, style_sm_med));
    page
}

fn preset_display_name(s: &DesktopState, kind: &str) -> String {
    s.agent_presets
        .iter()
        .find(|p| p.id == kind)
        .map(|p| p.display_name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| kind.to_string())
}

fn kind_icon(kind: &str) -> &'static rune::Icon {
    match kind {
        "anthropic" => &icons::CUBE,
        "ollama" => &icons::SERVER,
        "custom" => &icons::TERMINAL,
        _ => &icons::ZAP,
    }
}

/// 与后端 `normalize_base_url` 保持一致：协议和域名小写，路径大小写保留，去掉末尾 `/`。
pub(super) fn normalized_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lowered = match trimmed.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = match rest.find('/') {
                Some(idx) => (&rest[..idx], &rest[idx..]),
                None => (rest, ""),
            };
            format!(
                "{}://{}{}",
                scheme.to_ascii_lowercase(),
                authority.to_ascii_lowercase(),
                path
            )
        }
        None => trimmed.to_string(),
    };
    lowered.trim_end_matches('/').to_string()
}

fn editor_panel(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    style_sm_med: TextStyle,
) -> El {
    let Some(ed) = s.connection_editor.as_ref() else {
        return col();
    };
    let editing = ed
        .connection_id
        .as_deref()
        .and_then(|id| s.connection_by_id(id));
    let preset = s.agent_presets.iter().find(|pr| pr.id == ed.kind);
    let default_url = preset
        .map(|pr| pr.default_base_url.clone())
        .unwrap_or_default();
    let effective_new = if ed.base_url.text.trim().is_empty() {
        default_url.as_str()
    } else {
        ed.base_url.text.trim()
    };
    let effective_old = editing.map(|c| {
        if c.base_url.trim().is_empty() {
            c.default_base_url.as_str()
        } else {
            c.base_url.as_str()
        }
    });
    let address_changed = editing.is_some()
        && effective_old
            .map(|old| normalized_url(old) != normalized_url(effective_new))
            .unwrap_or(false);
    let had_saved_key =
        editing.is_some_and(|c| c.has_credential && c.credential_source == "credentials");
    let key_placeholder = if editing.is_none() {
        "填写 API Key（可留空稍后配置）"
    } else if had_saved_key && address_changed {
        "地址已变更，请重新输入 API Key 或清除旧密钥"
    } else if had_saved_key {
        "留空保留现有密钥"
    } else {
        "未配置密钥，可填写 API Key"
    };
    let url_placeholder = if default_url.is_empty() {
        "https://your-endpoint.example/v1"
    } else {
        default_url.as_str()
    };
    let kind_label = preset_display_name(s, &ed.kind);
    let blocked = !s.agent_config_error.is_empty();
    let has_credential = editing.is_some_and(|c| c.has_credential);
    let editing_id = ed.connection_id.clone();
    let clear_confirm = ed.clear_key_confirm;
    let delete_confirm = ed.delete_confirm;

    let mut panel = col()
        .key("connection-editor")
        .w_full()
        .px(14.)
        .py(12.)
        .gap(10.)
        .radius(12.)
        .fill(p.panel)
        .border(1., p.border_strong);

    panel = panel.child(
        row().w_full().center_y().gap(8.).child(
            text(if editing_id.is_some() {
                "编辑供应商连接"
            } else {
                "添加供应商连接"
            })
            .font(style_sm_med)
            .color(p.fg_primary)
            .grow(1.),
        ),
    );

    let kind_field = el()
        .key("connection-kind-field")
        .w_full()
        .h(32.)
        .px(10.)
        .radius(8.)
        .fill(p.canvas)
        .border(1., p.border_subtle)
        .disabled(ed.kind_locked)
        .on_press(|s: &mut DesktopState, tx: &mut Tx| {
            s.toggle_picker(PickerMenu::ConnectionKind, tx);
        })
        .child(
            row()
                .w_full()
                .h_full()
                .center_y()
                .gap(6.)
                .child(
                    text(kind_label)
                        .font(style_sm)
                        .color(if ed.kind_locked {
                            p.fg_secondary
                        } else {
                            p.fg_primary
                        })
                        .grow(1.),
                )
                .child(if ed.kind_locked {
                    el()
                } else {
                    glyph(&icons::CHEVRON_DOWN, p.fg_muted)
                }),
        );
    panel = panel.child(field_block("供应商类型", kind_field, style_xs, p));

    let name_field = text_box(
        &ed.name,
        "connection-name-input",
        "例如：DeepSeek 主力",
        style_sm,
        p,
        |s| &mut s.connection_editor.as_mut().unwrap().name,
    );
    panel = panel.child(field_block("显示名称", name_field, style_xs, p));

    let url_field = text_box(
        &ed.base_url,
        "connection-url-input",
        url_placeholder,
        style_sm,
        p,
        |s| &mut s.connection_editor.as_mut().unwrap().base_url,
    );
    panel = panel.child(field_block(
        if ed.kind == "custom" {
            "接口地址（自定义类型必填）"
        } else {
            "接口地址（留空使用默认地址）"
        },
        url_field,
        style_xs,
        p,
    ));

    let key_field = el()
        .key("connection-key-box")
        .w_full()
        .h(32.)
        .px(10.)
        .radius(8.)
        .fill(p.canvas)
        .border(1., p.border_subtle)
        .child(single_line_field(
            &ed.api_key,
            style_sm,
            "connection-key-input",
            key_placeholder,
            p,
            |s| &mut s.connection_editor.as_mut().unwrap().api_key,
        ));
    let mut key_area = col().w_full().gap(5.).child(key_field);
    if had_saved_key && address_changed {
        key_area = key_area.child(
            text("地址已变更，请重新输入 API Key 或清除旧密钥")
                .font(style_xs)
                .color(p.advisor),
        );
    } else if had_saved_key {
        key_area = key_area.child(
            text("已保存密钥，留空保留现有密钥")
                .font(style_xs)
                .color(p.fg_muted),
        );
    }
    panel = panel.child(field_block("API Key", key_area, style_xs, p));

    if let Some(err) = (!ed.error.is_empty()).then_some(ed.error.clone()) {
        panel = panel.child(
            text(err)
                .key("connection-editor-error")
                .font(style_xs)
                .color(p.danger)
                .wrap_anywhere(),
        );
    }

    let mut actions = row()
        .w_full()
        .gap(8.)
        .center_y()
        .flex_wrap()
        .child(
            el().key("connection-save-btn")
                .h(30.)
                .px(13.)
                .center_y()
                .radius(8.)
                .fill(p.blue)
                .disabled(blocked)
                .opacity(if blocked { 0.45 } else { 1. })
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.save_connection_from_editor();
                })
                .child(small("保存", Color::WHITE)),
        )
        .child(
            el().key("connection-cancel-btn")
                .h(30.)
                .px(12.)
                .center_y()
                .radius(8.)
                .fill(p.elevated)
                .border(1., p.border_subtle)
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.provider_check.reset();
                    s.connection_editor = None;
                })
                .child(small("取消", p.fg_primary)),
        );
    if let Some(id) = editing_id.clone() {
        if has_credential {
            let id_clear = id.clone();
            actions = actions.child(
                el().key("connection-clear-key-btn")
                    .h(30.)
                    .px(12.)
                    .center_y()
                    .radius(8.)
                    .fill(p.canvas)
                    .border(1., p.danger.alpha(0.5))
                    .disabled(blocked)
                    .opacity(if blocked { 0.45 } else { 1. })
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                        if blocked {
                            return;
                        }
                        let confirm = s
                            .connection_editor
                            .as_ref()
                            .is_some_and(|ed| ed.clear_key_confirm);
                        if !confirm {
                            if let Some(ed) = s.connection_editor.as_mut() {
                                ed.clear_key_confirm = true;
                                ed.delete_confirm = false;
                            }
                        } else {
                            s.blur_text_inputs(Some(tx));
                            s.clear_connection_key(&id_clear);
                        }
                    })
                    .child(small(
                        if clear_confirm {
                            "确认清除密钥"
                        } else {
                            "清除密钥"
                        },
                        p.danger,
                    )),
            );
        }
        let id_del = id;
        actions = actions.child(
            el().key("connection-delete-btn")
                .h(30.)
                .px(12.)
                .center_y()
                .radius(8.)
                .fill(p.canvas)
                .border(1., p.danger.alpha(0.5))
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    let confirm = s
                        .connection_editor
                        .as_ref()
                        .is_some_and(|ed| ed.delete_confirm);
                    if !confirm {
                        if let Some(ed) = s.connection_editor.as_mut() {
                            ed.delete_confirm = true;
                            ed.clear_key_confirm = false;
                        }
                    } else {
                        s.blur_text_inputs(Some(tx));
                        s.delete_connection(&id_del);
                    }
                })
                .child(small(
                    if delete_confirm {
                        "确认删除"
                    } else {
                        "删除"
                    },
                    p.danger,
                )),
        );
    }
    panel = panel.child(actions);
    panel = panel.child(provider_check::view(s, p, style_xs, style_sm_med));
    panel
}

fn field_block(label: &str, field: El, style_xs: TextStyle, p: &Palette) -> El {
    col()
        .w_full()
        .gap(4.)
        .child(text(label.to_string()).font(style_xs).color(p.fg_secondary))
        .child(field)
}

fn text_box(
    te: &TextEdit,
    key: &'static str,
    placeholder: &str,
    style: TextStyle,
    p: &Palette,
    pick: fn(&mut DesktopState) -> &mut TextEdit,
) -> El {
    el().key(format!("{key}-box"))
        .w_full()
        .h(32.)
        .px(10.)
        .radius(8.)
        .fill(p.canvas)
        .border(1., p.border_subtle)
        .child(single_line_field(
            te,
            style,
            key,
            placeholder,
            p,
            move |s: &mut DesktopState| {
                s.provider_check.reset();
                pick(s)
            },
        ))
}
fn roles_panel(s: &DesktopState, p: &Palette, style_xs: TextStyle, style_sm_med: TextStyle) -> El {
    let blocked = !s.agent_config_error.is_empty();
    let mut role_card = col()
        .key("settings-role-routing-card")
        .w_full()
        .px(0.)
        .py(4.)
        .radius(12.)
        .fill(p.panel)
        .border(1., p.border_subtle);

    if s.agent_roles.is_empty() {
        role_card = role_card.child(
            el().w_full().px(16.).py(14.).child(
                text(
                    "连接服务后将显示各角色的模型分工，可在项目的 .harnix/agents/ 目录自定义角色。",
                )
                .font(style_xs)
                .color(p.fg_muted)
                .wrap_anywhere(),
            ),
        );
    } else {
        for role in &s.agent_roles {
            let r_name = role.name.clone();
            let r_pick = r_name.clone();
            let r_toggle = r_name.clone();
            let r_fb = r_name.clone();
            let bind_te = s
                .agent_role_binding_inputs
                .get(&r_name)
                .unwrap_or(&s.agent_role_empty_input);
            let fb_te = s
                .agent_role_fallback_inputs
                .get(&r_name)
                .unwrap_or(&s.agent_role_empty_input);
            let binding = bind_te.text.trim();
            let binding_missing = !binding.is_empty()
                && binding != "auto"
                && binding
                    .split_once("::")
                    .is_some_and(|(conn_id, _)| s.connection_by_id(conn_id).is_none());
            let source_tag = if role.source == "builtin" {
                "内建角色".to_string()
            } else {
                format!("模板: {}", role.source)
            };
            let source_layer_label = match role.source_layer.as_str() {
                "auto" | "global_default" => "自动选型",
                s if s.starts_with("role_config") => "自定义配置",
                s if s.starts_with("role_template") => "角色模板",
                other => other,
            };
            let fallback_open = s.expanded_role_fallbacks.contains(&r_name);
            let mut role_block =
                col()
                    .key(format!("role-route-row-{r_name}"))
                    .w_full()
                    .px(16.)
                    .py(14.)
                    .gap(8.)
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .center_y()
                            .gap(8.)
                            .child(
                                col()
                                    .grow(1.)
                                    .min_w(0.)
                                    .gap(2.)
                                    .child(
                                        text(format!("{}  [{}]", role.title, source_tag))
                                            .font(style_sm_med)
                                            .color(p.fg_primary),
                                    )
                                    .child(
                                        text(role.description.clone())
                                            .font(style_xs)
                                            .color(p.fg_muted),
                                    ),
                            )
                            .child(
                                el().px(10.)
                                    .py(4.)
                                    .radius(999.)
                                    .fill(p.elevated)
                                    .border(1., p.border_subtle)
                                    .child(
                                        text(format!(
                                            "{}/{} · {}",
                                            role.effective_provider,
                                            role.effective_model,
                                            source_layer_label
                                        ))
                                        .font(style_xs)
                                        .color(p.accent),
                                    ),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .gap(8.)
                            .center_y()
                            .child(
                                el().key(format!("role-pick-btn-{r_name}"))
                                    .h(30.)
                                    .px(11.)
                                    .gap(6.)
                                    .center_y()
                                    .center()
                                    .radius(999.)
                                    .fill(p.elevated)
                                    .border(1., p.border_subtle)
                                    .hover_border(p.accent)
                                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                                        s.toggle_picker(
                                            PickerMenu::SettingsRoleModel(r_pick.clone()),
                                            tx,
                                        );
                                    })
                                    .child(
                                        row()
                                            .gap(6.)
                                            .center_y()
                                            .child(
                                                text(if binding_missing {
                                                    "原模型不可用"
                                                } else {
                                                    "选择模型"
                                                })
                                                .font(ui_text(12.5, 500., 18.))
                                                .color(if binding_missing {
                                                    p.advisor
                                                } else {
                                                    p.fg_primary
                                                }),
                                            )
                                            .child(glyph(&icons::CHEVRON_DOWN, p.fg_muted)),
                                    ),
                            )
                            .child(
                                el().key(format!("role-fallback-toggle-{r_name}"))
                                    .h(30.)
                                    .px(10.)
                                    .center_y()
                                    .radius(8.)
                                    .fill(p.elevated)
                                    .border(1., p.border_subtle)
                                    .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                                        if !s.expanded_role_fallbacks.insert(r_toggle.clone()) {
                                            s.expanded_role_fallbacks.remove(&r_toggle);
                                        }
                                    })
                                    .child(small(
                                        if fallback_open {
                                            "收起高级"
                                        } else {
                                            "高级"
                                        },
                                        p.fg_secondary,
                                    )),
                            ),
                    );
            if binding_missing {
                role_block = role_block.child(
                    text("原模型不可用：绑定的供应商连接已删除，保存时会清掉这个绑定。")
                        .w_full()
                        .font(style_xs)
                        .color(p.advisor)
                        .wrap_anywhere(),
                );
            }
            if fallback_open {
                role_block = role_block.child(
                    row()
                        .w_full()
                        .gap(8.)
                        .center_y()
                        .child(
                            text("备用模型")
                                .font(style_xs)
                                .color(p.fg_secondary)
                                .shrink(),
                        )
                        .child(
                            el().key(format!("role-fb-box-{r_name}"))
                                .grow(1.)
                                .h(30.)
                                .px(9.)
                                .radius(8.)
                                .fill(p.canvas)
                                .border(1., p.border_subtle)
                                .child(single_line_field(
                                    fb_te,
                                    style_xs,
                                    format!("role-fb-input-{r_name}"),
                                    "备用模型列表（逗号分隔，如 conn::model）",
                                    p,
                                    move |s: &mut DesktopState| {
                                        s.agent_role_fallback_inputs
                                            .entry(r_fb.clone())
                                            .or_insert_with(|| TextEdit::new(""))
                                    },
                                )),
                        ),
                );
            }
            if !role.warnings.is_empty() {
                role_block = role_block.child(
                    text(role.warnings.join("；"))
                        .key(format!("role-warning-{r_name}"))
                        .w_full()
                        .font(style_xs)
                        .color(p.advisor)
                        .wrap_anywhere(),
                );
            }
            role_block = role_block.child(el().w_full().h(1.).fill(p.border_subtle));
            role_card = role_card.child(role_block);
        }
    }

    // 行为开关
    role_card = role_card
        .child(setting_row(
            "mod-same-model-warn",
            "隐藏审查与实现同模型提醒",
            "开启后不再提示审查角色与实现角色使用了同一模型",
            setting_toggle(
                "settings-ignore-same-model-warn",
                s.agent_ignore_same_model_warning,
                p,
                |s: &mut DesktopState, _tx: &mut Tx| {
                    s.agent_ignore_same_model_warning = !s.agent_ignore_same_model_warning;
                },
            ),
            false,
            p,
            style_xs,
            style_sm_med,
        ))
        .child(setting_row(
            "mod-require-verification",
            "修改代码后要求通过检查",
            "自动判断或完全放行模式下会先提醒补跑检查。仍未通过时任务标为失败，保留改动",
            setting_toggle(
                "settings-require-verification-toggle",
                s.agent_require_verification_before_finish,
                p,
                |s: &mut DesktopState, _tx: &mut Tx| {
                    s.agent_require_verification_before_finish =
                        !s.agent_require_verification_before_finish;
                },
            ),
            false,
            p,
            style_xs,
            style_sm_med,
        ))
        .child(setting_row(
            "mod-enable-project-hooks",
            "启用项目自动检查脚本",
            "关闭时不会自动运行项目目录中的检查或格式化脚本；开启后仅在安全隔离环境中运行",
            setting_toggle(
                "settings-enable-project-hooks-toggle",
                s.agent_enable_project_hooks,
                p,
                |s: &mut DesktopState, _tx: &mut Tx| {
                    s.agent_enable_project_hooks = !s.agent_enable_project_hooks;
                },
            ),
            false,
            p,
            style_xs,
            style_sm_med,
        ));

    // 单任务费用上限（美分）
    let budget_choices: &[(u32, &str)] = &[
        (0, "不限"),
        (50, "$0.5"),
        (200, "$2"),
        (500, "$5"),
        (2000, "$20"),
    ];
    let mut budget_row = row()
        .gap(2.)
        .center_y()
        .px(3.)
        .py(3.)
        .radius(999.)
        .fill(p.elevated)
        .border(1., p.border_subtle);
    for &(cents, label) in budget_choices {
        let active = s.agent_max_budget_cents == cents;
        budget_row = budget_row.child(
            el().key(format!("settings-budget-{cents}"))
                .h(26.)
                .px(9.)
                .center_y()
                .radius(999.)
                .fill(if active { p.accent_soft } else { p.elevated })
                .border(1., if active { p.accent } else { p.elevated })
                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                    s.agent_max_budget_cents = cents;
                })
                .child(text(label).font(style_xs).color(if active {
                    p.fg_primary
                } else {
                    p.fg_secondary
                })),
        );
    }

    // 结构化联网搜索供应商
    let search_choices: &[(&str, &str)] = &[
        ("auto", "自动"),
        ("tavily", "Tavily"),
        ("brave", "Brave"),
        ("exa", "Exa"),
        ("searxng", "SearXNG"),
        ("duckduckgo_html", "DDG"),
    ];
    let mut search_row = row()
        .gap(2.)
        .center_y()
        .px(3.)
        .py(3.)
        .radius(999.)
        .fill(p.elevated)
        .border(1., p.border_subtle);
    for &(sp_id, sp_label) in search_choices {
        let active = s.agent_web_search_provider == sp_id
            || (s.agent_web_search_provider.is_empty() && sp_id == "auto");
        search_row = search_row.child(
            el().key(format!("settings-web-search-{sp_id}"))
                .h(26.)
                .px(8.)
                .center_y()
                .radius(999.)
                .fill(if active { p.accent_soft } else { p.elevated })
                .border(1., if active { p.accent } else { p.elevated })
                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                    s.agent_web_search_provider = sp_id.to_string();
                })
                .child(text(sp_label).font(style_xs).color(if active {
                    p.fg_primary
                } else {
                    p.fg_secondary
                })),
        );
    }

    role_card = role_card
        .child(setting_row(
            "mod-budget-limit",
            "单任务费用预算上限",
            "达到 80% 时提醒模型收敛，达到 100% 时安全熔断并保留进度",
            budget_row,
            false,
            p,
            style_xs,
            style_sm_med,
        ))
        .child(setting_row(
            "mod-web-search-provider",
            "联网搜索数据源",
            "自动模式会按环境变量 TAVILY_API_KEY / BRAVE_API_KEY / EXA_API_KEY / HARNIX_SEARXNG_URL 择优，否则降级 DuckDuckGo",
            search_row,
            false,
            p,
            style_xs,
            style_sm_med,
        ));

    // 数据发送策略
    let egress_choices: &[(&str, &str)] = &[
        ("cloud_direct", "云端直连"),
        ("client_proxy", "经客户端代理"),
        ("local_only", "仅限本机"),
    ];
    let mut egress_row = row()
        .gap(2.)
        .center_y()
        .px(3.)
        .py(3.)
        .radius(999.)
        .fill(p.elevated)
        .border(1., p.border_subtle);
    for &(em_id, em_label) in egress_choices {
        let active = s.agent_egress_mode == em_id;
        egress_row = egress_row.child(
            el().key(format!("settings-egress-{em_id}"))
                .h(26.)
                .px(10.)
                .center_y()
                .radius(999.)
                .fill(if active { p.accent_soft } else { p.elevated })
                .border(1., if active { p.accent } else { p.elevated })
                .on_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                    s.provider_check.reset();
                    s.agent_egress_mode = em_id.to_string();
                })
                .child(text(em_label).font(style_xs).color(if active {
                    p.fg_primary
                } else {
                    p.fg_secondary
                })),
        );
    }
    role_card = role_card
        .child(setting_row(
            "mod-egress",
            "数据发送策略",
            "控制代码上下文是否直连云端模型、经由客户端代理或仅在本机处理",
            egress_row,
            true,
            p,
            style_xs,
            style_sm_med,
        ))
        .child(setting_row(
            "mod-save-roles",
            "保存角色设置",
            "保存各角色的模型分工与备用切换配置",
            el().key("model-role-save-btn")
                .px(12.)
                .py(6.)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.blue)
                .hover_fill(c(p.tokens.colors.action.primary_hover))
                .disabled(blocked)
                .opacity(if blocked { 0.45 } else { 1. })
                .on_press(|s: &mut DesktopState, tx: &mut Tx| {
                    s.blur_text_inputs(Some(tx));
                    s.save_model_roles();
                })
                .child(text("保存角色配置").font(style_xs).color(Color::WHITE)),
            true,
            p,
            style_xs,
            style_sm_med,
        ));
    role_card
}
