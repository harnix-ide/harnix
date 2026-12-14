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
                id: "file.save",
                title_key: TextKey::SaveFile,
                shortcut_hint: "Cmd/Ctrl+S",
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
