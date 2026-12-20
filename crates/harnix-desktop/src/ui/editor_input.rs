use super::*;

pub(super) fn paste(s: &mut DesktopState, text: &str, tx: &mut Tx) {
    if !s.can_edit()
        || !s.editor_visible()
        || s.command_palette_open
        || s.text_inputs_focused()
        || s.files.pending.is_some()
        || s.dialog.is_some()
        || text.is_empty()
    {
        return;
    }
    let lh = ThemeTokens::for_kind(s.theme_kind)
        .typography
        .code_line_height;
    let Some(tab) = s.active_tab_mut() else {
        return;
    };
    if tab.markdown_preview {
        return;
    }
    tab.doc
        .insert_at_cursors(&mut tab.cursors, &text.replace("\r\n", "\n"));
    tab.sync_derived();
    tab.ensure_caret_visible(lh, Some(tx));
    s.sync_active_tab_to_lsp("change");
}

pub(super) fn command(s: &mut DesktopState, key: char, tx: &mut Tx) -> bool {
    if key.eq_ignore_ascii_case(&'x') && !s.can_edit() {
        s.readonly_notice();
        return true;
    }
    let Some(tab) = s.active_tab_mut() else {
        return false;
    };
    if tab.markdown_preview {
        return false;
    }
    match key.to_ascii_lowercase() {
        'a' => tab.cursors.select(0, tab.doc.byte_len()),
        'c' | 'x' => {
            let Some(selection) = tab.cursors.selection() else {
                return false;
            };
            let text = tab.doc.slice_string(selection.clone());
            if key.eq_ignore_ascii_case(&'c') {
                tx.copy(text);
                return true;
            }
            let path = tab.path.clone();
            let version = tab.doc.revision();
            let origin = tab.remote_origin.clone();
            // 复制成功后再删除。等待剪贴板期间若用户改了选区或切换标签，就保留原文。
            tx.copy_then(text, move |s: &mut DesktopState, result, tx| {
                if result.is_err() {
                    s.status_notice = s
                        .tr(
                            "剪贴板写入失败，原文已保留",
                            "Clipboard unavailable. Text kept.",
                        )
                        .into();
                    return;
                }
                let lh = ThemeTokens::for_kind(s.theme_kind)
                    .typography
                    .code_line_height;
                if s.can_edit()
                    && let Some(tab) = s.active_tab_mut()
                    && tab.path == path
                    && tab.remote_origin == origin
                    && tab.doc.revision() == version
                    && tab.cursors.selection() == Some(selection)
                {
                    tab.doc.delete_at_cursors(&mut tab.cursors);
                    tab.sync_derived();
                    tab.ensure_caret_visible(lh, Some(tx));
                    s.sync_active_tab_to_lsp("change");
                }
            });
        }
        'g' => {
            s.execute_command("workbench.command_palette", Some(tx));
            s.palette_input = TextEdit::new(":");
            tx.focus("palette-input", false);
        }
        _ => return false,
    }
    true
}

pub(super) fn drag(
    s: &mut DesktopState,
    idx: usize,
    line: usize,
    style: TextStyle,
    drag: &Drag,
    tx: &mut Tx,
) {
    if idx != s.active_tab || drag.phase == Phase::Up {
        return;
    }
    let down = drag.phase == Phase::Down;
    if down {
        s.blur_text_inputs(Some(tx));
    }
    let Some(tab) = s.tabs.get_mut(idx) else {
        return;
    };
    let offset = (drag.y / drag.h.max(1.)).floor() as isize;
    let line = line
        .saturating_add_signed(offset)
        .min(tab.doc.line_count().saturating_sub(1));
    let (visible, _) = tab
        .doc
        .line_window_chars(line, tab.scroll_col, VISIBLE_COLS);
    let prefix = if tab.scroll_col == 0 {
        0
    } else {
        tab.doc.line_window_chars(line, 0, tab.scroll_col).0.len()
    };
    let start = tab.doc.line_start_byte(line) + prefix;
    let mut rel = 0;
    let mut prev = 0.;
    for (pos, ch) in visible.char_indices() {
        let next = pos + ch.len_utf8();
        let width = advance(&visible[..next], style);
        if drag.x < (prev + width) * 0.5 {
            break;
        }
        rel = next;
        prev = width;
    }
    let off = tab.doc.clamp_char_boundary(start + rel);
    let doc = &tab.doc;
    if down && drag.clicks >= 3 {
        tab.cursors
            .select(doc.line_start_byte(line), doc.line_start_byte(line + 1));
    } else if down && drag.clicks == 2 {
        let end = doc.line_content_end_byte(line);
        let point = if off == end && end > doc.line_start_byte(line) {
            doc.prev_char_boundary(off)
        } else {
            off
        };
        let word = |p| {
            doc.slice_string(p..doc.next_char_boundary(p))
                .chars()
                .next()
                .is_some_and(|ch| ch == '_' || ch.is_alphanumeric())
        };
        let (mut a, mut b) = (point, doc.next_char_boundary(point).min(end));
        if word(point) {
            while a > doc.line_start_byte(line) && word(doc.prev_char_boundary(a)) {
                a = doc.prev_char_boundary(a);
            }
            while b < end && word(b) {
                b = doc.next_char_boundary(b);
            }
        }
        tab.cursors.select(a, b);
    } else {
        tab.cursors.move_to(off, !down || drag.press_mods().shift);
    }
}
