//! 命令注册表与命令面板检索（FR-B10）。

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
