use super::*;
use crate::client::plugins::{PluginReply, PluginRequest};
use harnix_protocol::{
    ChangeOp as Act, ManageOp as Op, PluginManageReq as Req, PluginManageResp as Resp,
    control_envelope::Payload as P,
};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};

static DIST_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_dist_request_id() -> String {
    let seq = DIST_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand = [0u8; 4];
    let _ = getrandom::fill(&mut rand);
    format!(
        "dist-{seq}-{:02x}{:02x}{:02x}{:02x}",
        rand[0], rand[1], rand[2], rand[3]
    )
}
#[derive(Default)]
pub(super) struct Management {
    pub(super) preview: Option<Resp>,
    pub(super) original: Option<String>,
    pub(super) source_input: TextEdit,
    pub(super) subdir_input: TextEdit,
    pub(super) config_input: TextEdit,
    pub(super) scope_input: TextEdit,
    pub(super) config_target: String,
    pub(super) discovered: Vec<Value>,
    unfinished: std::collections::BTreeMap<String, String>,
    rows: Vec<Value>,
    offers: Vec<Value>,
    detail: Vec<String>,
    last: String,
    next: Option<u32>,
}
impl Management {
    #[cfg(test)]
    pub(super) fn receive_detail_for_test(&mut self, value: Value) {
        self.detail = vec![value.to_string()];
    }

    pub(super) fn rebind(&mut self, old: &str, new: &str) -> Self {
        let mut unfinished = std::mem::take(&mut self.unfinished);
        if let Some(id) = self.original.take() {
            unfinished.insert(old.into(), id);
        }
        Self {
            original: unfinished.remove(new),
            unfinished,
            ..Default::default()
        }
    }
}
impl DesktopState {
    pub(super) fn recheck_management(&mut self) {
        if let Some(id) = self.plugins.management.original.clone() {
            self.send_management(Req {
                op: Op::Status as i32,
                request_id: id,
                ..Default::default()
            })
        }
    }
    pub(super) fn show_distribution(&self) -> bool {
        self.mode == AppMode::FullWorkspace
            && self.snapshot.connected
            && self.snapshot.plugins
            && self.snapshot.distribution
            && !self.snapshot.sftp_only
            && !self.plugins.root.is_empty()
    }
    pub(super) fn send_management(&mut self, mut r: Req) {
        if !self.show_distribution()
            || matches!(r.op(), Op::Confirm | Op::ApproveEdit | Op::RejectEdit)
                && self.plugins.management.original.is_some()
        {
            return;
        }
        let Some(client) = &self.client else { return };
        r.workspace_root = self.plugins.root.clone();
        if r.request_id.is_empty() {
            r.request_id = next_dist_request_id();
        }
        if r.op == Op::Preview as i32 {
            r.expected_revision = Some(self.plugins.catalog.revision)
        }
        if matches!(r.op(), Op::Confirm | Op::ApproveEdit | Op::RejectEdit) {
            self.plugins.management.original = Some(r.request_id.clone());
            let _ = self.plugins.save_drafts();
        }
        self.plugins.management.last = r.request_id.clone();
        client.request_plugin(self.plugins.epoch, PluginRequest::Manage(r));
    }
    pub(super) fn list_management(&mut self) {
        self.plugins.management.rows.clear();
        self.send_management(Req {
            op: Op::List as i32,
            ..Default::default()
        })
    }
    pub(super) fn check_updates_management(&mut self) {
        self.send_management(Req {
            op: Op::CheckUpdates as i32,
            ..Default::default()
        })
    }
    pub(super) fn discover_source_management(&mut self) {
        let source = self.plugins.management.source_input.text.trim().to_string();
        if source.is_empty() {
            return;
        }
        self.plugins.management.discovered.clear();
        self.send_management(Req {
            op: Op::Discover as i32,
            source,
            ..Default::default()
        })
    }
    pub(super) fn install_source_management(
        &mut self,
        source: String,
        subdir: String,
        target: String,
    ) {
        if source.trim().is_empty() {
            return;
        }
        self.send_management(Req {
            op: Op::Preview as i32,
            change: Act::Install as i32,
            source: source.trim().to_string(),
            subdir: subdir.trim().to_string(),
            target: target.trim().to_string(),
            ..Default::default()
        })
    }
    pub(super) fn save_config_management(&mut self) {
        let target = self.plugins.management.config_target.trim().to_string();
        if target.is_empty() {
            return;
        }
        let argument = self.plugins.management.config_input.text.trim().to_string();
        self.send_management(Req {
            op: Op::Preview as i32,
            change: Act::Config as i32,
            target,
            argument,
            ..Default::default()
        })
    }
    pub(super) fn cancel_management(&mut self) {
        if let Some(p) = self.plugins.management.preview.take() {
            self.send_management(Req {
                op: Op::Cancel as i32,
                ticket: p.ticket,
                ..Default::default()
            })
        }
    }
    pub(super) fn receive_management(&mut self, reply: PluginReply) {
        if reply.id != self.plugins.management.last
            && self.plugins.management.original.as_ref() != Some(&reply.id)
        {
            return;
        }
        let response = match reply.result {
            Ok(P::PluginManageResp(r)) => r,
            Err(e) => {
                if self.plugins.management.original.as_ref() == Some(&reply.id)
                    && !matches!(e.code.as_str(), "RESULT_UNKNOWN" | "PLUGIN_STALE")
                {
                    self.plugins.management.original = None;
                    let _ = self.plugins.save_drafts();
                }
                if e.code.starts_with("EDIT_") || e.code == "INVALID_PATH" {
                    self.refresh_plugin_edits();
                }
                self.status_notice = e.message;
                return;
            }
            _ => return,
        };
        let op = response.op();
        if response.revision < self.plugins.catalog.revision
            && !matches!(
                op,
                Op::Confirm | Op::Status | Op::ApproveEdit | Op::RejectEdit
            )
        {
            return;
        }
        let m = &mut self.plugins.management;
        match op {
            Op::List => {
                m.rows.extend(
                    response
                        .items
                        .iter()
                        .filter_map(|x| serde_json::from_str::<Value>(x).ok()),
                );
                m.next = response.next_cursor;
            }
            Op::Inspect => {
                if let Some(first) = response
                    .items
                    .first()
                    .and_then(|x| serde_json::from_str::<Value>(x).ok())
                {
                    if let Some(id) = first["id"].as_str() {
                        m.config_target = id.to_string();
                    }
                    let cfg = if first["config"].is_object() {
                        serde_json::to_string_pretty(&first["config"])
                            .unwrap_or_else(|_| "{}".into())
                    } else {
                        "{}".into()
                    };
                    m.config_input.text = cfg;
                }
                m.detail = response.items;
            }
            Op::Discover => {
                m.discovered = response
                    .items
                    .iter()
                    .filter_map(|x| serde_json::from_str::<Value>(x).ok())
                    .collect();
                m.detail = response.items;
            }
            Op::CheckUpdates => {
                m.offers = response
                    .items
                    .iter()
                    .filter_map(|x| serde_json::from_str(x).ok())
                    .collect()
            }
            Op::Preview => m.preview = Some(response),
            Op::ApproveEdit | Op::RejectEdit => {
                m.original = None;
                let _ = self.plugins.save_drafts();
                self.status_notice = if op == Op::ApproveEdit {
                    self.tr("已应用插件修改", "Plugin edit applied")
                } else {
                    self.tr("已拒绝插件修改", "Plugin edit rejected")
                }
                .into();
                self.refresh_plugin_edits();
                if op == Op::ApproveEdit {
                    self.files_changed();
                    self.trigger_git_status();
                }
            }
            Op::Confirm | Op::Status => {
                if response.state == "completed" {
                    m.original = None;
                    m.detail.clear();
                    m.offers.clear();
                    let _ = m;
                    let _ = self.plugins.save_drafts();
                    self.refresh_plugins();
                    self.list_management();
                    self.refresh_plugin_edits();
                } else {
                    let failed = response.state == "failed";
                    m.detail = response.items;
                    self.status_notice = response.state;
                    if failed {
                        m.original = None;
                        let _ = self.plugins.save_drafts();
                        self.refresh_plugin_edits();
                    }
                }
            }
            _ => {}
        }
    }
}
pub(super) fn button(
    key: String,
    label: &str,
    p: &Palette,
    f: impl Fn(&mut DesktopState, &mut Tx) + Send + Sync + 'static,
) -> El {
    el().key(key)
        .px(10.)
        .py(6.)
        .radius(p.tokens.layout.radius_sm)
        .fill(p.panel)
        .border(1., p.border_subtle)
        .on_press(f)
        .child(
            text(label.to_owned())
                .font(ui_text(12., 500., 16.))
                .color(p.fg_primary),
        )
}
fn act(key: String, label: &str, p: &Palette, target: String, change: Act) -> El {
    button(key, label, p, move |s, _| {
        s.send_management(Req {
            op: Op::Preview as i32,
            change: change as i32,
            target: target.clone(),
            ..Default::default()
        })
    })
}
pub(super) struct OfferDisplay {
    pub(super) can_update: bool,
    pub(super) text: String,
}
pub(super) fn offer_display(offer: &Value, status_label: &str) -> Option<OfferDisplay> {
    let status = offer["status"].as_str()?;
    if matches!(status, "unchanged" | "manual") {
        return None;
    }
    let can_update = matches!(status, "available" | "warning" | "deprecated");
    let mut text = format!("{status_label}: {status}");
    if let Some(ver) = offer["version"].as_str().filter(|v| !v.is_empty()) {
        text.push_str(&format!(" ({ver})"));
    }
    if let Some(reason) = offer["reason"].as_str().filter(|v| !v.is_empty()) {
        text.push_str(&format!(" · {reason}"));
    }
    Some(OfferDisplay { can_update, text })
}
pub(super) fn build_plugin_settings(s: &DesktopState, p: &Palette) -> El {
    let m = &s.plugins.management;
    let mut view = col().w_full().gap(10.);
    let label = |v: String| text(v).font(ui_text(12., 500., 18.)).color(p.fg_muted);
    let mut actions = row().w_full().flex_wrap().gap(6.).child(button(
        "dist-refresh".into(),
        s.tr("刷新", "Refresh"),
        p,
        |s, _| {
            s.list_management();
            s.refresh_plugin_edits();
        },
    ));
    if s.whole_workspace() {
        actions = actions
            .child(button(
                "dist-check".into(),
                s.tr("检查更新", "Check updates"),
                p,
                |s, _| s.check_updates_management(),
            ))
            .child(act(
                "dist-rollback".into(),
                s.tr("回退工作区", "Roll back"),
                p,
                String::new(),
                Act::Rollback,
            ));
        actions = actions
            .child(act(
                "dist-dev-on".into(),
                s.tr("开启开发模式", "Enable development"),
                p,
                String::new(),
                Act::DevOn,
            ))
            .child(act(
                "dist-dev-off".into(),
                s.tr("关闭开发模式", "Disable development"),
                p,
                String::new(),
                Act::DevOff,
            ));
        if !s.snapshot.is_remote {
            actions = actions
                .child(button(
                    "dist-add".into(),
                    s.tr("添加目录", "Add folder"),
                    p,
                    |s, tx| {
                        let epoch = s.plugins.epoch;
                        let root = s.plugins.root.clone();
                        tx.open_folder(
                            rune::FileDialogOptions {
                                directory: s.dialog_directory(),
                                ..Default::default()
                            },
                            move |s: &mut DesktopState, result, _| {
                                if !s.snapshot.is_remote
                                    && s.plugins.epoch == epoch
                                    && s.plugins.root == root
                                    && let Ok(Some(dir)) = result
                                {
                                    s.send_management(Req {
                                        op: Op::Preview as i32,
                                        change: Act::Install as i32,
                                        source: dir.display().to_string(),
                                        ..Default::default()
                                    })
                                }
                            },
                        );
                    },
                ))
                .child(button(
                    "dist-link".into(),
                    s.tr("链接开发目录", "Link folder"),
                    p,
                    |s, tx| {
                        let epoch = s.plugins.epoch;
                        let root = s.plugins.root.clone();
                        tx.open_folder(
                            rune::FileDialogOptions {
                                directory: s.dialog_directory(),
                                ..Default::default()
                            },
                            move |s: &mut DesktopState, result, _| {
                                if !s.snapshot.is_remote
                                    && s.plugins.epoch == epoch
                                    && s.plugins.root == root
                                    && let Ok(Some(dir)) = result
                                {
                                    s.send_management(Req {
                                        op: Op::Preview as i32,
                                        change: Act::Link as i32,
                                        source: dir.display().to_string(),
                                        ..Default::default()
                                    })
                                }
                            },
                        );
                    },
                ))
        }
    }
    view = view.child(actions);
    if s.whole_workspace()
        && let Some(edits) = super::plugin_edits::build(s, p)
    {
        view = view.child(edits);
    }
    if s.whole_workspace() {
        let field_style = ui_text(12., 400., 16.);
        let mut src_bar = row().w_full().gap(6.).center_y();
        src_bar = src_bar
            .child(
                el().grow(1.)
                    .min_w(0.).h(28.).px(6.).fill(p.panel).border(1., p.border_subtle).radius(p.tokens.layout.radius_sm).child(
                    single_line_field(
                        &m.source_input,
                        field_style,
                        "dist-source-input",
                        s.tr(
                            "来源：github:owner/repo#tag、registry:https://...、离线包或宿主允许目录",
                            "Source: github:owner/repo#tag, registry:https://..., archive, or allowed host path",
                        ),
                        p,
                        |s| &mut s.plugins.management.source_input,
                    ),
                ),
            )
            .child(
                el().w(160.).h(28.).px(6.).fill(p.panel).border(1., p.border_subtle).radius(p.tokens.layout.radius_sm).child(
                    single_line_field(
                        &m.subdir_input,
                        field_style,
                        "dist-subdir-input",
                        s.tr("子目录或插件 ID", "Subdir or plugin ID"),
                        p,
                        |s| &mut s.plugins.management.subdir_input,
                    ),
                ),
            )
            .child(button(
                "dist-discover".into(),
                s.tr("发现候选", "Discover"),
                p,
                |s, _| s.discover_source_management(),
            ))
            .child(button(
                "dist-install-source".into(),
                s.tr("安装", "Install"),
                p,
                |s, _| {
                    let src = s.plugins.management.source_input.text.clone();
                    let sub = s.plugins.management.subdir_input.text.clone();
                    let (subdir, target) = if src.trim().starts_with("registry:") {
                        (String::new(), sub)
                    } else {
                        (sub, String::new())
                    };
                    s.install_source_management(src, subdir, target);
                },
            ));
        view = view.child(src_bar);
        for (i, cand) in m.discovered.iter().enumerate() {
            let src_val = m.source_input.text.clone();
            let (desc, subdir, target) = if cand["entry"].is_object() {
                let id = cand["entry"]["id"].as_str().unwrap_or_default().to_string();
                let ver = cand["entry"]["version"].as_str().unwrap_or_default();
                (format!("{id}  {ver}"), String::new(), id)
            } else {
                let sub = cand["subdir"].as_str().unwrap_or_default().to_string();
                let pkg = cand["package"]["Ok"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let err = cand["package"]["Err"].as_str().unwrap_or_default();
                let title = if !err.is_empty() {
                    format!("{}  ·  {err}", if sub.is_empty() { "." } else { &sub })
                } else {
                    format!("{}  {pkg}", if sub.is_empty() { "." } else { &sub })
                };
                (title, sub, String::new())
            };
            view = view.child(row().w_full().gap(8.).child(label(desc)).child(button(
                format!("dist-cand-{i}"),
                s.tr("安装", "Install"),
                p,
                move |s, _| {
                    s.install_source_management(src_val.clone(), subdir.clone(), target.clone())
                },
            )));
        }
    }
    if let Some(preview) = &m.preview {
        view = view.child(label(s.tr("确认以下变化", "Review changes").into()));
        for line in &preview.items {
            if let Ok(diff) = serde_json::from_str::<Value>(line) {
                view = view.child(label(format!(
                    "{} · {}",
                    diff["workspace"].as_str().unwrap_or_default(),
                    if diff["development"] == true {
                        s.tr("开发模式已开启", "Development on")
                    } else {
                        s.tr("开发模式已关闭", "Development off")
                    }
                )));
                if let Some(key) = diff["remove"].as_str() {
                    view = view.child(label(format!(
                        "{}  {key}",
                        s.tr("移除记录", "Remove record")
                    )))
                }
                for change in diff["changes"].as_array().into_iter().flatten() {
                    let version =
                        |side: &str| change[side]["package"]["version"].as_str().unwrap_or("—");
                    view = view.child(label(format!(
                        "{}   {} → {}",
                        change["id"].as_str().unwrap_or_default(),
                        version("before"),
                        version("after")
                    )));
                    for side in ["before", "after"] {
                        let data = &change[side];
                        if !data.is_null() {
                            let src = &data["origin"];
                            let location = src["url"]
                                .as_str()
                                .or_else(|| src["path"].as_str())
                                .unwrap_or_default();
                            view = view.child(label(format!(
                                "{}  {}  {}",
                                location,
                                src["commit"].as_str().unwrap_or_default(),
                                data["signature"].as_str().unwrap_or_default()
                            )));
                            view = view.child(label(
                                data["package"]["content_sha256"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned(),
                            ));
                            if data["dependencies"]
                                .as_object()
                                .is_some_and(|o| !o.is_empty())
                            {
                                view = view.child(label(format!(
                                    "{}  {}",
                                    s.tr("依赖", "Dependencies"),
                                    data["dependencies"]
                                )));
                            }
                        }
                    }
                    for (path, hash) in change["files"].as_object().into_iter().flatten() {
                        view = view.child(label(format!(
                            "{}  {path}",
                            if hash == "deleted" { "−" } else { "+" }
                        )))
                    }
                    view = view.child(label(format!(
                        "{}  {}   {}  {}",
                        s.tr("声明能力", "Capabilities"),
                        change["capabilities"],
                        s.tr("生效授权", "Grants"),
                        change["grants"]
                    )));
                }
                if !diff["index"].is_null() {
                    view = view.child(label(format!(
                        "{}  {}",
                        s.tr("索引状态", "Index status"),
                        diff["index"]
                    )))
                }
            }
        }
        view = view.child(
            row()
                .gap(8.)
                .child(button(
                    "dist-confirm".into(),
                    s.tr("确认", "Confirm"),
                    p,
                    |s, _| {
                        if let Some(r) = s.plugins.management.preview.take() {
                            let mut request =
                                crate::plugin_cli::confirm_request(&s.plugins.root, "", &r);
                            request.request_id.clear();
                            s.send_management(request)
                        }
                    },
                ))
                .child(button(
                    "dist-cancel".into(),
                    s.tr("取消", "Cancel"),
                    p,
                    |s, _| s.cancel_management(),
                )),
        )
    }
    if let Some(id) = m.original.clone() {
        view = view.child(button(
            "dist-status".into(),
            s.tr("查询结果", "Check result"),
            p,
            move |s, _| {
                s.send_management(Req {
                    op: Op::Status as i32,
                    request_id: id.clone(),
                    ..Default::default()
                })
            },
        ))
    }
    for item in &m.detail {
        if let Ok(detail) = serde_json::from_str::<Value>(item) {
            for (key, name) in [
                ("location", s.tr("运行位置", "Host")),
                ("source", s.tr("安装来源", "Source")),
                ("signature", s.tr("签名", "Signature")),
                ("dependencies", s.tr("依赖", "Dependencies")),
                ("config", s.tr("配置", "Configuration")),
                ("grants", s.tr("授权", "Grants")),
                ("runtime", s.tr("运行状态", "Runtime")),
                ("log", s.tr("运行记录", "Log")),
                ("files", s.tr("文件数", "Files")),
                ("bytes", s.tr("已加载字节", "Loaded bytes")),
            ] {
                if !detail[key].is_null() {
                    view = view.child(label(format!("{name}  {}", detail[key])));
                }
            }
            if detail["capabilities"].is_array() {
                let field_style = ui_text(12., 400., 16.);
                view = view.child(
                    row()
                        .w_full()
                        .gap(6.)
                        .center_y()
                        .child(label(s.tr("授权范围（可选）", "Scope (optional)").into()))
                        .child(
                            el().grow(1.)
                                .min_w(0.)
                                .h(26.)
                                .px(6.)
                                .fill(p.panel)
                                .border(1., p.border_subtle)
                                .radius(p.tokens.layout.radius_sm)
                                .child(single_line_field(
                                    &m.scope_input,
                                    field_style,
                                    "dist-scope-input",
                                    "src/**,docs/**",
                                    p,
                                    |s| &mut s.plugins.management.scope_input,
                                )),
                        ),
                );
            }
            for (i, cap) in detail["capabilities"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let id = detail["id"].as_str().unwrap_or_default().to_string();
                let name = format!(
                    "{}.{}",
                    cap["resource"].as_str().unwrap_or_default(),
                    cap["action"].as_str().unwrap_or_default()
                );
                let scope_val = m.scope_input.text.trim().to_string();
                let mut caprow = row().gap(8.).child(label(name.clone()));
                for (change, title) in [
                    (Act::Grant, s.tr("授权", "Grant")),
                    (Act::Revoke, s.tr("撤销", "Revoke")),
                ] {
                    let id = id.clone();
                    let arg = if scope_val.is_empty() {
                        name.clone()
                    } else {
                        format!("{name}@{scope_val}")
                    };
                    caprow = caprow.child(button(
                        format!("dist-cap-{i}-{change:?}"),
                        title,
                        p,
                        move |s, _| {
                            s.send_management(Req {
                                op: Op::Preview as i32,
                                change: change as i32,
                                target: id.clone(),
                                argument: arg.clone(),
                                ..Default::default()
                            })
                        },
                    ));
                }
                view = view.child(caprow);
            }
        }
    }
    if s.whole_workspace() && !m.config_target.is_empty() {
        let field_style = ui_text(12., 400., 16.);
        view = view.child(
            row()
                .w_full()
                .gap(6.)
                .center_y()
                .child(label(format!(
                    "{} ({})",
                    s.tr("配置", "Config"),
                    m.config_target
                )))
                .child(
                    el().grow(1.)
                        .min_w(0.)
                        .h(28.)
                        .px(6.)
                        .fill(p.panel)
                        .border(1., p.border_subtle)
                        .radius(p.tokens.layout.radius_sm)
                        .child(single_line_field(
                            &m.config_input,
                            field_style,
                            "dist-config-input",
                            "{}",
                            p,
                            |s| &mut s.plugins.management.config_input,
                        )),
                )
                .child(button(
                    "dist-config-save".into(),
                    s.tr("保存配置", "Save config"),
                    p,
                    |s, _| s.save_config_management(),
                )),
        );
    }
    for (group, title) in [
        (0, s.tr("当前工作区", "Enabled here")),
        (1, s.tr("可更新", "Updates")),
        (2, s.tr("已暂停", "Suspended")),
        (3, s.tr("已安装", "Installed")),
    ] {
        let mut shown = false;
        for r in &m.rows {
            let id = r["id"].as_str().unwrap_or_default();
            let key = r["record"].as_str().unwrap_or_default();
            let active = r["enabled"] == true;
            let offer = m
                .offers
                .iter()
                .find(|o| o["current"] == key)
                .and_then(|o| offer_display(o, s.tr("更新状态", "Update status")));
            let update = offer.is_some();
            let can_update = offer.as_ref().is_some_and(|o| o.can_update);
            let suspended = r["state"] == "Suspended" || r["risk"] == "blocked";
            if group
                != if suspended {
                    2
                } else if update {
                    1
                } else if active {
                    0
                } else {
                    3
                }
            {
                continue;
            }
            if !shown {
                view = view.child(label(title.into()));
                shown = true;
            }
            let mut bar = row().w_full().flex_wrap().gap(6.);
            let mut line = format!(
                "{}  {}  ·  {}  ·  {}",
                id,
                r["version"].as_str().unwrap_or_default(),
                r["kind"].as_str().unwrap_or_default(),
                r["risk"].as_str().unwrap_or_default()
            );
            if let Some(info) = &offer {
                line.push_str("  ·  ");
                line.push_str(&info.text);
            }
            bar = bar.child(label(line));
            if s.whole_workspace() {
                let record = key.to_string();
                bar = bar.child(button(
                    format!("dist-info-{key}"),
                    s.tr("详情", "Details"),
                    p,
                    move |s, _| {
                        s.send_management(Req {
                            op: Op::Inspect as i32,
                            target: record.clone(),
                            ..Default::default()
                        })
                    },
                ));
                if active {
                    bar = bar.child(act(
                        format!("dist-off-{key}"),
                        s.tr("停用", "Disable"),
                        p,
                        id.into(),
                        Act::Disable,
                    ))
                } else {
                    bar = bar
                        .child(act(
                            format!("dist-on-{key}"),
                            s.tr("启用", "Enable"),
                            p,
                            key.into(),
                            Act::Enable,
                        ))
                        .child(act(
                            format!("dist-rm-{key}"),
                            s.tr("卸载", "Remove"),
                            p,
                            key.into(),
                            Act::Remove,
                        ))
                }
                if can_update {
                    bar = bar.child(act(
                        format!("dist-up-{key}"),
                        s.tr("更新", "Update"),
                        p,
                        id.into(),
                        Act::Update,
                    ))
                }
                if active && r["kind"] == "link" {
                    bar = bar.child(act(
                        format!("dist-reload-{key}"),
                        s.tr("重载", "Reload"),
                        p,
                        id.into(),
                        Act::Reload,
                    ))
                }
            }
            view = view.child(bar);
        }
    }
    if let Some(cursor) = m.next {
        view = view.child(button(
            "dist-next".into(),
            s.tr("更多", "More"),
            p,
            move |s, _| {
                s.send_management(Req {
                    op: Op::List as i32,
                    cursor,
                    ..Default::default()
                })
            },
        ))
    }
    let builtins = s.module_host.summaries();
    if !builtins.is_empty() {
        view = view.child(label(s.tr("内置 L1 模块", "Built-in L1 modules").into()));
        for (id, name, budget_us) in builtins {
            view = view.child(label(format!(
                "{id}  ·  {name}  ·  client/L1  ·  budget {budget_us}µs"
            )));
        }
    }
    view
}
