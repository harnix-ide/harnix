//! 视口虚拟化、行版本布局缓存、长行横向裁剪与按规模降级高亮。

use std::collections::HashMap;

use crate::doc::Document;

/// 固定单行高度估算值（像素点）。
pub const LINE_HEIGHT: f32 = 22.0;
/// 视口上下各预缓存 2 屏（40 行估算/屏 * 2 = 80 行）。
pub const OVERSCAN_LINES: usize = 80;
/// 可见横向窗口最大字符列数（确保 5MB 单行绝不整行排版）。
pub const VISIBLE_COLS: usize = 160;
/// 大文件高亮降级阈值（与调研文档对齐：20MB 或单行 >10KB 关分词）。
const HIGHLIGHT_DEGRADE_BYTES: usize = 20 * 1024 * 1024;
const LONG_LINE_DEGRADE_BYTES: usize = 10 * 1024;

#[derive(Debug, Clone)]
pub struct CachedLine {
    pub doc_rev: u64,
    pub col_start: usize,
    pub visible_text: String,
    pub degraded: bool,
}

#[derive(Debug, Default)]
pub struct ViewportLayoutCache {
    entries: HashMap<usize, CachedLine>,
    scroll_col: usize,
    last_doc_rev: u64,
}

impl ViewportLayoutCache {
    pub fn scroll_col(&self) -> usize {
        self.scroll_col
    }

    pub fn set_scroll_col(&mut self, col: usize) {
        if self.scroll_col != col {
            self.scroll_col = col;
            self.entries.clear();
        }
    }

    /// 键入/编辑路径只失效受影响行号范围，禁止清空全篇重排（3.1 不变量 5）。
    pub fn invalidate_lines(&mut self, start_line: usize, end_line_inclusive: usize) {
        for line in start_line..=end_line_inclusive {
            self.entries.remove(&line);
        }
    }

    /// 行数变化（插入或删除换行）时清理从变更行起的后缀缓存窗口。
    pub fn invalidate_from(&mut self, from_line: usize) {
        self.entries.retain(|&line, _| line < from_line);
    }

    /// 获取某行可见列段的缓存切片，未命中或行版本过期时按需构建。
    pub fn get_or_build(&mut self, doc: &Document, line_idx: usize) -> &CachedLine {
        let rev = doc.revision();
        let col = self.scroll_col;
        let hit = self
            .entries
            .get(&line_idx)
            .is_some_and(|c| c.doc_rev == rev && c.col_start == col);

        if !hit {
            let (visible_text, line_byte_len) = doc.line_window_chars(line_idx, col, VISIBLE_COLS);
            let degraded = doc.total_file_bytes() > HIGHLIGHT_DEGRADE_BYTES
                || line_byte_len > LONG_LINE_DEGRADE_BYTES;
            // 控制缓存规模：只留视口与上下 overscan 量级。
            if self.entries.len() > OVERSCAN_LINES * 6 {
                self.entries.retain(|&k, _| k.abs_diff(line_idx) <= OVERSCAN_LINES * 2);
            }
            self.entries.insert(
                line_idx,
                CachedLine {
                    doc_rev: rev,
                    col_start: col,
                    visible_text,
                    degraded,
                },
            );
            self.last_doc_rev = rev;
        }
        self.entries.get(&line_idx).expect("cached line inserted")
    }

    pub fn is_highlight_degraded(doc: &Document, sample_line_bytes: usize) -> bool {
        doc.total_file_bytes() > HIGHLIGHT_DEGRADE_BYTES
            || sample_line_bytes > LONG_LINE_DEGRADE_BYTES
    }
}
