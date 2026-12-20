use super::*;

fn control(ch: char) -> Option<u8> {
    match ch.to_ascii_uppercase() {
        ' ' | '2' => Some(0),
        '@'..='_' => Some(ch.to_ascii_uppercase() as u8 & 31),
        '?' => Some(127),
        _ => None,
    }
}

fn encode(event: &KeyEvent, application: bool) -> Option<Vec<u8>> {
    let mods = event.mods;
    if mods.cmd && !mods.ctrl {
        return None;
    }
    let modifier = 1 + u8::from(mods.shift) + 2 * u8::from(mods.alt) + 4 * u8::from(mods.ctrl);
    let cursor = |end: char| {
        if modifier != 1 {
            format!("\x1b[1;{modifier}{end}")
        } else if application {
            format!("\x1bO{end}")
        } else {
            format!("\x1b[{end}")
        }
    };
    let tilde = |code| {
        if modifier == 1 {
            format!("\x1b[{code}~")
        } else {
            format!("\x1b[{code};{modifier}~")
        }
    };
    let bytes = match &event.key {
        Key::Command(ch) if mods.ctrl => {
            if *ch == 'v' && mods.shift {
                return None;
            }
            return Some(vec![control(*ch)?]);
        }
        Key::Text(text) if mods.ctrl && !mods.alt => {
            let ch = text.chars().next()?;
            return Some(vec![if ch.is_ascii_control() {
                ch as u8
            } else {
                control(ch)?
            }]);
        }
        Key::Text(text) if mods.alt && !mods.ctrl && text.is_ascii() => format!("\x1b{text}"),
        Key::Text(text) => text.clone(),
        Key::Enter => "\r".into(),
        Key::Tab if mods.shift => "\x1b[Z".into(),
        Key::Tab => "\t".into(),
        Key::Backspace if mods.alt => "\x1b\x7f".into(),
        Key::Backspace => "\x7f".into(),
        Key::Escape => "\x1b".into(),
        Key::Up => cursor('A'),
        Key::Down => cursor('B'),
        Key::Right => cursor('C'),
        Key::Left => cursor('D'),
        Key::Home => cursor('H'),
        Key::End => cursor('F'),
        Key::Insert if mods.shift => return None,
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::Function(n @ 1..=4) => {
            let key = char::from(b'P' + *n - 1);
            if modifier == 1 {
                format!("\x1bO{key}")
            } else {
                format!("\x1b[1;{modifier}{key}")
            }
        }
        Key::Function(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(*n) - 5]),
        _ => return None,
    };
    Some(bytes.into_bytes())
}

pub(super) fn key(s: &mut DesktopState, second: bool, ev: &KeyEvent) -> bool {
    if !s.terminal_ready(second) {
        return false;
    }
    let grid = &mut s.terminal.grids[second as usize];
    let Some(screen) = grid.screen() else {
        return false;
    };
    if ev.mods.shift && matches!(ev.key, Key::PageUp | Key::PageDown) {
        let page = f32::from(screen.size().0.get()) * grid::LINE;
        grid.scroll(if ev.key == Key::PageUp { page } else { -page });
        return true;
    }
    if let Some(bytes) = encode(ev, screen.application_cursor()) {
        s.send_terminal(second, bytes);
        return true;
    }
    false
}

fn pasted(text: &str, bracketed: bool) -> Vec<u8> {
    let mut text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.retain(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
    if bracketed {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace('\n', "\r").into_bytes()
    }
}

pub(super) fn paste(s: &mut DesktopState, second: bool, text: &str) {
    if let Some(screen) = s.terminal.grids[second as usize].screen() {
        s.send_terminal(second, pasted(text, screen.bracketed_paste()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;

    #[test]
    fn terminal_keys_follow_the_current_shell_mode() {
        let bytes = |key, mods, application| encode(&KeyEvent { key, mods }, application).unwrap();
        for (key, expected) in [
            (Key::Tab, &b"\t"[..]),
            (Key::Backspace, b"\x7f"),
            (Key::Enter, b"\r"),
            (Key::Escape, b"\x1b"),
            (Key::Up, b"\x1b[A"),
            (Key::Delete, b"\x1b[3~"),
            (Key::Text("中".into()), "中".as_bytes()),
        ] {
            assert_eq!(bytes(key, Mods::NONE, false), expected);
        }
        assert_eq!(bytes(Key::Left, Mods::NONE, true), b"\x1bOD");
        let ctrl = Mods {
            ctrl: true,
            ..Mods::NONE
        };
        assert_eq!(bytes(Key::Text("c".into()), ctrl, false), [3]);
        assert_eq!(
            bytes(Key::Command('c'), Mods { cmd: true, ..ctrl }, false),
            [3]
        );
        assert_eq!(pasted("x\r\ny", true), b"\x1b[200~x\ny\x1b[201~");
        assert_eq!(pasted("x\n", false), b"x\r");
    }
}
