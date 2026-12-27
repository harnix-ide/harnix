use super::*;
use crate::client::plugins::{PluginReply, PluginRequest};
use harnix_protocol::{PluginCatalogReq, PluginCatalogResp, control_envelope::Payload as P};
use harnix_workspace::{CommandExecutionSide, CommandOwner, DynamicCommand, DynamicCommands};

#[derive(Default)]
pub(super) struct PluginUi {
    pub(super) preview: Option<(u64, PluginPreviewResp)>,
    pinned: Option<PluginTarget>,
    role: Option<PluginTarget>,
    pending: Option<Pending>,
    querying: Option<String>,
    epoch: u64,
    root: String,
    pub(super) catalog: PluginCatalogResp,
    pub(super) commands: DynamicCommands,
    pub(super) accent: Option<harnix_theme::Rgba>,
}

impl PluginUi {
    pub(super) fn bind(&mut self, epoch: u64, root: &str) {
        if self.epoch != epoch || self.root != root {
            *self = Self {
                epoch,
                root: root.into(),
                ..Default::default()
            };
        }
    }
    pub(super) fn accept_catalog(
        &mut self,
        epoch: u64,
        root: &str,
        catalog: PluginCatalogResp,
    ) -> bool {
        if epoch != self.epoch
            || root != self.root
            || catalog.unchanged
            || catalog.revision < self.catalog.revision
        {
            return false;
        }
        let mut items = Vec::new();
        for e in &catalog.entries {
            let Some(i) = &e.instance else { return false };
            if i.workspace != root || e.execution_side != "server" {
                return false;
            }
            if e.kind == "command" {
                items.push(DynamicCommand {
                    full_name: e.full_name.clone(),
                    owner: CommandOwner {
                        workspace: i.workspace.clone(),
                        plugin_id: i.plugin_id.clone(),
                        instance_id: i.instance_id.clone(),
                        generation: i.generation,
                    },
                    title: e.title.clone(),
                    source_label: e.source_label.clone(),
                    default_key: (!e.default_key.is_empty()).then(|| e.default_key.clone()),
                    side: CommandExecutionSide::Server,
                });
            }
        }
        if self.commands.replace(items).is_err() {
            return false;
        }
        self.accent = catalog
            .entries
            .iter()
            .filter_map(|e| e.theme_overlay.as_ref())
            .find(|t| t.has_accent)
            .map(|t| {
                harnix_theme::Rgba::from_rgba_u8(
                    t.accent_r as u8,
                    t.accent_g as u8,
                    t.accent_b as u8,
                    t.accent_a as u8,
                )
            });
        self.catalog = catalog;
        true
    }
    pub(super) fn prepare_tab(&self, tab: &mut TabDoc) {
        let _ = tab
            .highlighter
            .set_plugin_query(self.query(tab.highlighter.language()));
        tab.viewport.invalidate_all();
    }
    fn query(&self, language: LanguageId) -> Option<&str> {
        let lang = match language {
            LanguageId::Rust => "rust",
            LanguageId::Go => "go",
            _ => return None,
        };
        self.catalog
            .entries
            .iter()
            .filter_map(|e| e.highlight_query.as_ref())
            .find(|q| q.language == lang)
            .map(|q| q.query_source.as_str())
    }
}
impl DesktopState {
    pub(super) fn reset_plugin_catalog(&mut self) {
        if let Some(p) = self.plugins.pending.take()
            && self.agent_prompt_input.text.is_empty()
        {
            self.agent_prompt_input = TextEdit::new(p.prompt);
            self.agent_attached_images.extend(p.images);
        }
        self.plugins = PluginUi::default();
        self.keymap.replace_suggestions(&[]);
        for tab in &mut self.tabs {
            let _ = tab.highlighter.set_plugin_query(None);
        }
    }
    pub(super) fn sync_plugins(&mut self, epoch: u64, root: &str, revision: Option<u64>) {
        if !self.snapshot.plugins || self.mode != AppMode::FullWorkspace || self.snapshot.sftp_only
        {
            return;
        }
        let first = self.plugins.epoch != epoch || self.plugins.root != root;
        self.plugins.bind(epoch, root);
        if first || revision.is_some_and(|n| n > self.plugins.catalog.revision) {
            self.refresh_plugins();
        }
    }
    fn refresh_plugins(&self) {
        if let Some(client) = &self.client {
            client.request_plugin(
                self.plugins.epoch,
                PluginRequest::Catalog(PluginCatalogReq {
                    workspace_root: self.plugins.root.clone(),
                    known_revision: None,
                }),
            );
        }
    }
    pub(super) fn receive_plugin(&mut self, r: PluginReply) {
        if r.epoch != self.plugins.epoch || r.root != self.plugins.root || !self.snapshot.connected
        {
            return;
        }
        match r.result {
            Ok(P::PluginCatalogResp(catalog)) => {
                if !self.plugins.accept_catalog(r.epoch, &r.root, catalog) {
                    return;
                }
                let items = self
                    .plugins
                    .commands
                    .all()
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>();
                let conflicts = self.keymap.replace_suggestions(&items);
                if !conflicts.is_empty() {
                    self.status_notice = format!("插件快捷键冲突，已保留原绑定：{conflicts:?}");
                }
                for tab in &mut self.tabs {
                    tab.viewport.invalidate_all();
                    if let Err(err) = tab
                        .highlighter
                        .set_plugin_query(self.plugins.query(tab.highlighter.language()))
                    {
                        self.status_notice = err;
                    }
                }
            }
            Ok(P::PluginPreviewResp(preview)) => {
                if self.can_manage_plugins() && !self.snapshot.is_remote {
                    self.plugins.preview = Some((self.plugins.catalog.revision, preview));
                    self.palette_input = TextEdit::new("");
                    self.palette_index = 0;
                    self.command_palette_open = true;
                }
            }
            Ok(P::PluginApplyResp(applied)) => {
                self.status_notice = if applied.error_message.is_empty() {
                    format!(
                        "{} · {}",
                        applied.plugin_id,
                        if applied.enabled {
                            self.tr("已启用", "Enabled")
                        } else {
                            self.tr("未启用", "Disabled")
                        }
                    )
                } else {
                    applied.error_message
                };
                self.refresh_plugins();
            }
            Ok(P::PluginInvokeResp(resp)) => {
                self.finish_plugin(&r.id, resp.turn.unwrap_or_default())
            }
            Ok(P::PluginRequestStatusResp(status)) => {
                if let Some(apply) = status.apply {
                    self.status_notice = apply.error_message;
                    self.refresh_plugins();
                } else {
                    let result = status.invoke.and_then(|s| s.turn).unwrap_or_else(|| {
                        AgentSessionTurnResp {
                            status: "unknown".into(),
                            message: if status.error_message.is_empty() {
                                self.tr(
                                    "执行结果未知，请核对任务记录",
                                    "Unknown outcome. Check task history.",
                                )
                                .into()
                            } else {
                                status.error_message
                            },
                            ..Default::default()
                        }
                    });
                    self.finish_plugin(&r.id, result);
                }
            }
            Err(err) => {
                if err.code == "RESULT_UNKNOWN"
                    && !r.id.is_empty()
                    && self.plugins.querying.as_deref() != Some(&r.id)
                    && let Some(client) = &self.client
                {
                    self.plugins.querying = Some(r.id.clone());
                    client.request_plugin(
                        r.epoch,
                        PluginRequest::Status(PluginRequestStatusReq {
                            workspace_root: r.root,
                            request_id: r.id,
                        }),
                    );
                    return;
                }
                self.finish_plugin(
                    &r.id,
                    AgentSessionTurnResp {
                        status: "error".into(),
                        message: err.message.clone(),
                        ..Default::default()
                    },
                );
                self.status_notice = err.message;
                if err.code == "PLUGIN_STALE" {
                    self.refresh_plugins();
                }
            }
            _ => {}
        }
    }
}
use harnix_protocol::{
    AgentSessionTurnResp, PluginApplyReq, PluginInvokeReq, PluginPackageIdentityProto,
    PluginPreviewReq, PluginPreviewResp, PluginRequestStatusReq, PluginTarget,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Selection {
    pub(super) command: Option<PluginTarget>,
    role: Option<PluginTarget>,
}
struct Pending {
    id: String,
    generation: u64,
    prompt: String,
    images: Vec<AttachedImage>,
}
fn request_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{}-{now}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
impl PluginUi {
    pub(super) fn target(&self, kind: &str, name: &str) -> Option<PluginTarget> {
        self.catalog
            .entries
            .iter()
            .find(|e| e.kind == kind && e.full_name == name)
            .map(|e| PluginTarget {
                full_name: e.full_name.clone(),
                instance: e.instance.clone(),
            })
    }
}
impl DesktopState {
    pub(super) fn can_manage_plugins(&self) -> bool {
        self.mode == AppMode::FullWorkspace
            && self.snapshot.connected
            && !self.snapshot.sftp_only
            && self.snapshot.plugins
            && self.whole_workspace()
            && !self.plugins.root.is_empty()
    }
    pub(super) fn choose_plugin(&mut self, tx: &mut Tx) {
        if !self.can_manage_plugins() || self.snapshot.is_remote {
            return;
        }
        let root = self.plugins.root.clone();
        let epoch = self.plugins.epoch;
        tx.open_folder(
            rune::FileDialogOptions {
                directory: self.dialog_directory(),
                ..Default::default()
            },
            move |s: &mut DesktopState, result, _| {
                if !s.can_manage_plugins()
                    || s.snapshot.is_remote
                    || epoch != s.plugins.epoch
                    || root != s.plugins.root
                {
                    return;
                }
                match result {
                    Ok(Some(path)) => {
                        if let Some(c) = &s.client {
                            c.request_plugin(
                                epoch,
                                PluginRequest::Preview(PluginPreviewReq {
                                    workspace_root: root.clone(),
                                    source_dir: path.display().to_string(),
                                    ..Default::default()
                                }),
                            );
                        }
                    }
                    Err(err) => s.status_notice = err.to_string(),
                    _ => {}
                }
            },
        );
    }
    pub(super) fn manage_plugin(
        &mut self,
        action: &str,
        package: Option<PluginPackageIdentityProto>,
    ) {
        let preview = self.plugins.preview.take();
        if !self.can_manage_plugins() {
            return;
        }
        let revision = preview
            .as_ref()
            .map_or(self.plugins.catalog.revision, |p| p.0);
        if let Some(client) = &self.client {
            client.request_plugin(
                self.plugins.epoch,
                PluginRequest::Apply(PluginApplyReq {
                    workspace_root: self.plugins.root.clone(),
                    action: action.into(),
                    expected_revision: Some(revision),
                    ticket: preview.map(|p| p.1.ticket).unwrap_or_default(),
                    package,
                    request_id: request_id(),
                    ..Default::default()
                }),
            );
        }
    }
    pub(super) fn select_agent_role(&mut self, name: String) {
        self.plugins.role = self.plugins.target("role", &name);
        self.agent_role = name;
    }
    pub(super) fn fill_plugin_command(&mut self, name: &str) {
        self.plugins.pinned = self.plugins.target("command", name);
        if self.plugins.pinned.is_some() {
            self.agent_prompt_input = TextEdit::new(format!("/{name} "));
            self.agent_prompt_input.focused = true;
        }
    }
    fn plugin_command(&self, raw: &str) -> Option<PluginTarget> {
        let name = raw.split_whitespace().next()?.strip_prefix('/')?;
        if let Some(p) = &self.plugins.pinned
            && p.full_name == name
        {
            return Some(p.clone());
        }
        if let Some(p) = self.plugins.target("command", name) {
            return Some(p);
        }
        if name.contains(':')
            || self
                .agent_status
                .as_ref()
                .is_some_and(|st| st.custom_commands.iter().any(|c| c.name == name))
            || matches!(
                name,
                "clear"
                    | "new"
                    | "compact"
                    | "mode"
                    | "plan"
                    | "effort"
                    | "memory"
                    | "commit"
                    | "role"
                    | "diff"
                    | "undo"
                    | "mcp"
                    | "help"
            )
        {
            return None;
        }
        let mut candidates = self
            .plugins
            .catalog
            .entries
            .iter()
            .filter(|e| e.kind == "command" && e.local_name == name);
        let e = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        self.plugins.target("command", &e.full_name)
    }
    pub(super) fn plugin_selection(&self, raw: &str) -> Selection {
        Selection {
            command: self.plugin_command(raw),
            role: self
                .plugins
                .role
                .clone()
                .filter(|r| r.full_name == self.agent_role),
        }
    }
    pub(super) fn send_plugin_turn(&mut self, selection: Selection, mut turn: AgentSessionTurnReq) {
        let id = request_id();
        let mut images = Vec::new();
        for path in &turn.image_paths {
            images.push(AttachedImage {
                display_name: path.clone(),
                workspace_rel_path: Some(path.clone()),
                inline_mime: None,
                inline_bytes: None,
            });
        }
        for item in &turn.inline_images {
            images.push(AttachedImage {
                display_name: item.filename.clone(),
                workspace_rel_path: None,
                inline_mime: Some(item.mime.clone()),
                inline_bytes: Some(item.data.clone()),
            });
        }
        let prompt = turn.prompt.clone();
        let args = if selection.command.is_some() {
            turn.prompt.clear();
            prompt
                .split_once(char::is_whitespace)
                .map(|(_, a)| a.trim().to_string())
                .unwrap_or_default()
        } else {
            String::new()
        };
        turn.workspace_root = self.plugins.root.clone();
        let generation = self.session_generation;
        self.plugins.pending = Some(Pending {
            id: id.clone(),
            generation,
            prompt,
            images,
        });
        let req = PluginInvokeReq {
            workspace_root: self.plugins.root.clone(),
            command: selection.command,
            role: selection.role,
            args,
            turn: Some(Box::new(turn)),
            request_id: id,
        };
        if let Some(c) = &self.client {
            c.request_plugin(self.plugins.epoch, PluginRequest::Invoke(req));
        }
    }
    fn finish_plugin(&mut self, id: &str, turn: AgentSessionTurnResp) {
        if self.plugins.pending.as_ref().is_none_or(|p| p.id != id) {
            return;
        }
        let pending = self.plugins.pending.take().unwrap();
        if pending.generation != self.session_generation {
            return;
        }
        if !turn.ok || turn.task_id.is_empty() {
            if self.agent_prompt_input.text.is_empty() {
                self.agent_prompt_input = TextEdit::new(pending.prompt);
                self.agent_attached_images.extend(pending.images);
            } else {
                self.status_notice = self
                    .tr("发送失败，草稿已保留", "Submission failed. Draft kept.")
                    .into();
            }
        } else {
            self.plugins.pinned = None;
        }
        self.turn_started(pending.generation, turn);
    }
}
