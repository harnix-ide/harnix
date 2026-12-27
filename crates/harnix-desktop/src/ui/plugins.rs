use super::*;
use crate::client::plugins::{PluginReply, PluginRequest};
use harnix_protocol::{PluginCatalogReq, PluginCatalogResp, control_envelope::Payload as P};
use harnix_workspace::{CommandExecutionSide, CommandOwner, DynamicCommand, DynamicCommands};

#[derive(Default)]
pub(super) struct PluginUi {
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
                    if let Err(err) = tab
                        .highlighter
                        .set_plugin_query(self.plugins.query(tab.highlighter.language()))
                    {
                        self.status_notice = err;
                    }
                }
            }
            Err(err) => {
                self.status_notice = err.message;
            }
            _ => {}
        }
    }
}
