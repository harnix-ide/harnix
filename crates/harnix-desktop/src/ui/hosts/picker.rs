use super::*;

fn button(p: &Palette, key: impl Into<String>, label: &str) -> El {
    el().key(key.into())
        .label(label.to_owned())
        .h(32.)
        .px(12.)
        .center()
        .radius(9.)
        .hover_fill(p.hover)
        .press_fill(p.press)
        .child(small(label, p.fg_primary))
}

fn field(
    p: &Palette,
    key: &str,
    label: &str,
    value: &TextEdit,
    edit: impl Fn(&mut DesktopState) -> &mut TextEdit + 'static,
) -> El {
    el().w_full()
        .h(34.)
        .px(10.)
        .radius(10.)
        .fill(p.canvas)
        .border(1., p.border_subtle)
        .child(single_line_field(
            value,
            ui_text(12., 400., 18.),
            key,
            label,
            p,
            edit,
        ))
}

fn form(s: &DesktopState, p: &Palette) -> El {
    let mut fields = col()
        .key("ssh-fields")
        .w_full()
        .min_h(0.)
        .max_h(460.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .shrink()
        .gap(6.);
    for (i, (key, label)) in [
        ("ssh-alias", s.tr("主机别名", "Alias")),
        (
            "ssh-address",
            s.tr("主机名、IP 或 SSH 配置别名", "Hostname, IP or SSH alias"),
        ),
        ("ssh-user", s.tr("用户名", "User")),
        ("ssh-port", s.tr("端口", "Port")),
        ("ssh-jump", s.tr("跳板机（可选）", "ProxyJump (optional)")),
        ("ssh-workspace", s.tr("远端工作区路径", "Remote workspace")),
        (
            "ssh-config",
            s.tr("SSH 配置文件路径（可选）", "SSH config file (optional)"),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        fields = fields.child(
            col()
                .w_full()
                .gap(2.)
                .child(small(label, p.fg_secondary))
                .child(field(p, key, label, &s.hosts.fields[i], move |s| {
                    &mut s.hosts.fields[i]
                })),
        );
    }
    let mut actions = row().w_full().gap(8.).center_y();
    if let Some(index) = s.hosts.index {
        actions = actions.child(
            button(p, "ssh-remove", s.tr("移除配置", "Remove profile")).on_press(
                move |s: &mut DesktopState, tx: &mut Tx| {
                    let mut rows = s.hosts.profiles.clone();
                    rows.remove(index);
                    if let Err(e) = s.hosts.persist(rows) {
                        s.hosts.error = e.to_string();
                    } else {
                        s.open_hosts(Some(tx));
                    }
                },
            ),
        );
    }
    col()
        .w_full()
        .shrink()
        .gap(8.)
        .child(fields)
        .child(
            hint(
                s.tr(
                    "用户和端口留空时沿用系统 SSH 配置。",
                    "Leave user and port blank to use SSH defaults.",
                ),
                p.fg_secondary,
            )
            .wrap(),
        )
        .child(
            actions
                .child(el().grow(1.))
                .child(
                    button(p, "ssh-cancel", s.tr("取消", "Cancel"))
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| s.open_hosts(Some(tx))),
                )
                .child(
                    primary(p, s.tr("保存", "Save"))
                        .key("ssh-save")
                        .on_press(DesktopState::save_host),
                ),
        )
}

fn list(s: &DesktopState, p: &Palette) -> El {
    let query = s.hosts.search.text.trim().to_lowercase();
    let mut results = col()
        .key("ssh-hosts")
        .w_full()
        .min_h(0.)
        .max_h(360.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .shrink()
        .gap(4.);
    let mut found = false;
    let saved = s
        .hosts
        .profiles
        .iter()
        .enumerate()
        .map(|(i, h)| (Some(i), h.target()));
    // 即使用户改了地址或移除了配置，旧连接的编辑内容仍能从这里找回。
    let live = std::iter::once(s)
        .chain(&s.hosts.parked)
        .filter_map(|w| w.remote.as_ref())
        .filter(|target| !s.hosts.profiles.iter().any(|h| &h.target() == *target))
        .map(|target| (None, target.clone()));
    for (i, (profile, target)) in saved.chain(live).enumerate() {
        let active = s.remote.as_ref() == Some(&target) && s.snapshot.connected;
        let mut alias = profile.map_or_else(
            || target.host.clone(),
            |idx| s.hosts.profiles[idx].alias.clone(),
        );
        let mut dest = target.host.clone();
        if let Some(port) = target
            .extra_ssh_args
            .iter()
            .find_map(|arg| arg.strip_prefix("Port="))
        {
            dest.push_str(&format!(":{port}"));
        }
        if profile.is_none() {
            alias.push_str(s.tr(" · 本次连接", " · This session"));
        }
        let detail = format!("{dest} · {}", target.remote_workspace);
        if !format!("{alias} {detail}").to_lowercase().contains(&query) {
            continue;
        }
        found = true;
        let mut title = row()
            .w_full()
            .center_y()
            .gap(6.)
            .child(small(alias, p.fg_primary).shrink().truncate());
        if active {
            title = title.child(badge(p, s.tr("当前", "Active"), p.remote));
        }
        let mut info = col()
            .grow(1.)
            .min_w(0.)
            .child(title)
            .child(hint(detail, p.fg_secondary).truncate());
        if let Some(jump) = target
            .extra_ssh_args
            .iter()
            .find_map(|v| v.strip_prefix("ProxyJump="))
        {
            info = info.child(hint(format!("ProxyJump → {jump}"), p.fg_secondary).truncate());
        }
        let mut entry = row()
            .key(format!("ssh-row-{i}"))
            .w_full()
            .center_y()
            .gap(4.)
            .py(6.)
            .child(info);
        if let Some(idx) = profile {
            entry = entry.child(
                button(p, format!("ssh-edit-{idx}"), s.tr("编辑", "Edit"))
                    .on_press(move |s: &mut DesktopState, tx: &mut Tx| s.hosts.edit(Some(idx), tx)),
            );
        }
        let label = if active {
            s.tr("打开终端", "Terminal")
        } else {
            s.tr("连接", "Connect")
        };
        results = results
            .child(
                entry.child(
                    button(p, format!("ssh-connect-{i}"), label)
                        .border(1., p.border_subtle)
                        .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.choose_host(Some(target.clone()), tx)
                        }),
                ),
            )
            .child(line(p).key(format!("ssh-separator-{i}")));
    }
    if !found {
        results = results
            .child(small(s.tr("没有匹配的主机", "No matching hosts"), p.fg_secondary).py(10.));
    }
    col()
        .w_full()
        .gap(8.)
        .shrink()
        .child(field(
            p,
            "ssh-search",
            s.tr("搜索名称、地址或用户名", "Find a name, address or user"),
            &s.hosts.search,
            |s| &mut s.hosts.search,
        ))
        .child(results)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(5.)
                .child(
                    button(p, "ssh-local", s.tr("切回本机", "Local"))
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| s.choose_host(None, tx)),
                )
                .child(el().grow(1.))
                .child(button(p, "ssh-close", s.tr("关闭", "Close")).on_press(
                    |s: &mut DesktopState, tx: &mut Tx| {
                        s.dialog = None;
                        tx.blur();
                    },
                ))
                .child(
                    primary(p, s.tr("＋ 新增主机", "＋ Add host"))
                        .key("ssh-add")
                        .on_press(|s: &mut DesktopState, tx: &mut Tx| s.hosts.edit(None, tx)),
                ),
        )
}

pub(in crate::ui) fn view(s: &DesktopState, p: &Palette) -> El {
    let title = if !s.hosts.editing {
        s.tr("SSH 主机", "SSH hosts")
    } else if s.hosts.index.is_some() {
        s.tr("编辑主机", "Edit host")
    } else {
        s.tr("新增主机", "Add host")
    };
    let mut card = col()
        .key("ssh-manager")
        .w_full()
        .min_h(0.)
        .shrink()
        .px(20.)
        .py(18.)
        .gap(14.)
        .fill(p.panel)
        .radius(18.)
        .border(1., p.border_subtle)
        .shadow(24., 64., Color::BLACK.alpha(0.5))
        .child(
            row()
                .center_y()
                .gap(8.)
                .child(glyph(&icons::SERVER, p.fg_primary))
                .child(
                    text(title)
                        .font(ui_text(15., 600., 22.))
                        .color(p.fg_primary),
                ),
        )
        .child(if s.hosts.editing {
            form(s, p)
        } else {
            list(s, p)
        });
    if !s.hosts.error.is_empty() {
        card = card.child(
            small(&s.hosts.error, p.danger)
                .key("ssh-error")
                .wrap_anywhere(),
        );
    }
    with_backdrop_blur(
        col()
            .key("ssh-backdrop")
            .modal_tx(false, |s: &mut DesktopState, tx: &mut Tx| {
                s.dialog = None;
                tx.blur();
            })
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .px(((p.layout.width - 520.) / 2.).max(12.))
            .py(20.)
            .fill(Color::BLACK.alpha(0.64)),
        p,
        5.,
    )
    .child(card)
}
