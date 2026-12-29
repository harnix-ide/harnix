//! 设置页只先取提议摘要。用户打开某条提议后再取完整差异和确认摘要。
use super::plugin_settings::{button, next_dist_request_id};
use super::*;
use crate::client::plugins::{PluginReply, PluginRequest};
use harnix_protocol::{ManageOp, PluginManageReq, control_envelope::Payload as P};

#[derive(serde::Deserialize)]
struct Proposal {
    proposal_id: String,
    plugin_id: String,
    summary: String,
    path: String,
    create: bool,
    digest: Option<String>,
    diff: Option<String>,
}

#[derive(Default)]
pub(super) struct Edits {
    query: Option<String>,
    detail: Option<(String, String)>,
    rows: Vec<Proposal>,
    review: Option<Proposal>,
    page: usize,
}

impl DesktopState {
    pub(super) fn refresh_plugin_edits(&mut self) {
        self.query_edit("");
    }
    pub(super) fn query_edit(&mut self, target: &str) {
        if !self.show_distribution() || !self.whole_workspace() {
            return;
        }
        let Some(client) = &self.client else { return };
        let request_id = format!("edit-query-{}", next_dist_request_id());
        let edits = &mut self.plugins.edits;
        if target.is_empty() {
            edits.query = Some(request_id.clone());
        } else {
            edits.detail = Some((request_id.clone(), target.into()));
            edits.review = None;
            edits.page = 0;
        }
        client.request_plugin(
            self.plugins.epoch,
            PluginRequest::Manage(PluginManageReq {
                workspace_root: self.plugins.root.clone(),
                op: ManageOp::ListEdits as i32,
                request_id,
                target: target.into(),
                ..Default::default()
            }),
        );
    }

    pub(super) fn receive_plugin_edits(&mut self, reply: PluginReply) {
        if !self.whole_workspace() {
            return;
        }
        let edits = &mut self.plugins.edits;
        let detail = edits.detail.take_if(|(id, _)| *id == reply.id);
        if detail.is_none() && edits.query.take_if(|id| *id == reply.id).is_none() {
            return;
        }
        let response = match reply.result {
            Ok(P::PluginManageResp(r)) if r.op() == ManageOp::ListEdits => r,
            Err(e) if detail.is_some() => {
                self.status_notice = e.message;
                self.refresh_plugin_edits();
                return;
            }
            _ => return,
        };
        let mut rows = response
            .items
            .iter()
            .filter_map(|row| serde_json::from_str::<Proposal>(row).ok());
        if let Some((_, target)) = detail {
            edits.review = rows.next().filter(|p| {
                p.proposal_id == target
                    && p.digest.is_some()
                    && p.diff.is_some()
                    && edits.rows.iter().any(|r| r.proposal_id == p.proposal_id)
            });
        } else {
            let empty = edits.rows.is_empty();
            edits.rows = rows.collect();
            if edits
                .review
                .as_ref()
                .is_some_and(|p| !edits.rows.iter().any(|r| r.proposal_id == p.proposal_id))
            {
                edits.review = None;
            }
            if empty && !edits.rows.is_empty() {
                self.status_notice = self
                    .tr(
                        "插件请求修改文件，请在设置的插件页查看",
                        "Review pending file edits in Settings → Plugins",
                    )
                    .into();
            }
        }
    }

    pub(super) fn decide_plugin_edit(&mut self, id: &str, approve: bool) {
        if !self.whole_workspace()
            || !self.show_distribution()
            || self.plugins.management.original.is_some()
        {
            return;
        }
        let Some(edit) = self
            .plugins
            .edits
            .review
            .as_ref()
            .filter(|p| p.proposal_id == id)
        else {
            return;
        };
        let Some(digest) = edit.digest.clone() else {
            return;
        };
        self.plugins.edits.review = None;
        self.send_management(PluginManageReq {
            op: if approve {
                ManageOp::ApproveEdit
            } else {
                ManageOp::RejectEdit
            } as i32,
            target: id.into(),
            digest,
            ..Default::default()
        });
    }
}

const PAGE_LINES: usize = 60;
pub(super) fn build(s: &DesktopState, p: &Palette) -> Option<El> {
    let edits = &s.plugins.edits;
    if edits.rows.is_empty() {
        return None;
    }
    let mut body = col().w_full().gap(8.).child(
        text(s.tr("待审批的文件修改", "Pending file edits").to_owned())
            .font(ui_text(13., 600., 18.))
            .color(p.fg_primary),
    );
    for proposal in &edits.rows {
        let id = proposal.proposal_id.clone();
        let op = if proposal.create {
            s.tr("新建", "Create")
        } else {
            s.tr("修改", "Edit")
        };
        body = body.child(
            row()
                .w_full()
                .flex_wrap()
                .gap(8.)
                .center_y()
                .child(
                    text(format!("{} · {op} {}", proposal.plugin_id, proposal.path))
                        .font(ui_text(12., 500., 16.))
                        .color(p.fg_primary),
                )
                .child(button(
                    format!("review-{id}"),
                    s.tr("查看差异", "Review diff"),
                    p,
                    move |s, _| s.query_edit(&id),
                )),
        );
        if !proposal.summary.is_empty() {
            body = body.child(
                text(proposal.summary.clone())
                    .font(ui_text(12., 400., 17.))
                    .color(p.fg_muted),
            );
        }
        let Some(diff) = edits
            .review
            .as_ref()
            .filter(|r| r.proposal_id == proposal.proposal_id)
            .and_then(|r| r.diff.as_ref())
        else {
            continue;
        };
        let pages = diff
            .split_terminator('\n')
            .count()
            .div_ceil(PAGE_LINES)
            .max(1);
        let mut preview = col()
            .w_full()
            .gap(2.)
            .px(8.)
            .py(8.)
            .fill(p.panel)
            .border(1., p.border_subtle);
        for line in diff
            .split_terminator('\n')
            .skip(edits.page * PAGE_LINES)
            .take(PAGE_LINES)
        {
            let color = if line.starts_with('+') {
                p.safe
            } else if line.starts_with('-') {
                p.danger
            } else {
                p.fg_secondary
            };
            preview = preview.child(
                text(line.replace('\r', "␍"))
                    .font(ui_text(11., 400., 16.).mono())
                    .color(color),
            );
        }
        let mut controls = row().flex_wrap().gap(8.).center_y();
        if pages > 1 {
            controls = controls.child(
                text(format!("{} / {pages}", edits.page + 1))
                    .font(ui_text(12., 500., 16.))
                    .color(p.fg_muted),
            );
            if edits.page > 0 {
                controls = controls.child(button(
                    "edit-prev".into(),
                    s.tr("上一页", "Previous"),
                    p,
                    |s, _| s.plugins.edits.page = s.plugins.edits.page.saturating_sub(1),
                ));
            }
            if edits.page + 1 < pages {
                controls = controls.child(button(
                    "edit-next".into(),
                    s.tr("下一页", "Next"),
                    p,
                    move |s, _| s.plugins.edits.page = (s.plugins.edits.page + 1).min(pages - 1),
                ));
            }
        }
        if s.plugins.management.original.is_none() {
            for (approve, label) in [
                (false, s.tr("拒绝", "Reject")),
                (true, s.tr("批准并写入", "Approve and write")),
            ] {
                let key = proposal.proposal_id.clone();
                controls = controls.child(button(
                    format!("edit-{approve}-{key}"),
                    label,
                    p,
                    move |s, _| s.decide_plugin_edit(&key, approve),
                ));
            }
        }
        body = body.child(preview).child(controls);
    }
    Some(body)
}
