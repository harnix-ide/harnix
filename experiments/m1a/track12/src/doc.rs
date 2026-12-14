//! 文档模型：基于 `crop::Rope` 的分块与后台流式加载、O(log N) 摘要坐标换算、增量编辑与撤销栈。
//! 公共接口全部使用 Harnix 自有类型（不暴露 `crop` 类型）。

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crop::Rope;

/// 首屏同步预读字节上限（256 KiB：只读可见区前面足够多的数据，让打开瞬间可用）。
const HEAD_SYNC_BYTES: usize = 256 * 1024;
/// 后台流式读入的单块大小（512 KiB：让主线程每次合并耗时极短，不触发 >250ms 停滞）。
const STREAM_CHUNK_BYTES: usize = 512 * 1024;
/// 主线程单次 tick 合并块的时间预算（6ms，远低于 16ms 帧预算和 250ms 心跳停滞红线）。
const PUMP_BUDGET_MS: u64 = 6;

/// 自有位置类型：0-based 行号 + UTF-16 列（与 `harnix-core` 契约同构）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocPos {
    pub line: usize,
    pub column_utf16: usize,
}

#[derive(Debug, Clone)]
struct EditRecord {
    byte_offset: usize,
    deleted: String,
    inserted: String,
}

enum StreamMsg {
    Chunk(String),
    Done,
    Err(String),
}

pub struct Document {
    rope: Rope,
    revision: u64,
    structure_rev: u64,
    line_versions: HashMap<usize, u64>,
    undo_stack: Vec<EditRecord>,
    redo_stack: Vec<EditRecord>,
    stream_rx: Option<Receiver<StreamMsg>>,
    stream_done: bool,
    stream_error: Option<String>,
    total_file_bytes: usize,
    loaded_bytes: usize,
}

impl Document {
    /// 流式打开大文件：先同步读取前 256 KiB 建好初始 Rope 立即出首屏，剩余部分后台按块读入。
    pub fn open_streaming(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let total_file_bytes = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
        let mut reader = BufReader::with_capacity(STREAM_CHUNK_BYTES, file);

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

        // 切到最后一个合法 UTF-8 字符边界，余下几个字节交给后台首块续拼。
        let (head_str, mut carry) = split_valid_utf8(&head_buf)?;
        let rope = Rope::from(head_str);
        let loaded_bytes = rope.byte_len();

        // 如果已经读完且没有残留字节，直接完成，不再起后台线程。
        if head_read < HEAD_SYNC_BYTES && carry.is_empty() {
            return Ok(Self {
                rope,
                revision: 1,
                structure_rev: 1,
                line_versions: HashMap::new(),
                undo_stack: Vec::new(),
                redo_stack: Vec::new(),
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
                                    let _ = tx.send(StreamMsg::Err(format!(
                                        "文件尾部存在无效 UTF-8 字节: {e}"
                                    )));
                                    break;
                                }
                            }
                        }
                        let _ = tx.send(StreamMsg::Done);
                        break;
                    }
                    Ok(n) => {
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
            stream_rx: Some(rx),
            stream_done: false,
            stream_error: None,
            total_file_bytes,
            loaded_bytes,
        })
    }

    /// 主线程在每帧或轮询中增量吸收后台分块，单次调用严格受 `PUMP_BUDGET_MS` 限制。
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
                Ok(StreamMsg::Done) => {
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

    /// 与 `harnix-core` 一致的行计数：文档至少 1 行；末尾有 `\n` 时多算最后一行空行。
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

    /// 取指定行（不含换行符）在指定字符列窗口 `[col_start, col_start + max_cols)` 内的切片，
    /// 直接走 `crop` B-tree 区间切片，确保 5MB 单行绝不整行拷贝。
    pub fn line_window_chars(&self, line_idx: usize, col_start: usize, max_cols: usize) -> (String, usize) {
        let total = self.line_count();
        if line_idx >= total {
            return (String::new(), 0);
        }
        if self.has_trailing_newline() && line_idx == total - 1 {
            return (String::new(), 0);
        }
        let line = self.rope.line(line_idx);
        let line_byte_len = line.byte_len();
        if line_byte_len == 0 {
            return (String::new(), 0);
        }

        // 仅遍历从 col_start 到 col_start + max_cols 的字符，对超长行（如 5MB 单行）
        // 在列偏移较小处仅读几十字节；若横向滚动到很深的位置也只取目标窗口。
        // 注意：若单行非常长且 col_start 很大，先按字节粗跳或 chars().skip 仍按需改进，
        // 这里至少把分配严格限制在可见窗口 `max_cols` 字符以内。
        let mut out = String::new();
        let mut chars = line.chars();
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

    /// 返回行首字节偏移（O(log N) B-tree 摘要计算）。
    pub fn line_start_byte(&self, line_idx: usize) -> usize {
        let total = self.line_count();
        if line_idx >= total {
            return self.rope.byte_len();
        }
        if self.has_trailing_newline() && line_idx == total - 1 {
            return self.rope.byte_len();
        }
        self.rope.byte_of_line(line_idx)
    }

    /// O(log N) 字节偏移 → (行, UTF-16 列) 换算，绝不线性扫描全文。
    pub fn byte_to_pos(&self, byte_offset: usize) -> DocPos {
        let mut off = byte_offset.min(self.rope.byte_len());
        while off > 0 && !self.rope.is_char_boundary(off) {
            off -= 1;
        }
        let line = if self.has_trailing_newline() && off == self.rope.byte_len() {
            self.line_count() - 1
        } else {
            self.rope.line_of_byte(off)
        };
        let line_start = self.line_start_byte(line);
        let total_u16_to_off = self.rope.utf16_code_unit_of_byte(off);
        let total_u16_to_start = self.rope.utf16_code_unit_of_byte(line_start);
        DocPos {
            line,
            column_utf16: total_u16_to_off.saturating_sub(total_u16_to_start),
        }
    }

    /// O(log N) (行, UTF-16 列) → 字节偏移换算，绝不线性扫描全文。
    pub fn pos_to_byte(&self, pos: DocPos) -> Option<usize> {
        if pos.line >= self.line_count() {
            return None;
        }
        let line_start = self.line_start_byte(pos.line);
        let start_u16 = self.rope.utf16_code_unit_of_byte(line_start);
        let target_u16 = start_u16 + pos.column_utf16;
        if target_u16 > self.rope.utf16_len() {
            return None;
        }
        let byte = self.rope.byte_of_utf16_code_unit(target_u16);
        Some(byte)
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

    pub fn replace(&mut self, range: Range<usize>, inserted: &str) -> Range<usize> {
        let start = self.clamp_char_boundary(range.start);
        let end = self.clamp_char_boundary(range.end).max(start);
        let line_idx = self.byte_to_pos(start).line;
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
        self.redo_stack.clear();
        self.undo_stack.push(EditRecord {
            byte_offset: start,
            deleted,
            inserted: inserted.to_owned(),
        });
        let new_end = start + inserted.len();
        start..new_end
    }

    pub fn insert(&mut self, byte_offset: usize, text: &str) -> usize {
        let res = self.replace(byte_offset..byte_offset, text);
        res.end
    }

    pub fn delete(&mut self, range: Range<usize>) -> usize {
        let res = self.replace(range, "");
        res.start
    }

    pub fn undo(&mut self) -> Option<usize> {
        let rec = self.undo_stack.pop()?;
        let end = rec.byte_offset + rec.inserted.len();
        if end <= self.rope.byte_len() {
            let line_idx = self.byte_to_pos(rec.byte_offset).line;
            let crosses_lines = rec.inserted.contains('\n') || rec.deleted.contains('\n');
            self.rope.replace(rec.byte_offset..end, &rec.deleted);
            self.revision += 1;
            if crosses_lines {
                self.structure_rev += 1;
                self.line_versions.clear();
            } else {
                let v = self.line_versions.entry(line_idx).or_insert(0);
                *v += 1;
            }
            let caret = rec.byte_offset + rec.deleted.len();
            self.redo_stack.push(rec);
            Some(caret)
        } else {
            None
        }
    }

    pub fn redo(&mut self) -> Option<usize> {
        let rec = self.redo_stack.pop()?;
        let end = rec.byte_offset + rec.deleted.len();
        if end <= self.rope.byte_len() {
            let line_idx = self.byte_to_pos(rec.byte_offset).line;
            let crosses_lines = rec.inserted.contains('\n') || rec.deleted.contains('\n');
            self.rope.replace(rec.byte_offset..end, &rec.inserted);
            self.revision += 1;
            if crosses_lines {
                self.structure_rev += 1;
                self.line_versions.clear();
            } else {
                let v = self.line_versions.entry(line_idx).or_insert(0);
                *v += 1;
            }
            let caret = rec.byte_offset + rec.inserted.len();
            self.undo_stack.push(rec);
            Some(caret)
        } else {
            None
        }
    }
}

fn split_valid_utf8(bytes: &[u8]) -> io::Result<(&str, Vec<u8>)> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok((s, Vec::new())),
        Err(err) => {
            let valid_len = err.valid_up_to();
            if err.error_len().is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("字节偏移 {valid_len} 处发现非 UTF-8 数据"),
                ));
            }
            let valid = std::str::from_utf8(&bytes[..valid_len])
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok((valid, bytes[valid_len..].to_vec()))
        }
    }
}
