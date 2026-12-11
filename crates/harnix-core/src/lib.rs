//! Shared document-model primitives for Harnix.
//!
//! The first crate of the workspace. It indexes one immutable text
//! snapshot into lines so that byte offsets can be translated to
//! (line, UTF-16 column) positions and back — the exact translation every
//! consumer (editor, LSP client, agent tooling) needs, defined once here
//! instead of being re-derived per layer.
//!
//! Line semantics:
//! - Lines are split on `\n`; a `\r` immediately before `\n` (CRLF) is part
//!   of the line terminator and excluded from line content. A lone `\r`
//!   is ordinary content.
//! - A trailing terminator produces a final empty line, so `""` has one
//!   line and `"a\n"` has two.
//! - Byte offsets pointing at terminator bytes (`\r` of CRLF, or `\n`)
//!   collapse to the end-of-line position.
//! - Columns are counted in UTF-16 code units, matching LSP positions:
//!   non-BMP characters occupy two columns, and a column that falls
//!   inside such a character has no corresponding byte offset.
//!
//! Converting a position back to a byte offset is O(line length); the
//! editor kernel will supersede this index for large documents (M-1a
//! track 2), while the semantics defined here remain the contract.

/// A position in a document: zero-based line, zero-based column counted
/// in UTF-16 code units from the start of the line's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPosition {
    /// Zero-based line index.
    pub line: u32,
    /// Zero-based column, in UTF-16 code units.
    pub column_utf16: u32,
}

impl TextPosition {
    /// Creates a position from a line index and a UTF-16 column.
    #[must_use]
    pub const fn new(line: u32, column_utf16: u32) -> Self {
        Self { line, column_utf16 }
    }
}

#[derive(Debug, Clone)]
struct LineInfo {
    /// Byte offset of the first content byte of the line.
    start: usize,
    /// Byte offset one past the last content byte (terminator excluded).
    content_end: usize,
}

/// An index over one immutable document snapshot mapping between byte
/// offsets and [`TextPosition`]s. Build with [`LineMap::new`].
#[derive(Debug, Clone)]
pub struct LineMap {
    text: String,
    lines: Vec<LineInfo>,
}

impl Default for LineMap {
    fn default() -> Self {
        Self::new("")
    }
}

impl LineMap {
    /// Indexes text. A document always has at least one line.
    pub fn new(text: &str) -> Self {
        // One line per '\n', plus a final line (empty when the text is
        // empty or ends with '\n'), so this count is exact.
        let line_count = text.matches('\n').count() + 1;
        let mut chunks = text.split_inclusive('\n');
        let mut start = 0usize;
        // Rust 1.100: Vec::from_fn builds the exact-size table without a
        // growable push loop. split_inclusive yields None for the final
        // synthetic empty line, which unwrap_or("") handles.
        let lines = Vec::from_fn(line_count, |_| {
            let chunk = chunks.next().unwrap_or("");
            // Rust 1.100: str::trim_suffix strips the terminator. The
            // '\r' of a CRLF pair is stripped only when a '\n' followed
            // it, so a lone trailing '\r' stays content.
            let body = chunk.trim_suffix('\n');
            let body = if chunk.ends_with('\n') {
                body.trim_suffix('\r')
            } else {
                body
            };
            let info = LineInfo {
                start,
                content_end: start + body.len(),
            };
            start += chunk.len();
            info
        });
        Self {
            text: text.to_owned(),
            lines,
        }
    }
    /// The indexed document text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Length of the document in bytes.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.text.len()
    }

    /// Whether the document is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Number of lines, including a final empty line after a trailing
    /// terminator.
    #[must_use]
    pub fn line_count(&self) -> u32 {
        // The line table is never empty (new pushes a final line),
        // so this conversion cannot overflow in practice; saturate to
        // stay panic-free regardless.
        u32::try_from(self.lines.len()).unwrap_or(u32::MAX)
    }

    /// Byte range `[start, end)` of a line's content, terminator
    /// excluded. Returns `None` if `line` is out of range.
    #[must_use]
    pub fn line_range(&self, line: u32) -> Option<(usize, usize)> {
        let info = self.lines.get(line as usize)?;
        Some((info.start, info.content_end))
    }

    /// Length of a line's content in UTF-16 code units.
    #[must_use]
    pub fn utf16_len_of_line(&self, line: u32) -> Option<u32> {
        let (start, end) = self.line_range(line)?;
        let len: u32 = self.text[start..end]
            .chars()
            .map(|c| u32::try_from(c.len_utf16()).unwrap_or(u32::MAX))
            .sum();
        Some(len)
    }

    /// Maps a byte offset to a position. Offsets past the end clamp to
    /// the end of the document; offsets inside a multi-byte character
    /// snap down to that character's first byte; offsets at terminator
    /// bytes collapse to the end-of-line position.
    #[must_use]
    pub fn position_of(&self, byte_offset: usize) -> TextPosition {
        let mut offset = byte_offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        let line_idx = self
            .lines
            .partition_point(|line| line.start <= offset)
            .saturating_sub(1);
        let line = &self.lines[line_idx];
        let upto = offset.min(line.content_end);
        let column_utf16: u32 = self.text[line.start..upto]
            .chars()
            .map(|c| u32::try_from(c.len_utf16()).unwrap_or(u32::MAX))
            .sum();
        TextPosition::new(u32::try_from(line_idx).unwrap_or(u32::MAX), column_utf16)
    }

    /// Maps a position back to a byte offset. Returns `None` if the line
    /// is out of range, if the column exceeds the line's UTF-16 length,
    /// or if the column falls inside a character that occupies more
    /// than one UTF-16 code unit.
    #[must_use]
    pub fn byte_offset_of(&self, position: TextPosition) -> Option<usize> {
        let (start, end) = self.line_range(position.line)?;
        let line = &self.text[start..end];
        let mut column: u32 = 0;
        for (byte_idx, ch) in line.char_indices() {
            if column == position.column_utf16 {
                return Some(start + byte_idx);
            }
            column += u32::try_from(ch.len_utf16()).unwrap_or(u32::MAX);
            if column > position.column_utf16 {
                return None;
            }
        }
        if column == position.column_utf16 {
            Some(end)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_positions_round_trip() {
        let map = LineMap::new("hello\nworld\n!");
        assert_eq!(map.line_count(), 3);
        assert_eq!(map.position_of(0), TextPosition::new(0, 0));
        assert_eq!(map.position_of(5), TextPosition::new(0, 5));
        assert_eq!(map.position_of(6), TextPosition::new(1, 0));
        assert_eq!(map.position_of(12), TextPosition::new(2, 0));
        assert_eq!(map.position_of(13), TextPosition::new(2, 1));
        assert_eq!(map.byte_offset_of(TextPosition::new(1, 5)), Some(11));
        assert_eq!(map.byte_offset_of(TextPosition::new(2, 1)), Some(13));
    }

    #[test]
    fn crlf_and_trailing_newline() {
        let map = LineMap::new("ab\r\ncd\n");
        assert_eq!(map.line_count(), 3);
        assert_eq!(map.line_range(0), Some((0, 2)));
        assert_eq!(map.line_range(1), Some((4, 6)));
        assert_eq!(map.line_range(2), Some((7, 7)));
        // Terminator bytes collapse to the end-of-line position.
        assert_eq!(map.position_of(2), TextPosition::new(0, 2));
        assert_eq!(map.position_of(3), TextPosition::new(0, 2));
        assert_eq!(map.position_of(4), TextPosition::new(1, 0));
        assert_eq!(map.byte_offset_of(TextPosition::new(0, 2)), Some(2));
        assert_eq!(map.byte_offset_of(TextPosition::new(1, 2)), Some(6));
        assert_eq!(map.byte_offset_of(TextPosition::new(2, 0)), Some(7));
    }

    #[test]
    fn utf16_columns_for_multibyte_and_non_bmp() {
        // "a" (1 byte/1 unit), "é" (2 bytes/1 unit),
        // "😀" (4 bytes/2 units), "b" (1 byte/1 unit), "\n".
        let map = LineMap::new("aé😀b\n");
        assert_eq!(map.len_bytes(), 9);
        assert_eq!(map.position_of(1), TextPosition::new(0, 1));
        assert_eq!(map.position_of(3), TextPosition::new(0, 2));
        assert_eq!(map.position_of(7), TextPosition::new(0, 4));
        assert_eq!(map.position_of(8), TextPosition::new(0, 5));
        // Column 3 falls inside the surrogate pair of "😀".
        assert_eq!(map.byte_offset_of(TextPosition::new(0, 3)), None);
        assert_eq!(map.byte_offset_of(TextPosition::new(0, 4)), Some(7));
        assert_eq!(map.utf16_len_of_line(0), Some(5));
    }

    #[test]
    fn clamping_snapping_and_out_of_range() {
        let empty = LineMap::new("");
        assert_eq!(empty.line_count(), 1);
        assert!(empty.is_empty());
        assert_eq!(empty.position_of(0), TextPosition::new(0, 0));
        assert_eq!(empty.byte_offset_of(TextPosition::new(0, 0)), Some(0));
        assert_eq!(empty.byte_offset_of(TextPosition::new(0, 1)), None);

        let map = LineMap::new("ab\ncd");
        assert_eq!(map.position_of(usize::MAX), TextPosition::new(1, 2));
        assert_eq!(map.byte_offset_of(TextPosition::new(9, 0)), None);
        assert_eq!(map.byte_offset_of(TextPosition::new(0, 99)), None);
        assert_eq!(map.line_range(9), None);

        // Byte offset 2 is inside "é" (bytes 1..3); it snaps down to 1.
        let accented = LineMap::new("aé\n");
        assert_eq!(accented.position_of(2), TextPosition::new(0, 1));
        assert_eq!(accented.position_of(3), TextPosition::new(0, 2));
    }

    #[test]
    fn exhaustive_round_trip_over_boundaries() {
        let samples = [
            "",
            "a",
            "ab\ncd\n",
            "ab\r\ncd\r\n",
            "\n\n",
            "你好世界\n第二行😀\n",
            "aé😀b",
            "trailing\n\n",
        ];
        for text in samples {
            let map = LineMap::new(text);
            let bytes = text.as_bytes();
            let is_terminator_byte = |i: usize| {
                bytes[i] == b'\n' || (bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n'))
            };
            // byte offset -> position -> byte offset (terminator offsets
            // collapse to end-of-line, so they are excluded here and
            // covered by crlf_and_trailing_newline instead).
            for off in 0..=text.len() {
                if !text.is_char_boundary(off) {
                    continue;
                }
                if off < text.len() && is_terminator_byte(off) {
                    continue;
                }
                assert_eq!(
                    map.byte_offset_of(map.position_of(off)),
                    Some(off),
                    "byte round trip failed for {text:?} at {off}"
                );
            }
            // position -> byte offset -> position, for every column
            // that maps to a byte offset at all.
            for line in 0..map.line_count() {
                let width = map.utf16_len_of_line(line).expect("line exists");
                for col in 0..=width {
                    let pos = TextPosition::new(line, col);
                    if let Some(off) = map.byte_offset_of(pos) {
                        assert_eq!(
                            map.position_of(off),
                            pos,
                            "position round trip failed for {text:?} at {pos:?}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn byte_position_round_trip(
            text in proptest::collection::vec(proptest::char::any(), 0..64)
                .prop_map(|chars| chars.into_iter().collect::<String>())
        ) {
            let map = LineMap::new(&text);
            let bytes = text.as_bytes();
            for off in 0..=text.len() {
                if !text.is_char_boundary(off) {
                    continue;
                }
                let at_terminator = off < text.len()
                    && (bytes[off] == b'\n'
                        || (bytes[off] == b'\r'
                            && bytes.get(off + 1) == Some(&b'\n')));
                if at_terminator {
                    continue;
                }
                prop_assert_eq!(map.byte_offset_of(map.position_of(off)), Some(off));
            }
            for line in 0..map.line_count() {
                let width = map.utf16_len_of_line(line).expect("line exists");
                for col in 0..=width {
                    let pos = TextPosition::new(line, col);
                    if let Some(off) = map.byte_offset_of(pos) {
                        prop_assert_eq!(map.position_of(off), pos);
                    }
                }
            }
        }
    }
}
