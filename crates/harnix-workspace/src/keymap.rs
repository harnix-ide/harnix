//! 平台无关的键位映射表（FR-B11）。

use std::collections::HashMap;

use crate::commands::{CommandExecutionSide, CommandOwner, DynamicCommand};

/// 修饰键组合。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    /// 主命令修饰键：macOS 对应 Cmd，Linux/Windows 对应 Ctrl。
    pub primary: bool,
    pub shift: bool,
    pub alt: bool,
}

/// 抽象按键值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
    Backspace,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    F2,
    F12,
}

/// 单个快捷键和弦。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub mods: Modifiers,
    pub key: KeyCode,
}

impl KeyChord {
    pub const fn new(primary: bool, shift: bool, alt: bool, key: KeyCode) -> Self {
        Self {
            mods: Modifiers {
                primary,
                shift,
                alt,
            },
            key,
        }
    }
}

/// 插件建议键位条目（仅在无用户自定义且无内置默认冲突时生效）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct PluginKeyBinding {
    command: String,
    owner: CommandOwner,
    source_label: String,
}

/// 键位冲突来源摘要（供面板提示已有方与被拒插件方来源）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyConflictInfo {
    pub chord: KeyChord,
    pub kept_command: String,
    pub kept_source: String,
    pub rejected_command: String,
    pub rejected_source: String,
}

/// 将字符串形式的快捷键声明（如 `Ctrl+N`、`Cmd/Ctrl+Alt+R`、`Shift+F12`）归一化为 `KeyChord`。
pub fn parse_key_chord(spec: &str) -> Option<KeyChord> {
    let mut primary = false;
    let mut shift = false;
    let mut alt = false;
    let mut key: Option<KeyCode> = None;

    for part in spec.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "cmd" | "meta" | "primary" | "cmd/ctrl" | "ctrl/cmd" => primary = true,
            "shift" => shift = true,
            "alt" | "option" => alt = true,
            "up" => key = Some(KeyCode::Up),
            "down" => key = Some(KeyCode::Down),
            "left" => key = Some(KeyCode::Left),
            "right" => key = Some(KeyCode::Right),
            "enter" | "return" => key = Some(KeyCode::Enter),
            "esc" | "escape" => key = Some(KeyCode::Escape),
            "backspace" => key = Some(KeyCode::Backspace),
            "delete" | "del" => key = Some(KeyCode::Delete),
            "home" => key = Some(KeyCode::Home),
            "end" => key = Some(KeyCode::End),
            "pageup" => key = Some(KeyCode::PageUp),
            "pagedown" => key = Some(KeyCode::PageDown),
            "f2" => key = Some(KeyCode::F2),
            "f12" => key = Some(KeyCode::F12),
            other => {
                let mut chars = other.chars();
                let ch = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                key = Some(KeyCode::Char(ch.to_ascii_lowercase()));
            }
        }
    }

    Some(KeyChord::new(primary, shift, alt, key?))
}

fn normalize_chord(chord: &KeyChord) -> KeyChord {
    match chord.key {
        KeyCode::Char(c) => KeyChord {
            mods: chord.mods,
            key: KeyCode::Char(c.to_ascii_lowercase()),
        },
        other => KeyChord {
            mods: chord.mods,
            key: other,
        },
    }
}

/// 快捷键 -> 命令 ID 映射表（内置默认 + 可撤销的插件建议键位，绝不泄漏静态字符串）。
#[derive(Debug, Default)]
pub struct Keymap {
    bindings: HashMap<KeyChord, &'static str>,
    plugin_suggestions: HashMap<KeyChord, PluginKeyBinding>,
    conflicts: Vec<KeyConflictInfo>,
}

impl Keymap {
    pub fn default_platform() -> Self {
        let mut map = HashMap::new();
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('n')),
            "file.new",
        );
        map.insert(
            KeyChord::new(true, false, true, KeyCode::Char('o')),
            "file.open_folder",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('o')),
            "file.open",
        );
        map.insert(
            KeyChord::new(true, false, true, KeyCode::Char('s')),
            "file.save_all",
        );
        map.insert(
            KeyChord::new(true, true, false, KeyCode::Char('s')),
            "file.save_as",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('s')),
            "file.save",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('w')),
            "file.close_tab",
        );
        map.insert(
            KeyChord::new(true, true, false, KeyCode::Char('p')),
            "workbench.command_palette",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('f')),
            "editor.find",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('z')),
            "editor.undo",
        );
        map.insert(
            KeyChord::new(true, true, false, KeyCode::Char('z')),
            "editor.redo",
        );
        map.insert(
            KeyChord::new(false, false, true, KeyCode::Down),
            "editor.add_cursor_below",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('m')),
            "markdown.toggle_view",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('b')),
            "view.toggle_left_rail",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('j')),
            "view.toggle_drawer",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('t')),
            "view.toggle_theme",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('l')),
            "view.toggle_locale",
        );
        map.insert(
            KeyChord::new(true, true, false, KeyCode::Char('f')),
            "search.global",
        );
        map.insert(
            KeyChord::new(true, true, false, KeyCode::Char('o')),
            "search.workspace_symbol",
        );
        map.insert(
            KeyChord::new(false, false, false, KeyCode::F2),
            "lsp.rename",
        );
        map.insert(
            KeyChord::new(false, false, false, KeyCode::F12),
            "lsp.goto_definition",
        );
        map.insert(
            KeyChord::new(false, true, false, KeyCode::F12),
            "lsp.references",
        );
        map.insert(
            KeyChord::new(true, true, false, KeyCode::Char('g')),
            "git.panel",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char('`')),
            "terminal.toggle",
        );
        map.insert(
            KeyChord::new(true, false, false, KeyCode::Char(',')),
            "workbench.settings",
        );
        for (key, shift, alt, command) in [
            ('k', false, false, "workbench.command_palette"),
            ('p', false, false, "view.files"),
            ('i', false, false, "agent.inline_edit"),
            ('i', true, false, "lsp.format"),
            ('.', false, false, "lsp.quick_fix"),
            ('r', true, false, "agent.review_drawer"),
            ('t', false, true, "view.ssh"),
            ('f', false, true, "remote.transfer"),
        ] {
            map.insert(KeyChord::new(true, shift, alt, KeyCode::Char(key)), command);
        }
        Self {
            bindings: map,
            plugin_suggestions: HashMap::new(),
            conflicts: Vec::new(),
        }
    }

    pub fn lookup(&self, chord: &KeyChord) -> Option<&'static str> {
        let normalized = normalize_chord(chord);
        self.bindings.get(&normalized).copied()
    }

    /// 计算最终生效命令：用户自定义覆盖 > 内置默认 > 插件建议键位。
    pub fn effective<'a>(&'a self, chord: &KeyChord, user: Option<&'a str>) -> Option<&'a str> {
        if let Some(u) = user.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(u);
        }
        let normalized = normalize_chord(chord);
        if let Some(builtin) = self.bindings.get(&normalized).copied() {
            return Some(builtin);
        }
        self.plugin_suggestions
            .get(&normalized)
            .map(|b| b.command.as_str())
    }

    /// 整体替换插件建议键位，返回与内置默认或已有插件冲突的键位列表（不破坏内置默认，不泄漏字符串）。
    pub fn replace_suggestions(&mut self, items: &[DynamicCommand]) -> Vec<KeyChord> {
        let mut next: HashMap<KeyChord, PluginKeyBinding> = HashMap::new();
        let mut conflicts = Vec::new();
        let mut conflict_chords = Vec::new();

        for item in items {
            if item.side != CommandExecutionSide::Server {
                continue;
            }
            let Some(raw_key) = item.default_key.as_deref().map(str::trim) else {
                continue;
            };
            if raw_key.is_empty() {
                continue;
            }
            let Some(chord) = parse_key_chord(raw_key) else {
                continue;
            };
            let normalized = normalize_chord(&chord);

            if let Some(&builtin_cmd) = self.bindings.get(&normalized) {
                conflicts.push(KeyConflictInfo {
                    chord: normalized,
                    kept_command: builtin_cmd.to_string(),
                    kept_source: "core".to_string(),
                    rejected_command: item.full_name.clone(),
                    rejected_source: item.source_label.clone(),
                });
                if !conflict_chords.contains(&normalized) {
                    conflict_chords.push(normalized);
                }
                continue;
            }

            if let Some(existing) = next.get(&normalized) {
                conflicts.push(KeyConflictInfo {
                    chord: normalized,
                    kept_command: existing.command.clone(),
                    kept_source: existing.source_label.clone(),
                    rejected_command: item.full_name.clone(),
                    rejected_source: item.source_label.clone(),
                });
                if !conflict_chords.contains(&normalized) {
                    conflict_chords.push(normalized);
                }
                continue;
            }

            next.insert(
                normalized,
                PluginKeyBinding {
                    command: item.full_name.clone(),
                    owner: item.owner.clone(),
                    source_label: item.source_label.clone(),
                },
            );
        }

        self.plugin_suggestions = next;
        self.conflicts = conflicts;
        conflict_chords
    }

    /// 按插件实例所有者精准撤下其建议键位。
    pub fn remove_owner(&mut self, owner: &CommandOwner) {
        self.plugin_suggestions.retain(|_, v| &v.owner != owner);
    }

    /// 查询最近一次 `replace_suggestions` 检测到的全部键位冲突及双方来源。
    pub fn conflicts(&self) -> &[KeyConflictInfo] {
        &self.conflicts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::DynamicCommands;

    #[test]
    fn keymap_resolves_case_insensitive_chords() {
        let km = Keymap::default_platform();
        assert_eq!(
            km.lookup(&KeyChord::new(true, true, false, KeyCode::Char('P'))),
            Some("workbench.command_palette")
        );
        assert_eq!(
            km.lookup(&KeyChord::new(true, false, false, KeyCode::Char('s'))),
            Some("file.save")
        );
        assert_eq!(
            km.lookup(&KeyChord::new(false, false, true, KeyCode::Down)),
            Some("editor.add_cursor_below")
        );
    }

    #[test]
    fn dynamic_keys_restore() {
        let mut keys = Keymap::default_platform();
        let mut commands = DynamicCommands::default();

        let owner_a = CommandOwner {
            workspace: "/ws".into(),
            plugin_id: "acme.review".into(),
            instance_id: "inst-a1".into(),
            generation: 1,
        };
        let owner_b = CommandOwner {
            workspace: "/ws".into(),
            plugin_id: "other.review".into(),
            instance_id: "inst-b1".into(),
            generation: 1,
        };

        // 两个插件实例争用同一非内置键位 Ctrl+Alt+K，同时尝试抢占内置 Ctrl+N
        let cmd_a = DynamicCommand {
            full_name: "acme.review:check".into(),
            owner: owner_a.clone(),
            title: "评审检查".into(),
            source_label: "本地导入 (acme.review)".into(),
            default_key: Some("Ctrl+Alt+K".into()),
            side: CommandExecutionSide::Server,
        };
        let cmd_b = DynamicCommand {
            full_name: "other.review:check".into(),
            owner: owner_b.clone(),
            title: "另一评审".into(),
            source_label: "本地导入 (other.review)".into(),
            default_key: Some("Ctrl+Alt+K".into()),
            side: CommandExecutionSide::Server,
        };
        let cmd_builtin_clash = DynamicCommand {
            full_name: "other.review:clash".into(),
            owner: owner_b.clone(),
            title: "冲突新建".into(),
            source_label: "本地导入 (other.review)".into(),
            default_key: Some("Ctrl+N".into()),
            side: CommandExecutionSide::Server,
        };

        commands
            .replace(vec![
                cmd_a.clone(),
                cmd_b.clone(),
                cmd_builtin_clash.clone(),
            ])
            .unwrap();
        let conflicts =
            keys.replace_suggestions(&[cmd_a.clone(), cmd_b.clone(), cmd_builtin_clash]);

        let chord = KeyChord::new(true, false, true, KeyCode::Char('k'));
        let built_in = KeyChord::new(true, false, false, KeyCode::Char('n'));
        assert!(conflicts.contains(&chord));
        assert!(conflicts.contains(&built_in));
        assert_eq!(keys.conflicts().len(), 2);

        // 用户改绑优先于插件与内置
        assert_eq!(
            keys.effective(&chord, Some("user.choice")),
            Some("user.choice")
        );
        // 内置键位绝不被插件抢占
        assert_eq!(keys.effective(&built_in, None), keys.lookup(&built_in));
        assert_eq!(keys.effective(&chord, None), Some("acme.review:check"));

        // 停用 acme.review 后再重算，other.review 接管或恢复无绑定
        commands.remove_owner(&owner_a);
        keys.remove_owner(&owner_a);
        assert!(commands.get("acme.review:check").is_none());
        assert_eq!(keys.effective(&chord, None), None);

        // 反复停用和启用恢复准确
        let remaining: Vec<DynamicCommand> = commands.all().into_iter().cloned().collect();
        let _ = keys.replace_suggestions(&remaining);
        assert_eq!(keys.effective(&chord, None), Some("other.review:check"));
        commands.clear();
        let _ = keys.replace_suggestions(&[]);
        assert_eq!(keys.effective(&chord, None), None);
        assert_eq!(keys.effective(&built_in, None), keys.lookup(&built_in));
    }
}
