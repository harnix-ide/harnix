//! 命令注册表与命令面板检索（FR-B10）。

use std::collections::BTreeMap;

use crate::i18n::{Locale, TextKey, t};

/// 静态命令元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub id: &'static str,
    pub title_key: TextKey,
    pub shortcut_hint: &'static str,
    pub source_module: &'static str,
}

/// 全局命令注册表，内置核心命令并接受 L1 模块动态注册。
#[derive(Debug, Clone, Default)]
pub struct CommandRegistry {
    commands: Vec<CommandSpec>,
}

impl CommandRegistry {
    pub fn with_core_defaults() -> Self {
        let mut reg = Self::default();
        for spec in [
            CommandSpec {
                id: "file.delete",
                title_key: TextKey::DeleteFile,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "file.move",
                title_key: TextKey::MoveFile,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "file.new_dir",
                title_key: TextKey::NewFolder,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "file.new",
                title_key: TextKey::NewFile,
                shortcut_hint: "Cmd/Ctrl+N",
                source_module: "core",
            },
            CommandSpec {
                id: "file.open_folder",
                title_key: TextKey::OpenFolder,
                shortcut_hint: "Cmd/Ctrl+Alt+O",
                source_module: "core",
            },
            CommandSpec {
                id: "file.open",
                title_key: TextKey::OpenFile,
                shortcut_hint: "Cmd/Ctrl+O",
                source_module: "core",
            },
            CommandSpec {
                id: "file.save_all",
                title_key: TextKey::SaveAll,
                shortcut_hint: "Cmd/Ctrl+Alt+S",
                source_module: "core",
            },
            CommandSpec {
                id: "file.save_as",
                title_key: TextKey::SaveAs,
                shortcut_hint: "Cmd/Ctrl+Shift+S",
                source_module: "core",
            },
            CommandSpec {
                id: "file.save",
                title_key: TextKey::SaveFile,
                shortcut_hint: "Cmd/Ctrl+S",
                source_module: "core",
            },
            CommandSpec {
                id: "file.close_tab",
                title_key: TextKey::CloseTab,
                shortcut_hint: "Cmd/Ctrl+W",
                source_module: "core",
            },
            CommandSpec {
                id: "editor.find",
                title_key: TextKey::FindToggle,
                shortcut_hint: "Cmd/Ctrl+F",
                source_module: "core",
            },
            CommandSpec {
                id: "editor.add_cursor_below",
                title_key: TextKey::AddCursorBelow,
                shortcut_hint: "Alt+Down",
                source_module: "core",
            },
            CommandSpec {
                id: "markdown.toggle_view",
                title_key: TextKey::ToggleMarkdownView,
                shortcut_hint: "Cmd/Ctrl+M",
                source_module: "core",
            },
            CommandSpec {
                id: "view.toggle_left_rail",
                title_key: TextKey::ToggleLeftRail,
                shortcut_hint: "Cmd/Ctrl+B",
                source_module: "core",
            },
            CommandSpec {
                id: "view.toggle_drawer",
                title_key: TextKey::ToggleDrawer,
                shortcut_hint: "Cmd/Ctrl+J",
                source_module: "core",
            },
            CommandSpec {
                id: "view.toggle_theme",
                title_key: TextKey::ToggleTheme,
                shortcut_hint: "Cmd/Ctrl+T",
                source_module: "core",
            },
            CommandSpec {
                id: "view.toggle_locale",
                title_key: TextKey::ToggleLocale,
                shortcut_hint: "Cmd/Ctrl+L",
                source_module: "core",
            },
            CommandSpec {
                id: "search.global",
                title_key: TextKey::SearchGlobalCmd,
                shortcut_hint: "Cmd/Ctrl+Shift+F",
                source_module: "core",
            },
            CommandSpec {
                id: "search.workspace_symbol",
                title_key: TextKey::SearchWorkspaceSymbolCmd,
                shortcut_hint: "Cmd/Ctrl+Shift+O",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.completion",
                title_key: TextKey::LspCompletionCmd,
                shortcut_hint: "Ctrl+Space",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.signature",
                title_key: TextKey::LspSignatureCmd,
                shortcut_hint: "Ctrl+Shift+Space",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.rename",
                title_key: TextKey::LspRenameCmd,
                shortcut_hint: "F2",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.format",
                title_key: TextKey::LspFormatCmd,
                shortcut_hint: "Cmd/Ctrl+Shift+I",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.quick_fix",
                title_key: TextKey::LspQuickFixCmd,
                shortcut_hint: "Cmd/Ctrl+.",
                source_module: "core",
            },
            CommandSpec {
                id: "agent.inline_edit",
                title_key: TextKey::AgentInlineEditCmd,
                shortcut_hint: "Cmd/Ctrl+I",
                source_module: "core",
            },
            CommandSpec {
                id: "agent.switch_model",
                title_key: TextKey::AgentSwitchModelCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "agent.refresh_models",
                title_key: TextKey::AgentRefreshModelsCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.goto_definition",
                title_key: TextKey::LspGotoDefinitionCmd,
                shortcut_hint: "F12",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.hover",
                title_key: TextKey::LspHoverCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.references",
                title_key: TextKey::LspReferencesCmd,
                shortcut_hint: "Shift+F12",
                source_module: "core",
            },
            CommandSpec {
                id: "lsp.diagnostics",
                title_key: TextKey::LspDiagnosticsCmd,
                shortcut_hint: "Cmd/Ctrl+Shift+M",
                source_module: "core",
            },
            CommandSpec {
                id: "git.panel",
                title_key: TextKey::GitPanelCmd,
                shortcut_hint: "Cmd/Ctrl+Shift+G",
                source_module: "core",
            },
            CommandSpec {
                id: "terminal.toggle",
                title_key: TextKey::TerminalToggleCmd,
                shortcut_hint: "Cmd/Ctrl+`",
                source_module: "core",
            },
            CommandSpec {
                id: "config.inspect",
                title_key: TextKey::ConfigInspectCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "remote.connect",
                title_key: TextKey::RemoteConnectCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "remote.disconnect",
                title_key: TextKey::RemoteDisconnectCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "remote.transfer",
                title_key: TextKey::RemoteTransferCmd,
                shortcut_hint: "Cmd/Ctrl+Alt+F",
                source_module: "core",
            },
            CommandSpec {
                id: "remote.port_forward",
                title_key: TextKey::RemotePortForwardCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "agent.toggle_view",
                title_key: TextKey::AgentToggleViewCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "agent.new_task",
                title_key: TextKey::AgentNewTaskCmd,
                shortcut_hint: "",
                source_module: "core",
            },
            CommandSpec {
                id: "agent.review_drawer",
                title_key: TextKey::AgentReviewDrawerCmd,
                shortcut_hint: "Cmd/Ctrl+Shift+R",
                source_module: "core",
            },
            CommandSpec {
                id: "agent.audit_verify",
                title_key: TextKey::AgentAuditVerifyCmd,
                shortcut_hint: "",
                source_module: "core",
            },
        ] {
            reg.register(spec);
        }
        reg
    }

    pub fn register(&mut self, spec: CommandSpec) {
        if let Some(existing) = self.commands.iter_mut().find(|c| c.id == spec.id) {
            *existing = spec;
        } else {
            self.commands.push(spec);
        }
    }

    pub fn all(&self) -> &[CommandSpec] {
        &self.commands
    }

    /// 按命令 ID、当前语言文案或英文文案子串过滤命令列表。
    pub fn search(&self, query: &str, locale: Locale) -> Vec<&CommandSpec> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return self.commands.iter().collect();
        }
        self.commands
            .iter()
            .filter(|cmd| {
                cmd.id.to_lowercase().contains(&q)
                    || t(locale, cmd.title_key).to_lowercase().contains(&q)
                    || t(Locale::EnUs, cmd.title_key).to_lowercase().contains(&q)
                    || cmd.shortcut_hint.to_lowercase().contains(&q)
            })
            .collect()
    }
}

/// 插件动态命令的执行位置（动态目录仅允许服务端处理器）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandExecutionSide {
    Client,
    Server,
}

/// 插件动态命令的完整实例所有者身份（按实例撤项，不靠短名误删）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommandOwner {
    pub workspace: String,
    pub plugin_id: String,
    pub instance_id: String,
    pub generation: u64,
}

/// 服务端插件下发的动态命令元数据（全自有字符串，不泄漏静态引用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicCommand {
    pub full_name: String,
    pub owner: CommandOwner,
    pub title: String,
    pub source_label: String,
    pub default_key: Option<String>,
    pub side: CommandExecutionSide,
}

/// 按全名索引的独立动态命令目录：只接收服务端插件命令，整批校验通过后才原子替换。
#[derive(Debug, Clone, Default)]
pub struct DynamicCommands {
    entries: BTreeMap<String, DynamicCommand>,
}

impl DynamicCommands {
    pub fn replace(&mut self, items: Vec<DynamicCommand>) -> Result<(), String> {
        let mut candidate = BTreeMap::new();
        for item in items {
            if item.side != CommandExecutionSide::Server {
                return Err(format!(
                    "插件命令 `{}` 只能声明在服务端执行，拒绝客户端处理器",
                    item.full_name
                ));
            }
            let Some((plugin_id, local_name)) = item.full_name.split_once(':') else {
                return Err(format!(
                    "动态命令 `{}` 必须使用 `<plugin_id>:<local_name>` 全名",
                    item.full_name
                ));
            };
            if plugin_id.is_empty()
                || local_name.is_empty()
                || local_name.contains(':')
                || plugin_id != item.owner.plugin_id
                || item.owner.instance_id.trim().is_empty()
            {
                return Err(format!(
                    "动态命令 `{}` 所有者身份与全名不一致",
                    item.full_name
                ));
            }
            if candidate.contains_key(&item.full_name) {
                return Err(format!("动态命令全名 `{}` 存在重复", item.full_name));
            }
            candidate.insert(item.full_name.clone(), item);
        }
        self.entries = candidate;
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&DynamicCommand> {
        self.entries.get(name)
    }

    pub fn all(&self) -> Vec<&DynamicCommand> {
        self.entries.values().collect()
    }

    pub fn remove_owner(&mut self, owner: &CommandOwner) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, cmd| &cmd.owner != owner);
        before.saturating_sub(self.entries.len())
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn search(&self, query: &str) -> Vec<&DynamicCommand> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return self.entries.values().collect();
        }
        self.entries
            .values()
            .filter(|cmd| {
                cmd.full_name.to_lowercase().contains(&q)
                    || cmd.title.to_lowercase().contains(&q)
                    || cmd.source_label.to_lowercase().contains(&q)
                    || cmd
                        .default_key
                        .as_deref()
                        .is_some_and(|k| k.to_lowercase().contains(&q))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_search_matches_both_locales_and_ids() {
        let reg = CommandRegistry::with_core_defaults();
        assert!(!reg.search("保存", Locale::ZhCn).is_empty());
        assert!(!reg.search("save", Locale::ZhCn).is_empty());
        assert!(!reg.search("markdown", Locale::EnUs).is_empty());
    }
}
