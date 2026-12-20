//! 基于 `crop::Rope` 的文档核心模型、多光标、分组撤销与 O(log N) 位置换算。

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crop::Rope;
use harnix_core::TextPosition;
use sha2::{Digest, Sha256};

use crate::backend::{LineEnding, LoadedMeta, TextEncoding};

const HEAD_SYNC_BYTES: usize = 256 * 1024;
const STREAM_CHUNK_BYTES: usize = 512 * 1024;
const PUMP_BUDGET_MS: u64 = 6;

#[derive(Debug, Clone)]
struct EditOp {
    byte_offset: usize,
    deleted: String,
    inserted: String,
}

#[derive(Debug, Clone)]
struct EditGroup {
    ops: Vec<EditOp>,
    before_cursors: CursorSet,
    after_cursors: CursorSet,
}

enum StreamMsg {
    Chunk(String),
    Done(String),
    Err(String),
}

/// 编辑器多光标集合：保持按字节升序并自动去重，`primary` 为主光标位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorSet {
    offsets: Vec<usize>,
    primary: usize,
    anchor: Option<usize>,
}

impl Default for CursorSet {
    fn default() -> Self {
        Self::single(0)
    }
}

impl CursorSet {
    /// 构造仅含单光标的集合。
    pub fn single(offset: usize) -> Self {
        Self {
            offsets: vec![offset],
            primary: offset,
            anchor: None,
        }
    }

    pub fn primary(&self) -> usize {
        self.primary
    }

    pub fn all(&self) -> &[usize] {
        &self.offsets
    }

    pub fn set_single(&mut self, offset: usize) {
        self.offsets.clear();
        self.offsets.push(offset);
        self.anchor = None;
        self.primary = offset;
    }

    /// 选区保留起点，反向拖动或按 Shift 跨过起点也能继续选择。
    pub fn select(&mut self, anchor: usize, head: usize) {
        self.set_single(head);
        self.anchor = (anchor != head).then_some(anchor);
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        self.anchor
            .map(|a| a.min(self.primary)..a.max(self.primary))
    }

    pub fn move_to(&mut self, offset: usize, extend: bool) {
        if extend {
            self.select(self.anchor.unwrap_or(self.primary), offset);
        } else {
            self.set_single(offset);
        }
    }

    pub fn add(&mut self, offset: usize) {
        self.anchor = None;
        self.primary = offset;
        if !self.offsets.contains(&offset) {
            self.offsets.push(offset);
            self.offsets.sort_unstable();
        }
    }

    pub fn collapse_to_primary(&mut self) {
        let p = self.primary;
        self.set_single(p);
    }

    /// 在下一行同一列添加光标。
    pub fn add_cursor_below(&mut self, doc: &EditorDocument) {
        let anchor = *self.offsets.last().unwrap_or(&self.primary);
        let pos = doc.byte_to_pos(anchor);
        let next_line = (pos.line as usize + 1).min(doc.line_count().saturating_sub(1));
        if next_line == pos.line as usize {
            return;
        }
        let target = doc
            .pos_to_byte(TextPosition::new(next_line as u32, pos.column_utf16))
            .unwrap_or_else(|| doc.line_content_end_byte(next_line));
        self.add(target);
    }

    /// 在上一行同一列添加光标。
    pub fn add_cursor_above(&mut self, doc: &EditorDocument) {
        let anchor = *self.offsets.first().unwrap_or(&self.primary);
        let pos = doc.byte_to_pos(anchor);
        if pos.line == 0 {
            return;
        }
        let prev_line = (pos.line - 1) as usize;
        let target = doc
            .pos_to_byte(TextPosition::new(prev_line as u32, pos.column_utf16))
            .unwrap_or_else(|| doc.line_content_end_byte(prev_line));
        self.add(target);
    }

    fn normalize(&mut self, doc: &EditorDocument) {
        for off in &mut self.offsets {
            *off = doc.clamp_char_boundary(*off);
        }
        self.offsets.sort_unstable();
        self.offsets.dedup();
        if self.offsets.is_empty() {
            self.offsets.push(0);
        }
        self.primary = doc.clamp_char_boundary(self.primary);
        self.anchor = self
            .anchor
            .map(|a| doc.clamp_char_boundary(a))
            .filter(|a| *a != self.primary);
        if !self.offsets.contains(&self.primary) {
            self.primary = self.offsets[0];
        }
    }
}

/// Harnix 正式编辑器文档模型（封装 `crop::Rope`）。
pub struct EditorDocument {
    rope: Rope,
    revision: u64,
    structure_rev: u64,
    line_versions: HashMap<usize, u64>,
    undo_stack: Vec<EditGroup>,
    redo_stack: Vec<EditGroup>,
    encoding: TextEncoding,
    line_ending: LineEnding,
    disk_sha256: String,
    saved_depth: Option<usize>,
    stream_rx: Option<Receiver<StreamMsg>>,
    stream_done: bool,
    stream_error: Option<String>,
    total_file_bytes: usize,
    loaded_bytes: usize,
}

impl EditorDocument {
    /// 从内存字符串创建文档。
    pub fn from_text(text: &str) -> Self {
        let rope = Rope::from(text);
        let bytes = rope.byte_len();
        Self {
            rope,
            revision: 1,
            structure_rev: 1,
            line_versions: HashMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            encoding: TextEncoding::Utf8,
            line_ending: LineEnding::Lf,
            disk_sha256: String::new(),
            saved_depth: Some(0),
            stream_rx: None,
            stream_done: true,
            stream_error: None,
            total_file_bytes: bytes,
            loaded_bytes: bytes,
        }
    }

    /// 携带磁盘元数据从已解码文本构造文档。
    pub fn from_loaded_text(text: &str, meta: LoadedMeta) -> Self {
        let mut doc = Self::from_text(text);
        doc.encoding = meta.encoding;
        doc.line_ending = meta.line_ending;
        doc.disk_sha256 = meta.disk_sha256;
        doc.total_file_bytes = usize::try_from(meta.total_bytes).unwrap_or(usize::MAX);
        doc
    }

    /// 流式打开 UTF-8 大文件：先同步读入首屏 256 KiB，后台分块续拼并同步计算 SHA-256。
    pub fn open_streaming_utf8(path: &Path, meta: LoadedMeta) -> io::Result<Self> {
        let file = File::open(path)?;
        let total_file_bytes = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
        let mut reader = BufReader::with_capacity(STREAM_CHUNK_BYTES, file);
        let mut hasher = Sha256::new();

        let mut head_buf = vec![0u8; HEAD_SYNC_BYTES.min(total_file_bytes.max(1))];
        let mut head_read = 0usize;
        while head_read < head_buf.len() {
            let n = reader.read(&mut head_buf[head_read..])?;
            if n == 0 {
                break;
            }
            head_read += n;
        }
        head_buf.truncate(head_read);
        hasher.update(&head_buf);

        let (head_str, mut carry) = split_valid_utf8(&head_buf)?;
        let rope = Rope::from(head_str);
        let loaded_bytes = rope.byte_len();

        if head_read < HEAD_SYNC_BYTES && carry.is_empty() {
            let sha = finalize_sha256_hex(hasher);
            return Ok(Self {
                rope,
                revision: 1,
                structure_rev: 1,
                line_versions: HashMap::new(),
                undo_stack: Vec::new(),
                redo_stack: Vec::new(),
                encoding: meta.encoding,
                line_ending: meta.line_ending,
                disk_sha256: sha,
                saved_depth: Some(0),
                stream_rx: None,
                stream_done: true,
                stream_error: None,
                total_file_bytes,
                loaded_bytes,
            });
        }

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut raw = vec![0u8; STREAM_CHUNK_BYTES];
            loop {
                match reader.read(&mut raw) {
                    Ok(0) => {
                        if !carry.is_empty() {
                            match std::str::from_utf8(&carry) {
                                Ok(tail) => {
                                    let _ = tx.send(StreamMsg::Chunk(tail.to_owned()));
                                }
                                Err(e) => {
                                    let _ = tx.send(StreamMsg::Err(format!("尾部无效 UTF-8: {e}")));
                                    break;
                                }
                            }
                        }
                        let _ = tx.send(StreamMsg::Done(finalize_sha256_hex(hasher)));
                        break;
                    }
                    Ok(n) => {
                        hasher.update(&raw[..n]);
                        let mut combined = Vec::with_capacity(carry.len() + n);
                        combined.extend_from_slice(&carry);
                        combined.extend_from_slice(&raw[..n]);
                        match split_valid_utf8(&combined) {
                            Ok((valid, next_carry)) => {
                                carry = next_carry;
                                if !valid.is_empty()
                                    && tx.send(StreamMsg::Chunk(valid.to_owned())).is_err()
                                {
                                    break;
                                }
                            }
                            Err(msg) => {
                                let _ = tx.send(StreamMsg::Err(msg.to_string()));
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(StreamMsg::Err(e.to_string()));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            rope,
            revision: 1,
            structure_rev: 1,
            line_versions: HashMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            encoding: meta.encoding,
            line_ending: meta.line_ending,
            disk_sha256: meta.disk_sha256,
            saved_depth: Some(0),
            stream_rx: Some(rx),
            stream_done: false,
            stream_error: None,
            total_file_bytes,
            loaded_bytes,
        })
    }

    /// 吸收后台流式分块，单次严格限制在 6ms 以内。
    pub fn pump_stream(&mut self) -> bool {
        if self.stream_done {
            return false;
        }
        let Some(rx) = self.stream_rx.as_ref() else {
            self.stream_done = true;
            return false;
        };
        let deadline = Instant::now() + Duration::from_millis(PUMP_BUDGET_MS);
        let mut changed = false;
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(StreamMsg::Chunk(chunk)) => {
                    let tail = self.rope.byte_len();
                    self.rope.insert(tail, &chunk);
                    self.loaded_bytes += chunk.len();
                    self.revision += 1;
                    self.structure_rev += 1;
                    self.line_versions.clear();
                    changed = true;
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                Ok(StreamMsg::Done(sha)) => {
                    if self.disk_sha256.is_empty() {
                        self.disk_sha256 = sha;
                    }
                    finished = true;
                    changed = true;
                    break;
                }
                Ok(StreamMsg::Err(err)) => {
                    self.stream_error = Some(err);
                    finished = true;
                    changed = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.stream_done = true;
            self.stream_rx = None;
        }
        changed
    }

    pub fn is_stream_done(&self) -> bool {
        self.stream_done
    }

    pub fn stream_error(&self) -> Option<&str> {
        self.stream_error.as_deref()
    }

    pub fn loaded_bytes(&self) -> usize {
        self.loaded_bytes
    }

    pub fn total_file_bytes(&self) -> usize {
        self.total_file_bytes
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn structure_rev(&self) -> u64 {
        self.structure_rev
    }

    pub fn line_version(&self, line_idx: usize) -> u64 {
        self.line_versions.get(&line_idx).copied().unwrap_or(0)
    }

    pub fn byte_len(&self) -> usize {
        self.rope.byte_len()
    }

    pub fn is_dirty(&self) -> bool {
        self.saved_depth != Some(self.undo_stack.len())
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn disk_sha256(&self) -> &str {
        &self.disk_sha256
    }

    /// 写入期间又改过文本，磁盘版本已更新，当前内容仍需保存。
    pub fn update_disk_base(&mut self, sha: String) {
        self.disk_sha256 = sha;
        self.saved_depth = None;
    }

    pub fn mark_saved(&mut self, new_sha256: String) {
        self.disk_sha256 = new_sha256;
        self.saved_depth = Some(self.undo_stack.len());
    }

    /// 导出全文 UTF-8 字符串（仅用于小文件高亮/保存/统计，避免在超大文件热路径调用）。
    pub fn export_string(&self) -> String {
        self.rope.to_string()
    }

    /// 导出任意字节范围切片。
    pub fn slice_string(&self, range: Range<usize>) -> String {
        let start = self.clamp_char_boundary(range.start);
        let end = self.clamp_char_boundary(range.end).max(start);
        self.rope.byte_slice(start..end).to_string()
    }

    pub fn line_count(&self) -> usize {
        if self.rope.is_empty() {
            return 1;
        }
        let base = self.rope.line_len();
        if self.has_trailing_newline() {
            base + 1
        } else {
            base
        }
    }

    fn has_trailing_newline(&self) -> bool {
        let len = self.rope.byte_len();
        len > 0 && self.rope.byte(len - 1) == b'\n'
    }

    pub fn line_start_byte(&self, line_idx: usize) -> usize {
        if line_idx >= self.rope.line_len() {
            return self.rope.byte_len();
        }
        self.rope.byte_of_line(line_idx)
    }

    /// 返回指定行有效内容结尾的字节偏移（不含 `\n` 或成对 CRLF 的 `\r\n`）。
    pub fn line_content_end_byte(&self, line_idx: usize) -> usize {
        let count = self.line_count();
        if line_idx >= count {
            return self.rope.byte_len();
        }
        let line_start = self.line_start_byte(line_idx);
        let has_newline = line_idx + 1 < count;
        let raw_end = if has_newline {
            self.line_start_byte(line_idx + 1).saturating_sub(1)
        } else {
            self.rope.byte_len()
        };
        if has_newline && raw_end > line_start && self.rope.byte(raw_end - 1) == b'\r' {
            raw_end - 1
        } else {
            raw_end
        }
    }

    /// O(log N) 字节偏移 → `(line, column_utf16)`，语义与 `harnix_core::LineMap` 严格对齐。
    pub fn byte_to_pos(&self, byte_offset: usize) -> TextPosition {
        let off = self.clamp_char_boundary(byte_offset);
        let line = if self.has_trailing_newline() && off == self.rope.byte_len() {
            self.line_count() - 1
        } else {
            self.rope.line_of_byte(off)
        };
        let line_start = self.line_start_byte(line);
        let content_end = self.line_content_end_byte(line);
        let clamped_off = off.min(content_end);
        let total_u16_to_off = self.rope.utf16_code_unit_of_byte(clamped_off);
        let total_u16_to_start = self.rope.utf16_code_unit_of_byte(line_start);
        TextPosition::new(
            line as u32,
            total_u16_to_off.saturating_sub(total_u16_to_start) as u32,
        )
    }

    /// O(log N) `(line, column_utf16)` → 字节偏移；越界或落入代理对内部时返回 `None`。
    pub fn pos_to_byte(&self, pos: TextPosition) -> Option<usize> {
        let line = pos.line as usize;
        if line >= self.line_count() {
            return None;
        }
        let line_start = self.line_start_byte(line);
        let content_end = self.line_content_end_byte(line);
        let start_u16 = self.rope.utf16_code_unit_of_byte(line_start);
        let end_u16 = self.rope.utf16_code_unit_of_byte(content_end);
        let line_u16_len = end_u16.saturating_sub(start_u16);
        let col = pos.column_utf16 as usize;
        if col > line_u16_len {
            return None;
        }
        let target_u16 = start_u16 + col;
        let byte = self.rope.byte_of_utf16_code_unit(target_u16);
        if self.rope.utf16_code_unit_of_byte(byte) == target_u16 {
            Some(byte)
        } else {
            None
        }
    }

    /// 取指定行在 `[col_start, col_start + max_cols)` 字符窗口内的内容与该行有效总字节数。
    pub fn line_window_chars(
        &self,
        line_idx: usize,
        col_start: usize,
        max_cols: usize,
    ) -> (String, usize) {
        if line_idx >= self.rope.line_len() {
            return (String::new(), 0);
        }
        let line_start = self.line_start_byte(line_idx);
        let content_end = self.line_content_end_byte(line_idx);
        let line_byte_len = content_end.saturating_sub(line_start);
        if line_byte_len == 0 {
            return (String::new(), 0);
        }

        let slice = self.rope.byte_slice(line_start..content_end);
        let mut out = String::new();
        let mut chars = slice.chars();
        for _ in 0..col_start {
            if chars.next().is_none() {
                return (out, line_byte_len);
            }
        }
        for _ in 0..max_cols {
            let Some(ch) = chars.next() else {
                break;
            };
            out.push(ch);
        }
        (out, line_byte_len)
    }

    pub fn clamp_char_boundary(&self, byte_offset: usize) -> usize {
        let mut off = byte_offset.min(self.rope.byte_len());
        while off > 0 && !self.rope.is_char_boundary(off) {
            off -= 1;
        }
        off
    }

    pub fn prev_char_boundary(&self, byte_offset: usize) -> usize {
        let off = self.clamp_char_boundary(byte_offset);
        if off == 0 {
            return 0;
        }
        let mut prev = off - 1;
        while prev > 0 && !self.rope.is_char_boundary(prev) {
            prev -= 1;
        }
        prev
    }

    pub fn next_char_boundary(&self, byte_offset: usize) -> usize {
        let off = self.clamp_char_boundary(byte_offset);
        if off >= self.rope.byte_len() {
            return self.rope.byte_len();
        }
        let mut next = off + 1;
        while next < self.rope.byte_len() && !self.rope.is_char_boundary(next) {
            next += 1;
        }
        next
    }

    fn apply_raw_replace(&mut self, range: Range<usize>, inserted: &str) -> EditOp {
        let start = self.clamp_char_boundary(range.start);
        let end = self.clamp_char_boundary(range.end).max(start);
        let line_idx = self.byte_to_pos(start).line as usize;
        let deleted = self.rope.byte_slice(start..end).to_string();
        let crosses_lines = deleted.contains('\n') || inserted.contains('\n');
        self.rope.replace(start..end, inserted);
        self.revision += 1;
        if crosses_lines {
            self.structure_rev += 1;
            self.line_versions.clear();
        } else {
            let v = self.line_versions.entry(line_idx).or_insert(0);
            *v += 1;
        }
        EditOp {
            byte_offset: start,
            deleted,
            inserted: inserted.to_owned(),
        }
    }

    fn record_edit(&mut self, ops: Vec<EditOp>, before_cursors: CursorSet, after: &CursorSet) {
        // 撤销后另写内容，原保存点若在被截断的分支里就不能再命中。
        if self.saved_depth.is_some_and(|n| n > self.undo_stack.len()) {
            self.saved_depth = None;
        }
        self.undo_stack.push(EditGroup {
            ops,
            before_cursors,
            after_cursors: after.clone(),
        });
        self.redo_stack.clear();
    }

    fn replace_selection(&mut self, cursors: &mut CursorSet, text: &str) -> bool {
        let Some(range) = cursors.selection() else {
            return false;
        };
        self.replace_range(cursors, range, text)
    }

    /// 替换指定字节区间。撤销时恢复替换前的真实光标和选区。
    pub fn replace_range(
        &mut self,
        cursors: &mut CursorSet,
        range: Range<usize>,
        text: &str,
    ) -> bool {
        if range.start > range.end
            || range.end > self.byte_len()
            || self.clamp_char_boundary(range.start) != range.start
            || self.clamp_char_boundary(range.end) != range.end
        {
            return false;
        }
        let before = cursors.clone();
        let end = range.start + text.len();
        let op = self.apply_raw_replace(range, text);
        cursors.set_single(end);
        self.record_edit(vec![op], before, cursors);
        true
    }

    /// 一次应用同一版文档的多处修改。先检查全部区间，失败时不改文档。
    pub fn apply_edits(
        &mut self,
        cursors: &mut CursorSet,
        mut edits: Vec<(Range<usize>, String)>,
    ) -> Result<usize, &'static str> {
        edits.sort_by_key(|(r, _)| (r.start, r.end));
        let mut previous_end = 0;
        for (range, _) in &edits {
            if range.start < previous_end
                || range.start > range.end
                || range.end > self.byte_len()
                || self.clamp_char_boundary(range.start) != range.start
                || self.clamp_char_boundary(range.end) != range.end
            {
                return Err("修改区间重叠或超出文本边界");
            }
            previous_end = range.end;
        }
        let before = cursors.clone();
        let mut caret = before.primary();
        let mut ops = Vec::with_capacity(edits.len());
        for (range, text) in edits.into_iter().rev() {
            if self.slice_string(range.clone()) == text {
                continue;
            }
            if caret >= range.end {
                caret = caret - range.len() + text.len();
            } else if caret > range.start {
                caret = caret.min(range.start + text.len());
            }
            ops.push(self.apply_raw_replace(range, &text));
        }
        let count = ops.len();
        if count != 0 {
            cursors.set_single(self.clamp_char_boundary(caret));
            self.record_edit(ops, before, cursors);
        }
        Ok(count)
    }

    /// 在多光标各位置同时插入文本，整组入一次撤销记录。
    pub fn insert_at_cursors(&mut self, cursors: &mut CursorSet, text: &str) {
        cursors.normalize(self);
        if self.replace_selection(cursors, text) {
            return;
        }
        let before = cursors.clone();
        let mut ops = Vec::with_capacity(cursors.offsets.len());
        // 从后往前修改，前面光标偏移量不受后面改动影响。
        for &off in cursors.offsets.iter().rev() {
            ops.push(self.apply_raw_replace(off..off, text));
        }
        let delta = text.len();
        let mut new_offsets = Vec::with_capacity(before.offsets.len());
        let mut new_primary = cursors.primary;
        for (idx, old) in before.offsets.iter().copied().enumerate() {
            let shifted = old + (idx + 1) * delta;
            if old == cursors.primary {
                new_primary = shifted;
            }
            new_offsets.push(shifted);
        }
        cursors.offsets = new_offsets;
        cursors.primary = new_primary;
        cursors.normalize(self);
        self.record_edit(ops, before, cursors);
    }

    /// 多光标同时向前退格删除。
    pub fn backspace_at_cursors(&mut self, cursors: &mut CursorSet) {
        cursors.normalize(self);
        if self.replace_selection(cursors, "") {
            return;
        }
        let before = cursors.clone();
        let mut ops = Vec::new();
        let mut deleted_lens = vec![0usize; before.offsets.len()];

        for (idx, &off) in before.offsets.iter().enumerate().rev() {
            if off == 0 {
                continue;
            }
            let prev = self.prev_char_boundary(off);
            let op = self.apply_raw_replace(prev..off, "");
            deleted_lens[idx] = op.deleted.len();
            ops.push(op);
        }
        if ops.is_empty() {
            return;
        }

        let mut cumulative = 0usize;
        let mut new_offsets = Vec::with_capacity(before.offsets.len());
        let mut new_primary = cursors.primary;
        for (idx, old) in before.offsets.iter().copied().enumerate() {
            cumulative += deleted_lens[idx];
            let shifted = old.saturating_sub(cumulative);
            if old == cursors.primary {
                new_primary = shifted;
            }
            new_offsets.push(shifted);
        }
        cursors.offsets = new_offsets;
        cursors.primary = new_primary;
        cursors.normalize(self);
        self.record_edit(ops, before, cursors);
    }

    /// 多光标同时向后删除一个字符。
    pub fn delete_at_cursors(&mut self, cursors: &mut CursorSet) {
        cursors.normalize(self);
        if self.replace_selection(cursors, "") {
            return;
        }
        let before = cursors.clone();
        let mut ops = Vec::new();
        let mut deleted_lens = vec![0usize; before.offsets.len()];

        for (idx, &off) in before.offsets.iter().enumerate().rev() {
            if off >= self.rope.byte_len() {
                continue;
            }
            let next = self.next_char_boundary(off);
            let op = self.apply_raw_replace(off..next, "");
            deleted_lens[idx] = op.deleted.len();
            ops.push(op);
        }
        if ops.is_empty() {
            return;
        }

        let mut cumulative = 0usize;
        let mut new_offsets = Vec::with_capacity(before.offsets.len());
        let mut new_primary = cursors.primary;
        for (idx, old) in before.offsets.iter().copied().enumerate() {
            let shifted = old.saturating_sub(cumulative);
            cumulative += deleted_lens[idx];
            if old == cursors.primary {
                new_primary = shifted;
            }
            new_offsets.push(shifted);
        }
        cursors.offsets = new_offsets;
        cursors.primary = new_primary;
        cursors.normalize(self);
        self.record_edit(ops, before, cursors);
    }

    /// 撤销最近一次（单光标或多光标）编辑组。
    pub fn undo(&mut self, cursors: &mut CursorSet) -> bool {
        let Some(group) = self.undo_stack.pop() else {
            return false;
        };
        // `ops` 当初按高字节向低字节推进；撤销时反序执行即可严格对齐原字节偏移。
        for op in group.ops.iter().rev() {
            let end = op.byte_offset + op.inserted.len();
            self.apply_raw_replace(op.byte_offset..end, &op.deleted);
        }
        *cursors = group.before_cursors.clone();
        cursors.normalize(self);
        self.redo_stack.push(group);
        true
    }

    /// 重做最近撤销的编辑组。
    pub fn redo(&mut self, cursors: &mut CursorSet) -> bool {
        let Some(group) = self.redo_stack.pop() else {
            return false;
        };
        for op in &group.ops {
            let end = op.byte_offset + op.deleted.len();
            self.apply_raw_replace(op.byte_offset..end, &op.inserted);
        }
        *cursors = group.after_cursors.clone();
        cursors.normalize(self);
        self.undo_stack.push(group);
        true
    }

    /// 查找光标处成对括号位置（`()` / `[]` / `{}`）。
    pub fn find_matching_bracket(&self, cursor_byte: usize) -> Option<usize> {
        let len = self.rope.byte_len();
        if len == 0 {
            return None;
        }
        let probe = cursor_byte.min(len.saturating_sub(1));
        let b = self.rope.byte(probe);
        let (target, forward) = match b {
            b'(' => (b')', true),
            b'[' => (b']', true),
            b'{' => (b'}', true),
            b')' => (b'(', false),
            b']' => (b'[', false),
            b'}' => (b'{', false),
            _ => return None,
        };

        let mut depth = 0isize;
        let scan_limit = 64 * 1024;
        if forward {
            let end = (probe + scan_limit).min(len);
            for idx in probe..end {
                let ch = self.rope.byte(idx);
                if ch == b {
                    depth += 1;
                } else if ch == target {
                    depth -= 1;
                    if depth == 0 {
                        return Some(idx);
                    }
                }
            }
        } else {
            let start = probe.saturating_sub(scan_limit);
            for idx in (start..=probe).rev() {
                let ch = self.rope.byte(idx);
                if ch == b {
                    depth += 1;
                } else if ch == target {
                    depth -= 1;
                    if depth == 0 {
                        return Some(idx);
                    }
                }
            }
        }
        None
    }

    /// 在文档中查找所有匹配区间（FR-A17/M1 查找替换支持）。
    pub fn find_all(&self, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
        if query.is_empty() || self.rope.byte_len() > 8 * 1024 * 1024 {
            return Vec::new();
        }
        let full = self.export_string();
        if case_sensitive {
            full.match_indices(query)
                .map(|(start, m)| start..start + m.len())
                .collect()
        } else {
            let lower_q = query.to_lowercase();
            if lower_q.is_empty() {
                return Vec::new();
            }
            // 对常见文本按行检索并保持 UTF-8 原偏移。
            let mut results = Vec::new();
            let mut offset = 0usize;
            for line in full.split_inclusive('\n') {
                let lower_line = line.to_lowercase();
                if lower_line.len() == line.len() {
                    for (idx, m) in lower_line.match_indices(&lower_q) {
                        results.push((offset + idx)..(offset + idx + m.len()));
                    }
                } else {
                    for (idx, m) in line.match_indices(query) {
                        results.push((offset + idx)..(offset + idx + m.len()));
                    }
                }
                offset += line.len();
            }
            results
        }
    }

    /// 替换所有匹配项并记录一次撤销组。
    pub fn replace_all(
        &mut self,
        query: &str,
        replacement: &str,
        case_sensitive: bool,
        cursors: &mut CursorSet,
    ) -> usize {
        let matches = self.find_all(query, case_sensitive);
        let count = matches.len();
        if count == 0 {
            return 0;
        }
        cursors.normalize(self);
        let before = cursors.clone();
        let mut ops = Vec::with_capacity(count);
        for range in matches.into_iter().rev() {
            ops.push(self.apply_raw_replace(range, replacement));
        }
        cursors.set_single(self.clamp_char_boundary(cursors.primary));
        self.record_edit(ops, before, cursors);
        count
    }
}

fn split_valid_utf8(bytes: &[u8]) -> io::Result<(&str, Vec<u8>)> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok((s, Vec::new())),
        Err(err) => {
            let valid_up_to = err.valid_up_to();
            if let Some(bad_len) = err.error_len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("offset {valid_up_to} invalid utf8 len={bad_len}"),
                ));
            }
            let valid = std::str::from_utf8(&bytes[..valid_up_to]).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("utf8 split fail: {e}"))
            })?;
            Ok((valid, bytes[valid_up_to..].to_vec()))
        }
    }
}

fn finalize_sha256_hex(hasher: Sha256) -> String {
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}
