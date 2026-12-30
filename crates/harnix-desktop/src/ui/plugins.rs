use super::*;
use crate::client::plugins::{PluginReply, PluginRequest};
use harnix_protocol::{PluginCatalogReq, PluginCatalogResp, control_envelope::Payload as P};
use harnix_workspace::{CommandExecutionSide, CommandOwner, DynamicCommand, DynamicCommands};

#[derive(Default)]
pub(super) struct PluginUi {
    pub(super) management: super::plugin_settings::Management,
    pub(super) edits: super::plugin_edits::Edits,
    pub(super) views: super::plugin_views::PluginViewStore,
    pub(super) preview: Option<(u64, PluginPreviewResp)>,
    pinned: Option<(String, PluginTarget)>,
    role: Option<PluginTarget>,
    pending: HashMap<String, Pending>,
    failed: Vec<PluginDraft>,
    pub(super) epoch: u64,
    pub(super) root: String,
    pub(super) last_ui_push_rev: u64,
    pub(super) catalog: PluginCatalogResp,
    pub(super) commands: DynamicCommands,
    pub(super) accent: Option<harnix_theme::Rgba>,
    pub(super) drafts_path: Option<std::path::PathBuf>,
    pub(super) restored_view_inputs: HashMap<String, String>,
}

/// 重启桌面端后恢复的未提交插件草稿与未决请求号（不自动重发，仅恢复到本地待处理）。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(super) struct DesktopPluginDrafts {
    #[serde(default)]
    pub(super) view_inputs: HashMap<String, HashMap<String, String>>,
    #[serde(default)]
    pub(super) management_original: HashMap<String, String>,
    #[serde(default)]
    pub(super) failed_prompts: HashMap<String, Vec<String>>,
}

impl PluginUi {
    pub(super) fn default_drafts_path() -> Option<std::path::PathBuf> {
        #[cfg(windows)]
        let home = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from);
        #[cfg(not(windows))]
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        home.map(|h| h.join(".harnix").join("desktop-plugin-drafts.json"))
    }

    pub(super) fn save_drafts(&self) -> Result<(), String> {
        let Some(path) = self.drafts_path.clone().or_else(Self::default_drafts_path) else {
            return Ok(());
        };
        let mut data = self.load_drafts();
        if !self.root.is_empty() {
            let mut inputs = HashMap::new();
            for ((p, v, name), input) in &self.views.inputs {
                if !input.edit.text.is_empty() {
                    inputs.insert(format!("{p}:{v}:{name}"), input.edit.text.clone());
                }
            }
            if inputs.is_empty() {
                data.view_inputs.remove(&self.root);
            } else {
                data.view_inputs.insert(self.root.clone(), inputs);
            }
            if let Some(orig) = &self.management.original {
                data.management_original
                    .insert(self.root.clone(), orig.clone());
            } else {
                data.management_original.remove(&self.root);
            }
            let prompts: Vec<String> = self
                .failed
                .iter()
                .filter(|d| d.root == self.root)
                .map(|d| d.prompt.clone())
                .collect();
            if prompts.is_empty() {
                data.failed_prompts.remove(&self.root);
            } else {
                data.failed_prompts.insert(self.root.clone(), prompts);
            }
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let raw = serde_json::to_vec_pretty(&data).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, raw).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }

    pub(super) fn load_drafts(&self) -> DesktopPluginDrafts {
        let Some(path) = self.drafts_path.clone().or_else(Self::default_drafts_path) else {
            return DesktopPluginDrafts::default();
        };
        let Ok(raw) = std::fs::read(path) else {
            return DesktopPluginDrafts::default();
        };
        serde_json::from_slice(&raw).unwrap_or_default()
    }

    pub(super) fn bind(&mut self, epoch: u64, root: &str) {
        if self.epoch != epoch || self.root != root {
            let drafts_path = self.drafts_path.clone();
            let mut disk_drafts = if !root.is_empty() {
                self.load_drafts()
            } else {
                DesktopPluginDrafts::default()
            };
            let restored = if !root.is_empty() {
                disk_drafts.management_original.remove(root)
            } else {
                None
            };
            let restored_view_inputs = disk_drafts.view_inputs.remove(root).unwrap_or_default();
            let mut management = self.management.rebind(&self.root, root);
            if management.original.is_none() {
                management.original = restored;
            }
            *self = Self {
                epoch,
                root: root.into(),
                // 断线只让目录失效。旧请求要靠原号查结果，草稿仍引用当时的实例。
                management,
                pending: std::mem::take(&mut self.pending),
                failed: std::mem::take(&mut self.failed),
                pinned: self.pinned.take(),
                role: self.role.take(),
                drafts_path,
                restored_view_inputs,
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
            if matches!(e.kind.as_str(), "command" | "palette_command") {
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
        self.plugins.bind(0, "");
        self.svn_panel.auto_refreshed_instance = None;
        self.keymap.replace_suggestions(&[]);
        for tab in &mut self.tabs {
            let _ = tab.highlighter.set_plugin_query(None);
            tab.viewport.invalidate_all();
        }
    }
    pub(super) fn sync_plugins(&mut self, epoch: u64, root: &str, revision: Option<u64>) {
        if !self.snapshot.plugins || self.mode != AppMode::FullWorkspace || self.snapshot.sftp_only
        {
            return;
        }
        let first = self.plugins.epoch != epoch || self.plugins.root != root;
        self.plugins.bind(epoch, root);
        if first {
            let ids: Vec<_> = self
                .plugins
                .pending
                .iter()
                .filter(|(_, p)| p.root == root)
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                self.query_plugin_status(&id);
            }
        }
        if first && self.snapshot.distribution {
            self.recheck_management()
        }
        if self.snapshot.plugin_ui
            && (first || revision.is_some_and(|n| n > self.plugins.catalog.revision))
        {
            self.refresh_plugin_views();
        }
        if first || revision.is_some_and(|n| n > self.plugins.catalog.revision) {
            self.refresh_plugins();
        }
    }
    fn query_plugin_status(&mut self, id: &str) {
        if let Some(client) = &self.client
            && let Some(pending) = self.plugins.pending.get_mut(id)
        {
            pending.phase = RequestPhase::Querying;
            client.request_plugin(
                self.plugins.epoch,
                PluginRequest::Status(PluginRequestStatusReq {
                    workspace_root: self.plugins.root.clone(),
                    request_id: id.to_owned(),
                }),
            );
        }
    }
    pub(super) fn refresh_plugins(&self) {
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
        if r.id.starts_with("pui-") || matches!(&r.result, Ok(P::PluginUiActionResp(_))) {
            match r.result {
                Ok(P::PluginUiActionResp(resp)) => {
                    self.receive_plugin_ui_action(
                        &resp.patch_json,
                        &resp.snapshot_json,
                        &resp.private_modal_json,
                        &resp.private_toast_json,
                        &resp.client_effect_json,
                    );
                    // 动作也可能关闭私有表单或更新别的槽位。
                    self.refresh_plugin_views();
                }
                Err(err) => {
                    if matches!(
                        err.code.as_str(),
                        "RESULT_UNKNOWN" | "REQUEST_STATE_UNKNOWN"
                    ) {
                        self.status_notice = self
                            .tr(
                                "操作结果未知，不会自动重试，请刷新状态核对",
                                "Operation outcome unknown; will not auto-retry. Refresh status to verify.",
                            )
                            .into();
                        self.refresh_plugin_views();
                    } else {
                        self.status_notice = err.message;
                        if err.code == "PLUGIN_STALE" {
                            self.refresh_plugin_views();
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if matches!(&r.result, Ok(P::PluginUiSnapshotResp(_))) {
            if let Ok(P::PluginUiSnapshotResp(resp)) = r.result {
                self.receive_plugin_ui_snapshot(resp.snapshots_json);
            }
            return;
        }
        if r.id.starts_with("edit-query-") {
            self.receive_plugin_edits(r);
            return;
        }
        if r.id.starts_with("dist-") || matches!(&r.result, Ok(P::PluginManageResp(_))) {
            self.receive_management(r);
            return;
        }
        if !r.id.is_empty()
            && self
                .plugins
                .pending
                .get(&r.id)
                .is_none_or(|p| p.root != r.root)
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
                self.plugins.pending.remove(&r.id);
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
            Ok(P::PluginInvokeResp(resp)) => self.finish_plugin_invoke(&r.id, resp),
            Ok(P::PluginRequestStatusResp(status)) => {
                if let Some(apply) = status.apply {
                    self.plugins.pending.remove(&r.id);
                    self.status_notice = apply.error_message;
                    self.refresh_plugins();
                } else if let Some(resp) = status.invoke {
                    self.finish_plugin_invoke(&r.id, resp);
                } else {
                    let message = if status.error_message.is_empty() {
                        self.tr(
                            "执行结果未知，请核对任务记录",
                            "Unknown outcome. Check task history.",
                        )
                        .to_owned()
                    } else {
                        status.error_message
                    };
                    if status.state == "pending" {
                        self.mark_plugin_unknown(&r.id);
                    } else {
                        self.finish_plugin(
                            &r.id,
                            AgentSessionTurnResp {
                                status: if status.state == "failed" {
                                    "error"
                                } else {
                                    "unknown"
                                }
                                .into(),
                                message: message.clone(),
                                ..Default::default()
                            },
                        );
                    }
                    self.status_notice = message;
                    if status.error_code == "PLUGIN_STALE" {
                        self.refresh_plugins();
                    }
                }
            }
            Err(err) => {
                if !r.id.is_empty()
                    && matches!(
                        err.code.as_str(),
                        "RESULT_UNKNOWN" | "REQUEST_STATE_UNKNOWN"
                    )
                {
                    if self
                        .plugins
                        .pending
                        .get(&r.id)
                        .is_some_and(|p| p.phase == RequestPhase::Querying)
                    {
                        self.mark_plugin_unknown(&r.id);
                    } else {
                        self.query_plugin_status(&r.id);
                    }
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
#[derive(PartialEq)]
enum RequestPhase {
    Sent,
    Querying,
    Recheck,
}
struct Pending {
    phase: RequestPhase,
    root: String,
    draft: Option<PluginDraft>,
}
struct PluginDraft {
    root: String,
    generation: u64,
    selection: Selection,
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
            let id = request_id();
            self.plugins.pending.insert(
                id.clone(),
                Pending {
                    phase: RequestPhase::Sent,
                    root: self.plugins.root.clone(),
                    draft: None,
                },
            );
            client.request_plugin(
                self.plugins.epoch,
                PluginRequest::Apply(PluginApplyReq {
                    workspace_root: self.plugins.root.clone(),
                    action: action.into(),
                    expected_revision: Some(revision),
                    ticket: preview.map(|p| p.1.ticket).unwrap_or_default(),
                    package,
                    request_id: id,
                    ..Default::default()
                }),
            );
        }
    }
    pub(super) fn select_agent_role(&mut self, name: String) {
        self.plugins.role = self.plugins.target("role", &name);
        self.agent_role = name;
    }
    fn finish_plugin_invoke(&mut self, id: &str, resp: harnix_protocol::PluginInvokeResp) {
        if let Some(output) = resp.command_output {
            self.plugins.pending.remove(id);
            self.status_notice = if output.is_empty() {
                self.tr("插件命令已完成", "Plugin command completed").into()
            } else {
                output.chars().take(512).collect()
            };
            self.refresh_plugin_views();
        } else {
            self.finish_plugin(id, resp.turn.unwrap_or_default());
        }
    }

    pub(super) fn fill_plugin_command(&mut self, name: &str) -> bool {
        if let Some(command) = self.plugins.target("palette_command", name) {
            if !self.can_manage_plugins() {
                self.status_notice = self
                    .tr("当前窗口没有工作区写入权", "Workspace is read-only")
                    .into();
                return false;
            }
            let Some(client) = &self.client else {
                return false;
            };
            let id = request_id();
            let root = self.plugins.root.clone();
            self.plugins.pending.insert(
                id.clone(),
                Pending {
                    phase: RequestPhase::Sent,
                    root: root.clone(),
                    draft: None,
                },
            );
            client.request_plugin(
                self.plugins.epoch,
                PluginRequest::Invoke(PluginInvokeReq {
                    workspace_root: root,
                    command: Some(command),
                    request_id: id,
                    args: "{}".into(),
                    ..Default::default()
                }),
            );
            return false;
        }
        self.plugins.pinned = self
            .plugins
            .target("command", name)
            .map(|target| (name.to_string(), target));
        if self.plugins.pinned.is_some() {
            self.agent_prompt_input = TextEdit::new(format!("/{name} "));
            self.agent_prompt_input.focused = true;
        }
        self.plugins.pinned.is_some()
    }
    fn plugin_command(&self, raw: &str) -> Option<PluginTarget> {
        let name = raw.split_whitespace().next()?.strip_prefix('/')?;
        if let Some((alias, p)) = &self.plugins.pinned
            && alias == name
        {
            return Some(p.clone());
        }
        if let Some(p) = self.plugins.target("command", name) {
            return Some(p);
        }
        if name.contains(':')
            || self.agent_status.as_ref().is_some_and(|st| {
                st.custom_commands
                    .iter()
                    .any(|c| c.name.eq_ignore_ascii_case(name))
            })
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
    pub(super) fn send_plugin_turn(
        &mut self,
        selection: Selection,
        mut turn: AgentSessionTurnReq,
        original: Option<Vec<AttachedImage>>,
    ) {
        let id = request_id();
        let images = original.unwrap_or_else(|| {
            let mut images = Vec::new();
            for path in &turn.image_paths {
                images.push(AttachedImage {
                    display_name: path.rsplit('/').next().unwrap_or(path).to_owned(),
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
            images
        });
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
        self.plugins.pending.insert(
            id.clone(),
            Pending {
                phase: RequestPhase::Sent,
                root: self.plugins.root.clone(),
                draft: Some(PluginDraft {
                    root: self.plugins.root.clone(),
                    generation,
                    selection: selection.clone(),
                    prompt,
                    images,
                }),
            },
        );
        self.plugins.pinned = None;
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
    fn recheck_ids(&self) -> impl Iterator<Item = &String> {
        self.plugins
            .pending
            .iter()
            .filter(|(_, p)| p.root == self.plugins.root && p.phase == RequestPhase::Recheck)
            .map(|(id, _)| id)
    }
    pub(super) fn can_recheck_plugins(&self) -> bool {
        self.recheck_ids().next().is_some()
    }
    pub(super) fn recheck_plugins(&mut self) {
        let ids: Vec<_> = self.recheck_ids().cloned().collect();
        for id in ids {
            self.query_plugin_status(&id);
        }
    }
    fn mark_plugin_unknown(&mut self, id: &str) {
        let Some(pending) = self.plugins.pending.get_mut(id) else {
            return;
        };
        pending.phase = RequestPhase::Recheck;
        if let Some(draft) = pending.draft.as_ref()
            && draft.generation == self.session_generation
        {
            self.agent_running = false;
            self.turn.finish("unknown", "");
        }
        self.status_notice = self
            .tr(
                "执行结果未知，请核对任务记录",
                "Unknown outcome. Check task history.",
            )
            .into();
    }
    pub(super) fn has_failed_plugin_draft(&self) -> bool {
        self.plugins
            .failed
            .iter()
            .any(|d| d.root == self.plugins.root)
    }
    pub(super) fn recover_plugin_draft(&mut self) {
        if !self.agent_prompt_input.text.is_empty() || !self.agent_attached_images.is_empty() {
            return;
        }
        let Some(idx) = self
            .plugins
            .failed
            .iter()
            .rposition(|d| d.root == self.plugins.root)
        else {
            return;
        };
        let draft = self.plugins.failed.remove(idx);
        self.plugins.pinned = draft.selection.command.map(|target| {
            let alias = draft
                .prompt
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_start_matches('/');
            (alias.to_owned(), target)
        });
        if let Some(role) = draft.selection.role {
            self.agent_role = role.full_name.clone();
            self.plugins.role = Some(role);
        }
        self.agent_prompt_input = TextEdit::new(draft.prompt);
        self.agent_attached_images = draft.images;
    }
    fn finish_plugin(&mut self, id: &str, turn: AgentSessionTurnResp) {
        let Some(draft) = self.plugins.pending.remove(id).and_then(|p| p.draft) else {
            return;
        };
        let generation = draft.generation;
        if !turn.ok || turn.task_id.is_empty() {
            self.plugins.failed.push(draft);
            let _ = self.plugins.save_drafts();
            if generation == self.session_generation {
                self.recover_plugin_draft();
                // 由插件草稿统一恢复正文、实例和图片。
                self.agent_running = false;
                self.turn = turn::Turn::default();
                if turn.status == "unknown" {
                    self.turn.finish("unknown", "");
                }
                self.status_notice = turn.message;
                return;
            }
        } else if generation != self.session_generation || !self.agent_running {
            self.status_notice = format!("插件任务已创建，请查看会话记录 · {}", turn.task_id);
            self.trigger_agent_refresh();
            return;
        }
        self.turn_started(generation, turn);
    }
}
