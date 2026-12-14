//! 视口虚拟化切片缓存与双向文字（bidi）预留结构（FR-A11 / FR-C2）。

use std::collections::HashMap;

use crate::document::EditorDocument;
use crate::highlight::{HighlightSpan, SyntaxHighlighter};

/// 单行水平可见窗口最大字符数，确保超长行绝不整行排版。
pub const VISIBLE_COLS: usize = 160;

/// 预留双向文字方向参数（FR-A11：V1 仅实现 LTR，保留接口不破坏上层）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextDirection {
    #[default]
    Ltr,
    Rtl,
    Auto,
}

/// 可见区单行渲染数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleLine {
    pub line_index: usize,
    pub text_window: String,
    pub spans: Vec<HighlightSpan>,
    pub degraded: bool,
    pub direction: TextDirection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedEntry {
    structure_rev: u64,
    line_rev: u64,
    scroll_col: usize,
    line: VisibleLine,
}

/// 按行版本与水平滚动窗口缓存可见行，改一处只重排受影响行。
#[derive(Debug, Default)]
pub struct ViewportCache {
    scroll_col: usize,
    direction: TextDirection,
    entries: HashMap<usize, CachedEntry>,
}

impl ViewportCache {
    pub fn scroll_col(&self) -> usize {
        self.scroll_col
    }

    pub fn set_scroll_col(&mut self, col: usize) {
        if self.scroll_col != col {
            self.scroll_col = col;
            self.entries.clear();
        }
    }

    pub fn direction(&self) -> TextDirection {
        self.direction
    }

    pub fn set_direction(&mut self, direction: TextDirection) {
        self.direction = direction;
    }

    pub fn invalidate_all(&mut self) {
        self.entries.clear();
    }

    /// 取得或重建单行可见区布局片段。
    pub fn get_or_build(
        &mut self,
        doc: &EditorDocument,
        highlighter: &SyntaxHighlighter,
        line_idx: usize,
    ) -> &VisibleLine {
        let structure_rev = doc.structure_rev();
        let line_rev = doc.line_version(line_idx);
        let scroll_col = self.scroll_col;

        let valid = self.entries.get(&line_idx).is_some_and(|e| {
            e.structure_rev == structure_rev && e.line_rev == line_rev && e.scroll_col == scroll_col
        });
        if !valid {
            let (window_text, full_line_bytes) =
                doc.line_window_chars(line_idx, scroll_col, VISIBLE_COLS);
            let doc_line_start = doc.line_start_byte(line_idx);
            let col_byte_offset = line_char_offset_to_bytes(doc, line_idx, scroll_col);
            let (spans, degraded) = highlighter.highlight_line_window(
                doc_line_start,
                &window_text,
                col_byte_offset,
                full_line_bytes,
            );
            self.entries.insert(
                line_idx,
                CachedEntry {
                    structure_rev,
                    line_rev,
                    scroll_col,
                    line: VisibleLine {
                        line_index: line_idx,
                        text_window: window_text,
                        spans,
                        degraded,
                        direction: self.direction,
                    },
                },
            );
        }
        &self
            .entries
            .get(&line_idx)
            .expect("inserted visible line entry")
            .line
    }
}

fn line_char_offset_to_bytes(doc: &EditorDocument, line_idx: usize, char_cols: usize) -> usize {
    if char_cols == 0 {
        return 0;
    }
    let (prefix, _) = doc.line_window_chars(line_idx, 0, char_cols);
    prefix.len()
}
