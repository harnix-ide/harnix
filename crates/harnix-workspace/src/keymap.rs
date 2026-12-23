//! 平台无关的键位映射表（FR-B11）。

use std::collections::HashMap;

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

/// 快捷键 -> 命令 ID 映射表。
#[derive(Debug, Default)]
pub struct Keymap {
    bindings: HashMap<KeyChord, &'static str>,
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
        Self { bindings: map }
    }

    pub fn lookup(&self, chord: &KeyChord) -> Option<&'static str> {
        let normalized = match chord.key {
            KeyCode::Char(c) => KeyChord {
                mods: chord.mods,
                key: KeyCode::Char(c.to_ascii_lowercase()),
            },
            other => KeyChord {
                mods: chord.mods,
                key: other,
            },
        };
        self.bindings.get(&normalized).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
