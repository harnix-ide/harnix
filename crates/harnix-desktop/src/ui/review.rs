use super::*;
use harnix_protocol::AgentPendingPatch as Patch;
use icons as i;

pub(super) fn session_patches(s: &DesktopState) -> Vec<&Patch> {
    s.agent_status
        .iter()
        .flat_map(|st| &st.pending_patches)
        .filter(|x| {
            x.status == "pending"
                && (s.session_patch_ids.contains(&x.patch_id)
                    || !s.agent_active_task_id.is_empty() && s.agent_active_task_id == x.task_id)
        })
        .collect()
}

fn counts(diff: &str) -> (usize, usize) {
    let mut add = 0;
    let mut del = 0;
    let mut body = false;
    for line in diff.lines() {
        if !body && line.starts_with("--- ") {
            continue;
        }
        if !body && line.starts_with("+++ ") {
            body = true;
            continue;
        }
        if line.starts_with("@@") {
            body = true;
        }
        if line.starts_with('+') {
            add += 1;
        }
        if line.starts_with('-') {
            del += 1;
        }
    }
    (add, del)
}
fn fingerprint(patch: &Patch) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(patch.approval_token.as_bytes());
    format!("hmac:{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2])
}
fn stats(p: &Palette, add: usize, del: usize) -> El {
    row()
        .gap(6.)
        .center_y()
        .child(hint(format!("+{add}"), p.safe))
        .child(hint(format!("−{del}"), p.danger))
}
fn hunk_count(diff: &str) -> usize {
    diff.lines().filter(|l| l.starts_with("@@ ")).count()
}

fn selected_hunk_indices(s: &DesktopState, patch: &Patch) -> Vec<u32> {
    let total = hunk_count(&patch.unified_diff);
    if total == 0 {
        return Vec::new();
    }
    let Some(unchecked) = s.unchecked_hunks.get(&patch.patch_id) else {
        return Vec::new();
    };
    if unchecked.is_empty() {
        return Vec::new();
    }
    (0..total)
        .filter(|idx| !unchecked.contains(idx))
        .map(|idx| idx as u32)
        .collect()
}

#[cfg(test)]
pub(super) fn selected_hunk_indices_for_test(s: &DesktopState, patch: &Patch) -> Vec<u32> {
    selected_hunk_indices(s, patch)
}

fn selected(s: &DesktopState, patch: &Patch) -> bool {
    if patch.status != "pending" || s.unchecked_patches.contains(&patch.patch_id) {
        return false;
    }
    let total = hunk_count(&patch.unified_diff);
    if total <= 1 {
        return true;
    }
    let unchecked_cnt = s
        .unchecked_hunks
        .get(&patch.patch_id)
        .map_or(0, |set| set.iter().filter(|&&i| i < total).count());
    unchecked_cnt < total
}

pub(super) fn changes(s: &DesktopState, p: &Palette, patches: &[&Patch]) -> El {
    let mut files = col()
        .key("agent-changes")
        .w_full()
        .radius(12.)
        .border(1., p.border_subtle)
        .fill(p.panel)
        .child(
            row()
                .w_full()
                .h(39.)
                .px(12.)
                .gap(7.)
                .center_y()
                .child(glyph(&i::DIFF, p.fg_secondary))
                .child(small(s.tr("文件改动", "File changes"), p.fg_primary))
                .child(el().grow(1.))
                .child(badge(
                    p,
                    format!("{} {}", s.tr("待批准", "Pending"), patches.len()),
                    p.advisor,
                )),
        );
    for patch in patches {
        let path = Path::new(&patch.rel_path);
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let dir = path.parent().unwrap_or(Path::new("")).display().to_string();
        let (add, del) = counts(&patch.unified_diff);
        let id = patch.patch_id.clone();
        let mut file = row()
            .key(format!("change-{id}"))
            .w_full()
            .h(39.)
            .px(12.)
            .gap(8.)
            .center_y()
            .hover_fill(p.hover)
            .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                s.show_tab(DrawerTab::Review);
                tx.scroll_into_view(format!("review-{id}"));
                s.collapsed_patches.remove(&id);
                s.expanded_review_patches.insert(id.clone());
            });
        if patch.human_exec_trigger_warning.is_empty() {
            file = file.child(glyph(&i::FILE_CODE, p.fg_secondary));
        } else {
            file = file.child(glyph(&i::ALERT, p.danger));
        }
        file = file
            .child(
                small(name, p.fg_primary)
                    .max_w(p.layout.stage * 0.4)
                    .truncate(),
            )
            .child(hint(dir, p.fg_muted).grow(1.).shrink().truncate())
            .child(stats(p, add, del));
        if p.layout.stage > 480. && add + del > 0 {
            let w = 42. * add as f32 / (add + del) as f32;
            file = file.child(
                row()
                    .gap(2.)
                    .child(el().w(w).h(5.).fill(p.safe))
                    .child(el().w(42. - w).h(5.).fill(p.danger)),
            );
        }
        files = files
            .child(line(p))
            .child(file.child(glyph(&i::CHEVRON_RIGHT, p.fg_secondary)));
    }
    files
}

fn buttons(s: &DesktopState, p: &Palette, patches: &[&Patch], dock: bool) -> El {
    let n = patches.iter().filter(|x| selected(s, x)).count();
    let enabled = n > 0 && s.whole_workspace() && s.snapshot.connected && !s.snapshot.sftp_only;
    let mut result = row().gap(7.).center_y();
    if dock {
        result = result.child(
            el().key("strip-review-btn")
                .h(30.)
                .px(12.)
                .radius(999.)
                .fill(p.elevated)
                .border(1., p.border_subtle)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .center()
                .on_press(|s: &mut DesktopState| {
                    s.activate_tab(DrawerTab::Review);
                })
                .child(small(s.tr("查看差异", "View diff"), p.fg_primary)),
        );
    }
    for approved in [false, true] {
        let mut button = if approved {
            primary(
                p,
                format!(
                    "{} ({n})",
                    if dock {
                        s.tr("批准", "Approve")
                    } else {
                        s.tr("批准所选落地", "Apply selected")
                    }
                ),
            )
        } else {
            el().h(30.)
                .px(12.)
                .radius(9.)
                .center()
                .hover_fill(p.hover)
                .press_fill(p.press)
                .child(small(
                    if dock {
                        s.tr("拒绝", "Reject")
                    } else {
                        s.tr("拒绝所选", "Reject selected")
                    },
                    p.fg_secondary,
                ))
        };
        button = button.key(format!(
            "{}-{}",
            if dock { "strip" } else { "review" },
            if approved { "approve" } else { "reject" }
        ));
        if enabled {
            // 点击时重新核对 ID、令牌和勾选的差异块，避免刷新后误批新补丁。
            let selection: Vec<_> = patches
                .iter()
                .filter(|x| selected(s, x))
                .map(|x| {
                    let hunks = if approved {
                        selected_hunk_indices(s, x)
                    } else {
                        Vec::new()
                    };
                    (x.patch_id.clone(), x.approval_token.clone(), hunks)
                })
                .collect();
            button = button.on_press(move |s: &mut DesktopState| {
                if !s.whole_workspace() || !s.snapshot.connected || s.snapshot.sftp_only {
                    return;
                }
                let Some(client) = &s.client else { return };
                let current = session_patches(s);
                let valid: Vec<_> = selection
                    .iter()
                    .filter(|(id, token, _)| {
                        current.iter().any(|x| {
                            &x.patch_id == id && &x.approval_token == token && selected(s, x)
                        })
                    })
                    .cloned()
                    .collect();
                if valid.is_empty() {
                    return;
                }
                let dirty_files = if approved {
                    s.dirty_tab_paths()
                } else {
                    Vec::new()
                };
                if valid.len() >= 2 {
                    client.request_agent_patch_batch_decision(AgentPatchBatchDecisionReq {
                        workspace_root: s.workspace_root_str(),
                        items: valid
                            .into_iter()
                            .map(
                                |(patch_id, approval_token, accepted_hunks)| AgentPatchBatchItem {
                                    patch_id,
                                    approval_token,
                                    accepted_hunks,
                                },
                            )
                            .collect(),
                        approved,
                        is_trusted_input: true,
                        dirty_files,
                    });
                } else {
                    let (patch_id, approval_token, accepted_hunks) = valid[0].clone();
                    client.request_agent_patch_decision(AgentPatchDecisionReq {
                        workspace_root: s.workspace_root_str(),
                        patch_id,
                        approved,
                        is_trusted_input: true,
                        approval_token,
                        dirty_files,
                        accepted_hunks,
                    });
                }
            });
        } else {
            button = button.disabled(true).opacity(0.45);
        }
        result = result.child(button);
    }
    result
}

pub(super) fn strip(s: &DesktopState, p: &Palette, patches: &[&Patch]) -> El {
    let warning = patches
        .iter()
        .find(|x| !x.human_exec_trigger_warning.is_empty());
    let color = if warning.is_some() {
        p.danger
    } else {
        p.advisor
    };
    let mut head = row()
        .w_full()
        .gap(7.)
        .center_y()
        .child(glyph(&i::ALERT, color))
        .child(small(
            format!("{} {}", patches.len(), s.tr("个文件待审", "files pending")),
            p.fg_primary,
        ));
    if warning.is_some() {
        head = head.child(badge(p, s.tr("高危", "High risk"), color));
    }
    head = head.child(el().grow(1.)).child(hint(
        fingerprint(warning.unwrap_or(&patches[0])),
        p.fg_secondary,
    ));
    let chosen = patches
        .iter()
        .filter(|x| selected(s, x))
        .map(|x| {
            Path::new(&x.rel_path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        })
        .collect::<Vec<_>>()
        .join(" · ");
    let message = warning.map_or_else(
        || s.tr("批准后写入工作区", "Approval writes to the workspace"),
        |x| x.human_exec_trigger_warning.as_str(),
    );
    let summary = col()
        .grow(1.)
        .min_w(0.)
        .child(hint(message, p.fg_primary).wrap_anywhere())
        .child(
            hint(
                format!("{}  {chosen}", s.tr("已选", "Selected")),
                p.fg_secondary,
            )
            .truncate(),
        );
    let content = if p.layout.stage <= 505. {
        col().w_full().gap(5.)
    } else {
        row().w_full().gap(7.).center_y()
    };
    col()
        .key("agent-approval-strip")
        .w_full()
        .px(12.)
        .py(11.)
        .gap(7.)
        .radius(12.)
        .fill(color.alpha(0.10))
        .border(1., color.alpha(0.44))
        .child(head)
        .child(content.child(summary).child(buttons(s, p, patches, true)))
}

pub(super) fn review_panel(s: &DesktopState, p: &Palette, extras: El) -> El {
    let patches = session_patches(s);
    let wide = p.layout.drawer >= 720.;
    let split = wide && s.diff_split;
    let mut header = row()
        .w_full()
        .h(38.)
        .px(10.)
        .gap(6.)
        .center_y()
        .fill(p.panel);
    for (label, on) in [
        (s.tr("并排", "Split"), true),
        (s.tr("行内", "Inline"), false),
    ] {
        header = header.child(
            el().px(10.)
                .h(26.)
                .center()
                .radius(999.)
                .fill(if split == on { p.elevated } else { p.canvas })
                .hover_fill(p.hover)
                .press_fill(p.press)
                .disabled(!wide && on)
                .on_press(move |s: &mut DesktopState| s.diff_split = on)
                .child(hint(
                    label,
                    if split == on {
                        p.fg_primary
                    } else {
                        p.fg_muted
                    },
                )),
        );
    }
    let (add, del) = patches
        .iter()
        .map(|x| counts(&x.unified_diff))
        .fold((0, 0), |(a, d), (x, y)| (a + x, d + y));
    let dirty_paths = s.dirty_tab_paths();
    let is_patch_dirty = |rel_path: &str| {
        let norm_rel = rel_path.replace('\\', "/");
        dirty_paths.iter().any(|d| {
            let dn = d.replace('\\', "/");
            dn == norm_rel || dn.ends_with(&format!("/{norm_rel}"))
        })
    };
    let conflict_count = patches
        .iter()
        .filter(|x| x.disk_conflicted || is_patch_dirty(&x.rel_path))
        .count();
    header = header.child(el().grow(1.));
    if patches.len() >= 2 {
        let all_ids: Vec<String> = patches.iter().map(|x| x.patch_id.clone()).collect();
        let all_selected = patches.iter().all(|x| selected(s, x));
        let all_collapsed = patches
            .iter()
            .all(|x| s.collapsed_patches.contains(&x.patch_id));
        let sel_ids = all_ids.clone();
        header = header
            .child(
                el().key("review-select-all-btn")
                    .center()
                    .px(7.)
                    .h(24.)
                    .radius(999.)
                    .fill(p.canvas)
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut DesktopState| {
                        if all_selected {
                            for id in &sel_ids {
                                s.unchecked_patches.insert(id.clone());
                            }
                        } else {
                            for id in &sel_ids {
                                s.unchecked_patches.remove(id);
                            }
                        }
                    })
                    .child(hint(
                        if all_selected {
                            s.tr("取消全选", "Unselect all")
                        } else {
                            s.tr("全选", "Select all")
                        },
                        p.fg_primary,
                    )),
            )
            .child(
                el().key("review-collapse-all-btn")
                    .center()
                    .px(7.)
                    .h(24.)
                    .radius(999.)
                    .fill(p.canvas)
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut DesktopState| {
                        if all_collapsed {
                            for id in &all_ids {
                                s.collapsed_patches.remove(id);
                            }
                        } else {
                            for id in &all_ids {
                                s.collapsed_patches.insert(id.clone());
                            }
                        }
                    })
                    .child(hint(
                        if all_collapsed {
                            s.tr("全部展开", "Expand all")
                        } else {
                            s.tr("全部折叠", "Collapse all")
                        },
                        p.fg_primary,
                    )),
            );
    }
    header = header
        .child(
            el().key("diff-wrap")
                .center()
                .px(10.)
                .h(26.)
                .radius(999.)
                .fill(if s.diff_wrap { p.accent_soft } else { p.canvas })
                .hover_fill(p.hover)
                .press_fill(p.press)
                .on_press(|s: &mut DesktopState| s.diff_wrap = !s.diff_wrap)
                .child(hint(s.tr("自动换行", "Wrap"), p.fg_primary)),
        )
        .child(hint(
            format!("{} {}", patches.len(), s.tr("个文件", "files")),
            p.fg_muted,
        ))
        .child(stats(p, add, del))
        .child(
            tool(
                p,
                "review-refresh-btn",
                s.tr("刷新", "Refresh"),
                &i::REFRESH,
            )
            .on_press(|s: &mut DesktopState| s.trigger_agent_refresh()),
        );
    let mut root = col()
        .key("drawer-review")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .child(header.key("review-header"))
        .child(line(p).key("review-heading-line"));
    if conflict_count > 0 {
        root = root.child(
            row()
                .key("review-conflict-banner")
                .w_full()
                .px(11.)
                .py(7.)
                .gap(6.)
                .center_y()
                .fill(p.danger.alpha(0.14))
                .child(glyph(&i::ALERT, p.danger))
                .child(
                    hint(
                        format!(
                            "{conflict_count} {}",
                            s.tr(
                                "个待审文件存在冲突或未保存修改。请先保存编辑器草稿或点击“三方合并刷新”再批准。",
                                "pending files conflict or have unsaved edits. Save drafts or rebase before applying.",
                            )
                        ),
                        p.fg_primary,
                    )
                    .wrap()
                    .shrink(),
                ),
        );
    }
    if let Some(risk) = patches
        .iter()
        .find(|x| !x.human_exec_trigger_warning.is_empty())
    {
        root = root.child(
            row()
                .key("review-warning")
                .w_full()
                .px(11.)
                .py(8.)
                .gap(6.)
                .center_y()
                .fill(p.danger.alpha(0.12))
                .child(glyph(&i::ALERT, p.danger))
                .child(
                    hint(
                        format!(
                            "{} · {}   {}",
                            risk.rel_path,
                            risk.human_exec_trigger_warning,
                            fingerprint(risk)
                        ),
                        p.fg_primary,
                    )
                    .wrap()
                    .shrink(),
                ),
        );
    }
    let mut list = scroll_column("review-list").px(10.).py(8.).gap(8.);
    if patches.is_empty() {
        list = list.child(
            small(
                s.tr("当前会话没有待审补丁", "No pending patches in this session"),
                p.fg_muted,
            )
            .key("review-empty"),
        );
    }
    for patch in &patches {
        let id = patch.patch_id.clone();
        let key = id.clone();
        let checked = selected(s, patch);
        let collapsed = s.collapsed_patches.contains(&id);
        let (a, d) = counts(&patch.unified_diff);
        let mut check = el()
            .key(format!("select-{id}"))
            .label(patch.rel_path.clone())
            .size(14., 14.)
            .radius(3.)
            .border(1., p.accent)
            .center()
            .on_press(move |s: &mut DesktopState| {
                if !s.unchecked_patches.remove(&key) {
                    s.unchecked_patches.insert(key.clone());
                }
            });
        if checked {
            check = check.fill(p.accent).child(glyph(&i::CHECK, p.canvas));
        }
        let risk = !patch.human_exec_trigger_warning.is_empty();
        let mut title = row()
            .key(format!("review-title-{id}"))
            .w_full()
            .h(36.)
            .px(10.)
            .gap(7.)
            .center_y()
            .child(check)
            .child(glyph(
                if risk { &i::ALERT } else { &i::FILE_CODE },
                p.fg_primary,
            ))
            .child(
                row()
                    .grow(1.)
                    .min_w(0.)
                    .center_y()
                    .gap(6.)
                    .on_press(move |s: &mut DesktopState| {
                        if !s.collapsed_patches.remove(&id) {
                            s.collapsed_patches.insert(id.clone());
                        }
                    })
                    .child(glyph(
                        if collapsed {
                            &i::CHEVRON_RIGHT
                        } else {
                            &i::CHEVRON_DOWN
                        },
                        p.fg_secondary,
                    ))
                    .child(
                        text(patch.rel_path.clone())
                            .font(ui_text(12., 600., 18.).mono())
                            .color(p.fg_primary)
                            .wrap()
                            .shrink()
                            .truncate(),
                    ),
            );
        if risk && p.layout.drawer >= 450. {
            title = title.child(badge(
                p,
                s.tr("触发器 · 执行钩子", "Execution hook"),
                p.danger,
            ));
        }
        let patch_dirty = is_patch_dirty(&patch.rel_path);
        if patch.disk_conflicted {
            let rebase_id = patch.patch_id.clone();
            title = title
                .child(badge(p, s.tr("磁盘已变化", "Disk changed"), p.danger))
                .child(
                    el().key(format!("review-rebase-{rebase_id}"))
                        .px(6.)
                        .h(22.)
                        .radius(999.)
                        .border(1., p.border_strong)
                        .fill(p.canvas)
                        .center()
                        .hover_fill(p.hover)
                        .on_press(move |s: &mut DesktopState| {
                            if let Some(client) = &s.client {
                                client.request_agent_patch_rebase(AgentPatchRebaseReq {
                                    workspace_root: s.workspace_root_str(),
                                    patch_id: rebase_id.clone(),
                                    is_trusted_input: true,
                                });
                            }
                        })
                        .child(hint(s.tr("三方合并刷新", "Rebase"), p.fg_primary)),
                );
        } else if patch_dirty {
            title = title.child(badge(p, s.tr("编辑器未保存", "Unsaved draft"), p.advisor));
        }
        title = title.child(stats(p, a, d).key("file-stats"));
        let mut card = col()
            .key(format!("review-{}", patch.patch_id))
            .w_full()
            .radius(12.)
            .fill(p.panel)
            .border(1., p.border_subtle)
            .child(title);
        if !collapsed {
            card = card.child(line(p)).child(
                row()
                    .w_full()
                    .h(28.)
                    .px(10.)
                    .center_y()
                    .gap(6.)
                    .fill(p.canvas)
                    .child(glyph(&i::BRANCH, p.fg_muted))
                    .child(
                        hint(
                            if patch.summary.is_empty() {
                                patch.task_id.clone()
                            } else {
                                patch.summary.clone()
                            },
                            p.fg_secondary,
                        )
                        .grow(1.)
                        .shrink()
                        .truncate(),
                    )
                    .child(hint(fingerprint(patch), p.fg_muted)),
            );
            if risk
                && patches
                    .iter()
                    .find(|x| !x.human_exec_trigger_warning.is_empty())
                    .is_none_or(|x| x.patch_id != patch.patch_id)
            {
                card = card.child(
                    hint(patch.human_exec_trigger_warning.clone(), p.danger)
                        .px(10.)
                        .py(4.)
                        .wrap_anywhere(),
                );
            }
            card = card.child(diff(
                s,
                p,
                &patch.patch_id,
                &patch.rel_path,
                &patch.unified_diff,
                split,
            ));
        }
        list = list.child(card);
    }
    root = root.child(list.child(extras.key("review-extras")));
    let last_snapshot_id = s
        .agent_status
        .as_ref()
        .and_then(|st| st.snapshots.last())
        .map(|snap| snap.id.clone());
    if !patches.is_empty() || last_snapshot_id.is_some() {
        let n = patches.iter().filter(|x| selected(s, x)).count();
        let status = format!(
            "{} {n}  ·  {} {}  ·  HMAC",
            s.tr("已选", "Selected"),
            s.tr("待审", "Pending"),
            patches.len()
        );
        let mut footer_actions = row().w_full().gap(7.).center_y();
        if !patches.is_empty() {
            footer_actions = footer_actions.child(buttons(s, p, &patches, false));
        }
        if let Some(snap_id) = last_snapshot_id {
            footer_actions = footer_actions.child(el().grow(1.)).child(
                el().key("review-undo-last-btn")
                    .h(30.)
                    .px(8.)
                    .radius(999.)
                    .border(1., p.border_strong)
                    .fill(p.canvas)
                    .center()
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.dialog = Some(conversation::Dialog::Rollback(snap_id.clone()));
                    })
                    .child(small(
                        s.tr("撤销最近改动", "Undo last change"),
                        p.fg_secondary,
                    )),
            );
        }
        root = root.child(line(p)).child(
            col()
                .w_full()
                .px(12.)
                .py(9.)
                .gap(7.)
                .fill(p.panel)
                .child(
                    row()
                        .gap(6.)
                        .center_y()
                        .child(glyph(&i::SHIELD_CHECK, p.fg_secondary))
                        .child(hint(status, p.fg_secondary)),
                )
                .child(footer_actions),
        );
    }
    root
}

pub(super) fn diff(
    s: &DesktopState,
    p: &Palette,
    id: &str,
    path: &str,
    source: &str,
    split: bool,
) -> El {
    let expanded = s.expanded_review_patches.contains(id);
    let mut unchecked_key: Vec<usize> = s
        .unchecked_hunks
        .get(id)
        .map(|set| set.iter().copied().collect())
        .unwrap_or_default();
    unchecked_key.sort_unstable();
    memo(
        format!("diff-{id}"),
        (
            path,
            source,
            split,
            s.diff_wrap,
            expanded,
            s.theme_kind as u8,
            s.locale as u8,
            unchecked_key,
        ),
        || render_diff(s, p, id, path, source, split),
    )
}

#[derive(Clone, Copy)]
struct DiffLine<'a> {
    raw: &'a str,
    old: Option<usize>,
    new: Option<usize>,
    offsets: [usize; 2],
}
impl<'a> DiffLine<'a> {
    fn code(&self) -> &'a str {
        self.raw.strip_prefix(['+', '-', ' ']).unwrap_or(self.raw)
    }
}

fn render_diff(
    s: &DesktopState,
    p: &Palette,
    id: &str,
    path: &str,
    source: &str,
    split: bool,
) -> El {
    let mut lines = col().w_full().fill(p.canvas);
    let expanded = s.expanded_review_patches.contains(id);
    let mut old = 1usize;
    let mut new = 1usize;
    let mut rows = Vec::new();
    for raw in source.lines() {
        if raw.starts_with("@@") {
            let mut ranges = raw.split_whitespace().skip(1).map(|x| {
                x.trim_start_matches(['+', '-'])
                    .split(',')
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1)
            });
            old = ranges.next().unwrap_or(1);
            new = ranges.next().unwrap_or(1);
            rows.push(DiffLine {
                raw,
                old: None,
                new: None,
                offsets: [0; 2],
            });
            continue;
        }
        if rows.is_empty()
            && (raw.starts_with("--- ")
                || raw.starts_with("+++ ")
                || raw.starts_with("diff ")
                || raw.starts_with("index "))
        {
            continue;
        }
        let a = (!raw.starts_with('+')).then_some(old);
        let b = (!raw.starts_with('-')).then_some(new);
        old = old.saturating_add(usize::from(a.is_some()));
        new = new.saturating_add(usize::from(b.is_some()));
        rows.push(DiffLine {
            raw,
            old: a,
            new: b,
            offsets: [0; 2],
        });
    }
    let len = rows.len();
    // 两侧分别解析，删除的代码不影响新增行的语法高亮。
    let mut sources = [String::new(), String::new()];
    for line in &mut rows {
        for (i, num) in [line.old, line.new].iter().enumerate() {
            if num.is_some() {
                line.offsets[i] = sources[i].len();
                sources[i].push_str(line.code());
                sources[i].push('\n');
            }
        }
    }
    let highlights = sources.map(|source| {
        let mut syntax = SyntaxHighlighter::new(LanguageId::from_path(Path::new(path)));
        syntax.sync_document(&EditorDocument::from_text(&source));
        syntax
    });
    let side = |line: DiffLine<'_>, right: bool| {
        let DiffLine {
            raw,
            old: a,
            new: b,
            ..
        } = line;
        let color = match raw.as_bytes().first() {
            Some(b'+') => Some(c(p.tokens.colors.signal.safe)),
            Some(b'-') => Some(c(p.tokens.colors.signal.danger)),
            _ => None,
        };
        let mut r = row().grow(1.).min_w(0.).min_h(21.).gap(7.);
        if let Some(color) = color {
            r = r
                .fill(color.alpha(0.1))
                .child(el().w(3.).h_full().fill(color));
        } else {
            r = r.child(el().w(3.));
        }
        for n in if split {
            vec![if right { b } else { a }]
        } else {
            vec![a, b]
        } {
            r = r.child(
                text(n.map_or(String::new(), |v| format!("{v:>3}")))
                    .w(24.)
                    .font(ui_text(10., 400., 21.).mono())
                    .color(p.fg_muted),
            );
        }
        let i = usize::from(if split { right } else { b.is_some() });
        let body = line.code();
        let (spans, _) = highlights[i].highlight_line_window(line.offsets[i], body, 0, body.len());
        let spans = spans
            .into_iter()
            .map(|sp| Span::new(sp.range.start, sp.range.end).color(p.syntax_color(sp.kind)))
            .collect::<Vec<_>>();
        r = r.child(
            text(if color.is_none() {
                " "
            } else if b.is_none() {
                "−"
            } else {
                "+"
            })
            .font(ui_text(11., 600., 21.).mono())
            .w(8.)
            .color(color.unwrap_or(p.fg_muted)),
        );
        let code = rich(body.to_string(), spans)
            .font(ui_text(12., 400., 21.).mono())
            .color(p.fg_primary);
        r.child(if s.diff_wrap {
            code.wrap_anywhere().grow(1.).shrink()
        } else {
            row().min_w(0.).grow(1.).scroll_x().child(code)
        })
    };
    let mut index = 0;
    let mut folded = false;
    let mut emitted = 0;
    let total_hunks = hunk_count(source);
    let mut hunk_idx = 0usize;
    while index < len {
        let line = rows[index];
        if !expanded && emitted >= 64 {
            folded = true;
            break;
        }
        if line.old.is_none() && line.new.is_none() {
            if total_hunks >= 2 {
                let current_hunk = hunk_idx;
                let patch_key = id.to_string();
                let is_checked = s
                    .unchecked_hunks
                    .get(id)
                    .is_none_or(|set| !set.contains(&current_hunk));
                let mut cb = el()
                    .key(format!("hunk-{id}-{current_hunk}"))
                    .label(format!("hunk {current_hunk}"))
                    .size(13., 13.)
                    .radius(3.)
                    .border(1., p.accent)
                    .center()
                    .on_press(move |s: &mut DesktopState| {
                        let entry = s.unchecked_hunks.entry(patch_key.clone()).or_default();
                        if !entry.remove(&current_hunk) {
                            entry.insert(current_hunk);
                        }
                    });
                if is_checked {
                    cb = cb.fill(p.accent).child(glyph(&i::CHECK, p.canvas));
                }
                lines = lines.child(
                    row()
                        .w_full()
                        .px(10.)
                        .py(6.)
                        .gap(6.)
                        .center_y()
                        .fill(c(p.tokens.colors.surface.fold))
                        .child(cb)
                        .child(hint(line.raw, p.fg_muted).grow(1.).truncate())
                        .child(hint(
                            if is_checked {
                                s.tr("纳入批准", "Included")
                            } else {
                                s.tr("已跳过", "Skipped")
                            },
                            if is_checked { p.accent } else { p.fg_muted },
                        )),
                );
            } else {
                lines = lines.child(
                    hint(line.raw, p.fg_muted).w_full().px(10.).py(6.).fill(c(p
                        .tokens
                        .colors
                        .surface
                        .fold)),
                );
            }
            hunk_idx += 1;
            index += 1;
            continue;
        }
        if line.old.is_some() && line.new.is_some() {
            let n = rows[index..]
                .iter()
                .take_while(|row| row.old.is_some() && row.new.is_some())
                .count();
            if !expanded && n > 8 {
                folded = true;
                let key = id.to_string();
                lines = lines.child(
                    row()
                        .w_full()
                        .h(29.)
                        .center()
                        .gap(5.)
                        .fill(c(p.tokens.colors.surface.fold))
                        .hover_fill(p.hover)
                        .press_fill(p.press)
                        .on_press(move |s: &mut DesktopState| {
                            s.expanded_review_patches.insert(key.clone());
                        })
                        .child(glyph(&i::CHEVRON_DOWN, p.fg_secondary))
                        .child(hint(
                            format!(
                                "{} {} {}",
                                s.tr("展开折叠的", "Expand"),
                                n - 3,
                                s.tr("行上下文", "context lines")
                            ),
                            p.fg_secondary,
                        )),
                );
                index += n - 3;
                continue;
            }
        }
        // 旧行和新行可以各有多行，短的一侧留空。
        let mut deleted = 0;
        let mut added = 0;
        if split && (line.old.is_none() || line.new.is_none()) {
            deleted = rows[index..]
                .iter()
                .take_while(|row| row.new.is_none() && row.old.is_some())
                .count();
            added = rows[index + deleted..]
                .iter()
                .take_while(|row| row.old.is_none() && row.new.is_some())
                .count();
        }
        let count = deleted.max(added).max(1);
        for pos in 0..count {
            if !expanded && emitted >= 64 {
                folded = true;
                break;
            }
            let mut r = row().w_full();
            if split {
                let pair = deleted + added > 0;
                let left = if !pair || pos < deleted {
                    side(rows[index + pos], false)
                } else {
                    el().grow(1.)
                };
                let right = if !pair || pos < added {
                    side(rows[index + deleted + pos], true)
                } else {
                    el().grow(1.)
                };
                r = r
                    .child(el().grow(1.).w(0.).child(left))
                    .child(divider(p))
                    .child(el().grow(1.).w(0.).child(right));
            } else {
                r = r.child(side(line, false));
            }
            lines = lines.child(r);
            emitted += 1;
        }
        index += (deleted + added).max(1);
    }
    if folded || expanded {
        let id = id.to_string();
        lines = lines.child(
            el().w_full()
                .h(30.)
                .center()
                .fill(p.panel)
                .on_press(move |s: &mut DesktopState| {
                    if !s.expanded_review_patches.remove(&id) {
                        s.expanded_review_patches.insert(id.clone());
                    }
                })
                .child(small(
                    if expanded {
                        s.tr("收起", "Collapse").to_string()
                    } else {
                        format!(
                            "{} {len} {}",
                            s.tr("展开全部", "Show all"),
                            s.tr("行", "lines")
                        )
                    },
                    p.fg_secondary,
                )),
        );
    }
    lines
}
