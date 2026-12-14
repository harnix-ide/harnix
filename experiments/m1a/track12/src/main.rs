//! M-1a 第 1 轨（rune + rune-edit IME）与第 2 轨（全规格大文件编辑器内核）合并原型。
//!
//! 用法：
//!   harnix-track12-spike --bench <corpus_dir>   运行 Track 2 全规格自动化探针并打印原始数据
//!   harnix-track12-spike --open <file>          打开真实 rune 窗口进行 Track 1 CJK IME 与交互测试

mod doc;
mod ime_adapter;
mod layout;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rune::text::{TextHighlight, TextSystem, advance};
use rune::{
    App, AppSpec, Color, Cx, El, Env, GrowthSpec, Ime, Key, KeyEvent, PresentedOutcome, Runtime,
    ScrollSpec, TextEdit, TextStyle, Tx, col, el, memo, rich, row, text, text_input,
};

use doc::{DocPos, Document};
use ime_adapter::{HarnixImeEvent, PreeditState};
use layout::{LINE_HEIGHT, OVERSCAN_LINES, VISIBLE_COLS, ViewportLayoutCache};

const BG: Color = Color { r: 0.08, g: 0.09, b: 0.11, a: 1.0 };
const PANEL_BG: Color = Color { r: 0.12, g: 0.14, b: 0.17, a: 1.0 };
const BORDER: Color = Color { r: 0.25, g: 0.28, b: 0.34, a: 1.0 };
const FG: Color = Color { r: 0.90, g: 0.92, b: 0.95, a: 1.0 };
const MUTED: Color = Color { r: 0.56, g: 0.60, b: 0.68, a: 1.0 };
const ACCENT: Color = Color { r: 0.36, g: 0.68, b: 1.0, a: 1.0 };
const CLAUSE_BG: Color = Color { r: 0.96, g: 0.74, b: 0.32, a: 1.0 };
const CURSOR_LINE_BG: Color = Color { r: 0.16, g: 0.19, b: 0.24, a: 1.0 };

struct EditorApp {
    file_path: String,
    doc: Document,
    extra_docs: Vec<Document>,
    layout: ViewportLayoutCache,
    caret_byte: usize,
    preedit: PreeditState,
    search: TextEdit,
    last_ime_status: String,
    last_frame_us: u64,
    scroll_pending_line: Option<usize>,
    proc_start: Instant,
    measure_startup: bool,
    startup_armed: bool,
    measure_idle_hold_ms: Option<u64>,
    idle_ready_at: Option<Instant>,
}

impl EditorApp {
    fn from_path(path: &Path, proc_start: Instant) -> std::io::Result<Self> {
        let doc = Document::open_streaming(path)?;
        Ok(Self {
            file_path: path.display().to_string(),
            doc,
            extra_docs: Vec::new(),
            layout: ViewportLayoutCache::default(),
            caret_byte: 0,
            preedit: PreeditState::default(),
            search: TextEdit::new(""),
            last_ime_status: "就绪（点击下方代码区输入）".to_owned(),
            last_frame_us: 0,
            scroll_pending_line: None,
            proc_start,
            measure_startup: false,
            startup_armed: false,
            measure_idle_hold_ms: None,
            idle_ready_at: None,
        })
    }

    fn caret_pos(&self) -> DocPos {
        self.doc.byte_to_pos(self.caret_byte)
    }

    fn sync_horizontal_window(&mut self) {
        let pos = self.caret_pos();
        let line_start = self.doc.line_start_byte(pos.line);
        let (window_sample, _) = self.doc.line_window_chars(pos.line, 0, usize::MAX.min(4096));
        let byte_in_line = self.caret_byte.saturating_sub(line_start).min(window_sample.len());
        let approx_col = window_sample
            .get(..byte_in_line)
            .map_or(pos.column_utf16, |s| s.chars().count());
        let cur_col = self.layout.scroll_col();
        if approx_col < cur_col {
            self.layout.set_scroll_col(approx_col.saturating_sub(8));
        } else if approx_col >= cur_col + VISIBLE_COLS.saturating_sub(16) {
            self.layout
                .set_scroll_col(approx_col.saturating_sub(VISIBLE_COLS / 2));
        }
    }

    fn ensure_caret_visible(&mut self, tx: &mut Tx) {
        let pos = self.caret_pos();
        let target_y = (pos.line as f32 * LINE_HEIGHT - 160.0).max(0.0);
        tx.scroll_to_y("editor-viewport", target_y);
        self.sync_horizontal_window();
    }
}

fn editor_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(LINE_HEIGHT)
}

fn ui_style() -> TextStyle {
    TextStyle::new(12.0, 400.0).lh(18.0)
}

fn view(s: &EditorApp, _: &mut Cx<EditorApp>) -> El {
    let t0 = Instant::now();
    let caret = s.caret_pos();
    let total_lines = s.doc.line_count();
    let loaded = s.doc.loaded_bytes();
    let total_bytes = s.doc.total_file_bytes().max(loaded);
    let stream_tag = if s.doc.is_stream_done() {
        "全量就绪".to_owned()
    } else {
        format!(
            "后台流式加载 {:.1}/{:.1} MiB",
            loaded as f64 / (1024.0 * 1024.0),
            total_bytes as f64 / (1024.0 * 1024.0)
        )
    };
    let hl_tag = if ViewportLayoutCache::is_highlight_degraded(&s.doc, 0) {
        "高亮: 已降级(大文件)"
    } else {
        "高亮: 可见区增量"
    };

    let editor_has_ime = !s.search.focused;
    let search_box = el()
        .key("search-box")
        .w(280.0)
        .h(28.0)
        .px(8.0)
        .radius(6.0)
        .fill(BG)
        .border(1.0, BORDER)
        .center_y()
        .child(
            text_input(&s.search, ui_style())
                .key("search-input")
                .label("搜索框（差分归因对照）")
                .color(FG)
                .on_edit(|s: &mut EditorApp| &mut s.search),
        );

    let focus_btn = el()
        .key("focus-editor-btn")
        .px(10.0)
        .py(4.0)
        .radius(6.0)
        .fill(if editor_has_ime { ACCENT.alpha(0.25) } else { BG })
        .border(1.0, if editor_has_ime { ACCENT } else { BORDER })
        .on_press(|s: &mut EditorApp, tx: &mut Tx| {
            s.search.focused = false;
            tx.blur();
            s.last_ime_status = "焦点已切回自绘编辑器（IME 激活）".to_owned();
        })
        .child(
            text(if editor_has_ime { "编辑器焦点中" } else { "切回编辑器" })
                .font(ui_style())
                .color(FG),
        );

    let toolbar = row()
        .key("toolbar")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .fill(PANEL_BG)
        .border(1.0, BORDER)
        .child(text("Track 1+2 原型").font(ui_style()).color(ACCENT))
        .child(search_box)
        .child(focus_btn)
        .child(
            text(format!(
                "{} | {}行 | Ln {}, Col {} | {} | {} | IME: {}",
                s.file_path,
                total_lines,
                caret.line + 1,
                caret.column_utf16 + 1,
                stream_tag,
                hl_tag,
                s.last_ime_status
            ))
            .font(ui_style())
            .color(MUTED)
            .grow(1.0)
            .shrink()
            .truncate(),
        );

    let structure_rev = s.doc.structure_rev();
    let scroll_col = s.layout.scroll_col();
    let preedit_active = s.preedit.is_active();
    let caret_line = caret.line;
    let caret_byte = s.caret_byte;
    let preedit = s.preedit.clone();

    let rows_list = col()
        .key("editor-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            total_lines,
            LINE_HEIGHT,
            |_s: &EditorApp, i, emit| {
                let mut buf = [b'l', b'-', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                let mut n = i;
                let mut pos = buf.len();
                if n == 0 {
                    pos -= 1;
                    buf[pos] = b'0';
                } else {
                    while n > 0 {
                        pos -= 1;
                        buf[pos] = b'0' + (n % 10) as u8;
                        n /= 10;
                    }
                }
                pos -= 2;
                buf[pos] = b'l';
                buf[pos + 1] = b'-';
                let s = std::str::from_utf8(&buf[pos..]).unwrap_or("l-0");
                emit(s);
            },
            move |s: &EditorApp, i| {
                build_editor_row(
                    s,
                    i,
                    caret_line,
                    caret_byte,
                    scroll_col,
                    editor_has_ime,
                    preedit_active,
                    &preedit,
                )
            },
        )
        .virtual_rows_version((structure_rev, s.doc.line_version(caret_line), scroll_col, caret_line, caret_byte, editor_has_ime, s.preedit.active_events));

    let viewport = col()
        .key("editor-viewport")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_press(|s: &mut EditorApp, tx: &mut Tx| {
            s.search.focused = false;
            tx.blur();
            s.last_ime_status = "已聚焦编辑器视口".to_owned();
        })
        .child(rows_list);

    let _elapsed = t0.elapsed();
    col()
        .key("root")
        .w_full()
        .h_full()
        .fill(BG)
        .child(toolbar)
        .child(viewport)
}

#[allow(clippy::too_many_arguments)]
fn build_editor_row(
    s: &EditorApp,
    line_idx: usize,
    caret_line: usize,
    caret_byte: usize,
    scroll_col: usize,
    editor_has_ime: bool,
    preedit_active: bool,
    preedit: &PreeditState,
) -> El {
    let is_caret_line = line_idx == caret_line;
    let structure_rev = s.doc.structure_rev();
    let line_ver = s.doc.line_version(line_idx);
    let caret_key = if is_caret_line {
        (caret_byte, editor_has_ime, preedit_active, preedit.active_events)
    } else {
        (0, false, false, 0)
    };
    let memo_ver = (structure_rev, line_ver, scroll_col, is_caret_line, caret_key);

    memo(format!("row-memo-{line_idx}"), memo_ver, move || {
        let (mut visible_text, line_bytes) =
            s.doc.line_window_chars(line_idx, scroll_col, VISIBLE_COLS);
        let line_num = format!("{:>6} ", line_idx + 1);

        let content_el = if is_caret_line {
            let line_start = s.doc.line_start_byte(line_idx);
            let rel_caret_bytes = caret_byte.saturating_sub(line_start);
            // 换算成当前可见窗口内的字节偏移，保证组合态定位和字符插入点精准对齐。
            let prefix_bytes_before_window = if scroll_col == 0 {
                0
            } else {
                let (full_prefix, _) = s.doc.line_window_chars(line_idx, 0, scroll_col);
                full_prefix.len()
            };
            let col_in_window_bytes = rel_caret_bytes
                .saturating_sub(prefix_bytes_before_window)
                .min(visible_text.len());

            if preedit_active {
                let (composed, spans, caret_offset_in_composed) = preedit.compose_visible_line(
                    &visible_text,
                    col_in_window_bytes,
                    FG,
                    ACCENT,
                    CLAUSE_BG,
                );
                let caret_byte_in_text = caret_offset_in_composed.min(composed.len());
                let caret_x = composed
                    .get(..caret_byte_in_text)
                    .map_or(0.0, |p| advance(p, editor_style()));

                let mut caret_anchor = el()
                    .key("editor-ime-caret")
                    .size(2.0, LINE_HEIGHT - 2.0)
                    .absolute(caret_x, 1.0);
                if editor_has_ime {
                    caret_anchor = caret_anchor.ime_cursor();
                }

                let text_el = rich(composed, spans)
                    .font(editor_style())
                    .color(FG)
                    .text_highlight(
                        TextHighlight::caret(caret_byte_in_text, ACCENT).caret_width(2.0),
                    );

                el()
                    .key("caret-line-box")
                    .grow(1.0)
                    .h(LINE_HEIGHT)
                    .child(text_el)
                    .child(caret_anchor)
            } else {
                let caret_byte_in_text = col_in_window_bytes.min(visible_text.len());
                let caret_x = visible_text
                    .get(..caret_byte_in_text)
                    .map_or(0.0, |p| advance(p, editor_style()));

                let mut caret_anchor = el()
                    .key("editor-caret")
                    .size(2.0, LINE_HEIGHT - 2.0)
                    .absolute(caret_x, 1.0);
                if editor_has_ime {
                    caret_anchor = caret_anchor.ime_cursor();
                }

                if line_bytes > 10 * 1024 {
                    visible_text.push_str("  ...[超长行横向裁剪]");
                }
                let caret_color = if editor_has_ime { ACCENT } else { MUTED };
                let text_el = text(visible_text)
                    .font(editor_style())
                    .color(FG)
                    .text_highlight(
                        TextHighlight::caret(caret_byte_in_text, caret_color).caret_width(2.0),
                    );

                el()
                    .key("caret-line-box")
                    .grow(1.0)
                    .h(LINE_HEIGHT)
                    .child(text_el)
                    .child(caret_anchor)
            }
        } else {
            if line_bytes > 10 * 1024 {
                visible_text.push_str("  ...[超长行横向裁剪]");
            }
            text(visible_text)
                .font(editor_style())
                .color(FG)
                .grow(1.0)
        };

        row()
            .w_full()
            .h(LINE_HEIGHT)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .fill(if is_caret_line { CURSOR_LINE_BG } else { BG })
            .child(text(line_num).font(editor_style()).color(MUTED))
            .child(content_el)
    })
}

fn current_rss_kb() -> u64 {
    let pid = std::process::id().to_string();
    let Ok(out) = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output() else {
        return 0;
    };
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_files_recursive(&p, out);
        } else if p.is_file() {
            out.push(p);
        }
    }
}

fn load_three_dir_corpus(dir1: &Path, file2: &Path, dir3: &Path) -> (Document, Vec<Document>) {
    let mut main_doc = Document::open_streaming(file2).expect("open primary corpus file");
    while !main_doc.is_stream_done() {
        let _ = main_doc.pump_stream();
        thread::sleep(Duration::from_millis(1));
    }

    let mut extra_paths = Vec::new();
    collect_files_recursive(dir1, &mut extra_paths);
    collect_files_recursive(dir3, &mut extra_paths);

    let mut extra_docs = Vec::with_capacity(extra_paths.len());
    for p in extra_paths {
        if let Ok(mut d) = Document::open_streaming(&p) {
            while !d.is_stream_done() {
                let _ = d.pump_stream();
                thread::sleep(Duration::from_millis(1));
            }
            extra_docs.push(d);
        }
    }
    (main_doc, extra_docs)
}

fn summarize_corpus(main_doc: &Document, extra_docs: &[Document]) -> (usize, usize, usize) {
    let files = 1usize + extra_docs.len();
    let mut lines = main_doc.line_count();
    let mut bytes = main_doc.byte_len();
    for d in extra_docs {
        lines += d.line_count();
        bytes += d.byte_len();
    }
    (files, lines, bytes)
}

fn arm_startup_probe(tx: &mut Tx, attempt: u32) {
    tx.after_presented::<EditorApp>(move |app, outcome, tx| {
        if matches!(outcome, PresentedOutcome::Presented(_)) || attempt >= 8 {
            let ms = app.proc_start.elapsed().as_secs_f64() * 1000.0;
            let rss_kb = current_rss_kb();
            println!("STARTUP_MS={ms:.2} RSS_KB={rss_kb} ATTEMPT={attempt} OUTCOME={outcome:?}");
            std::process::exit(0);
        }
        arm_startup_probe(tx, attempt + 1);
    });
}

fn poll_app(s: &mut EditorApp, _t: f64, tx: &mut Tx) -> bool {
    let mut changed = s.doc.pump_stream();
    if let Some(target_line) = s.scroll_pending_line.take() {
        tx.scroll_to_y("editor-viewport", target_line as f32 * LINE_HEIGHT);
        changed = true;
    }

    if s.measure_startup && !s.startup_armed {
        s.startup_armed = true;
        arm_startup_probe(tx, 1);
        return true;
    }

    if let Some(hold_ms) = s.measure_idle_hold_ms {
        if s.doc.is_stream_done() {
            if let Some(ready_at) = s.idle_ready_at {
                if ready_at.elapsed() >= Duration::from_millis(hold_ms) {
                    let (files, lines, bytes) = summarize_corpus(&s.doc, &s.extra_docs);
                    let rss_kb = current_rss_kb();
                    println!(
                        "IDLE_CLIENT_RSS_KB={rss_kb} FILES={files} LINES={lines} BYTES={bytes}"
                    );
                    std::process::exit(0);
                }
                tx.wake_after(Duration::from_millis(100));
            } else {
                s.idle_ready_at = Some(Instant::now());
                tx.after_presented::<EditorApp>(|_app, _outcome, _tx| {});
                tx.wake_after(Duration::from_millis(hold_ms));
                changed = true;
            }
        } else {
            tx.wake_after(Duration::from_millis(20));
        }
    }

    changed
}

fn on_key(s: &mut EditorApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.search.focused {
        return false;
    }

    let t0 = Instant::now();
    let handled = match &ev.key {
        Key::Command('z') if ev.mods.shift => {
            if let Some(pos) = s.doc.redo() {
                s.caret_byte = pos;
                s.layout.invalidate_from(0);
                s.ensure_caret_visible(tx);
            }
            true
        }
        Key::Command('z') => {
            if let Some(pos) = s.doc.undo() {
                s.caret_byte = pos;
                s.layout.invalidate_from(0);
                s.ensure_caret_visible(tx);
            }
            true
        }
        Key::Text(txt) if !ev.mods.cmd && !ev.mods.ctrl => {
            let line = s.caret_pos().line;
            s.caret_byte = s.doc.insert(s.caret_byte, txt);
            s.layout.invalidate_lines(line, line);
            s.ensure_caret_visible(tx);
            true
        }
        Key::Enter => {
            let line = s.caret_pos().line;
            s.caret_byte = s.doc.insert(s.caret_byte, "\n");
            s.layout.invalidate_from(line);
            s.ensure_caret_visible(tx);
            true
        }
        Key::Backspace => {
            if s.caret_byte > 0 {
                let line = s.caret_pos().line;
                let prev = s.doc.prev_char_boundary(s.caret_byte);
                s.caret_byte = s.doc.delete(prev..s.caret_byte);
                s.layout.invalidate_from(line.saturating_sub(1));
                s.ensure_caret_visible(tx);
            }
            true
        }
        Key::Delete => {
            if s.caret_byte < s.doc.byte_len() {
                let line = s.caret_pos().line;
                let next = s.doc.next_char_boundary(s.caret_byte);
                s.caret_byte = s.doc.delete(s.caret_byte..next);
                s.layout.invalidate_from(line);
                s.ensure_caret_visible(tx);
            }
            true
        }
        Key::Left => {
            s.caret_byte = s.doc.prev_char_boundary(s.caret_byte);
            s.ensure_caret_visible(tx);
            true
        }
        Key::Right => {
            s.caret_byte = s.doc.next_char_boundary(s.caret_byte);
            s.ensure_caret_visible(tx);
            true
        }
        Key::Up => {
            let pos = s.caret_pos();
            if pos.line > 0 {
                let target = DocPos {
                    line: pos.line - 1,
                    column_utf16: pos.column_utf16,
                };
                if let Some(b) = s.doc.pos_to_byte(target) {
                    s.caret_byte = b;
                } else {
                    s.caret_byte = s.doc.line_start_byte(pos.line - 1);
                }
                s.ensure_caret_visible(tx);
            }
            true
        }
        Key::Down => {
            let pos = s.caret_pos();
            if pos.line + 1 < s.doc.line_count() {
                let target = DocPos {
                    line: pos.line + 1,
                    column_utf16: pos.column_utf16,
                };
                if let Some(b) = s.doc.pos_to_byte(target) {
                    s.caret_byte = b;
                } else {
                    s.caret_byte = s.doc.line_start_byte(pos.line + 1);
                }
                s.ensure_caret_visible(tx);
            }
            true
        }
        Key::Home => {
            let line = s.caret_pos().line;
            s.caret_byte = s.doc.line_start_byte(line);
            s.ensure_caret_visible(tx);
            true
        }
        Key::PageDown => {
            let pos = s.caret_pos();
            let target_line = (pos.line + 30).min(s.doc.line_count().saturating_sub(1));
            s.caret_byte = s.doc.line_start_byte(target_line);
            s.ensure_caret_visible(tx);
            true
        }
        Key::PageUp => {
            let pos = s.caret_pos();
            let target_line = pos.line.saturating_sub(30);
            s.caret_byte = s.doc.line_start_byte(target_line);
            s.ensure_caret_visible(tx);
            true
        }
        Key::Escape => {
            if s.preedit.is_active() {
                s.preedit.clear();
                s.last_ime_status = "Esc 取消组合".to_owned();
                true
            } else {
                false
            }
        }
        _ => false,
    };
    s.last_frame_us = t0.elapsed().as_micros() as u64;
    handled
}

fn on_ime(s: &mut EditorApp, ime: &Ime, tx: &mut Tx) -> bool {
    if s.search.focused {
        return false;
    }
    let ev = HarnixImeEvent::from(ime);
    match ev {
        HarnixImeEvent::Preedit {
            text,
            cursor,
            clauses,
        } => {
            s.preedit.text = text;
            s.preedit.cursor = cursor;
            s.preedit.clauses = clauses;
            s.preedit.active_events += 1;
            s.last_ime_status = format!(
                "Preedit '{}' cursor={:?} clauses={}",
                s.preedit.text,
                s.preedit.cursor,
                s.preedit.clauses.len()
            );
            true
        }
        HarnixImeEvent::Commit(text) => {
            s.preedit.clear();
            if !text.is_empty() {
                let line = s.caret_pos().line;
                s.caret_byte = s.doc.insert(s.caret_byte, &text);
                s.preedit.commit_count += 1;
                s.preedit.active_events += 1;
                s.layout.invalidate_from(line);
                s.ensure_caret_visible(tx);
                s.last_ime_status = format!("Commit '{}'", text);
            }
            true
        }
        HarnixImeEvent::Select(range) => {
            s.caret_byte = s.doc.clamp_char_boundary(range.end);
            s.last_ime_status = format!("Select {:?}", range);
            true
        }
        HarnixImeEvent::Enabled => {
            s.last_ime_status = "IME Enabled".to_owned();
            true
        }
        HarnixImeEvent::Disabled => {
            s.preedit.clear();
            s.last_ime_status = "IME Disabled".to_owned();
            true
        }
    }
}

struct HeartbeatProbe {
    stop: Arc<AtomicBool>,
    max_stall_us: Arc<AtomicU64>,
    samples: Arc<AtomicU64>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HeartbeatProbe {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let max_stall_us = Arc::new(AtomicU64::new(0));
        let samples = Arc::new(AtomicU64::new(0));
        let stop_t = Arc::clone(&stop);
        let max_t = Arc::clone(&max_stall_us);
        let samples_t = Arc::clone(&samples);
        let handle = thread::spawn(move || {
            let mut last = Instant::now();
            while !stop_t.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(10));
                let now = Instant::now();
                let dt_us = now.duration_since(last).as_micros() as u64;
                last = now;
                samples_t.fetch_add(1, Ordering::Relaxed);
                let stall_us = dt_us.saturating_sub(10_000);
                max_t.fetch_max(stall_us, Ordering::Relaxed);
            }
        });
        Self {
            stop,
            max_stall_us,
            samples,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> (f64, u64) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let max_ms = self.max_stall_us.load(Ordering::Relaxed) as f64 / 1000.0;
        let samples = self.samples.load(Ordering::Relaxed);
        (max_ms, samples)
    }
}

fn bench_open_and_pump(path: &Path) -> (Document, f64, f64, f64, f64) {
    let hb = HeartbeatProbe::start();
    let t_open = Instant::now();
    let mut doc = Document::open_streaming(path).expect("open corpus file");
    let first_screen_ms = t_open.elapsed().as_secs_f64() * 1000.0;

    let mut max_pump_step_ms = first_screen_ms;
    while !doc.is_stream_done() {
        let step_t = Instant::now();
        let progressed = doc.pump_stream();
        let step_ms = step_t.elapsed().as_secs_f64() * 1000.0;
        if step_ms > max_pump_step_ms {
            max_pump_step_ms = step_ms;
        }
        if !progressed {
            thread::sleep(Duration::from_millis(1));
        }
    }
    let full_ready_ms = t_open.elapsed().as_secs_f64() * 1000.0;
    let (hb_stall_ms, _samples) = hb.finish();
    assert!(doc.stream_error().is_none(), "stream error: {:?}", doc.stream_error());
    (doc, first_screen_ms, full_ready_ms, max_pump_step_ms, hb_stall_ms)
}

fn verify_edit_undo_and_coords(doc: &mut Document, label: &str) {
    let orig_bytes = doc.byte_len();
    let orig_lines = doc.line_count();
    let mid_byte = doc.clamp_char_boundary(orig_bytes / 2);
    let pos = doc.byte_to_pos(mid_byte);
    let roundtrip = doc.pos_to_byte(pos).expect("pos_to_byte");
    assert_eq!(roundtrip, mid_byte, "{label} 坐标往返换算失败");

    let inserted = "/*harnix_中文_😀*/";
    let after = doc.insert(mid_byte, inserted);
    assert_eq!(doc.byte_len(), orig_bytes + inserted.len());
    let new_pos = doc.byte_to_pos(after);
    assert_eq!(doc.pos_to_byte(new_pos), Some(after));

    let undone = doc.undo().expect("undo");
    assert_eq!(undone, mid_byte);
    assert_eq!(doc.byte_len(), orig_bytes);
    assert_eq!(doc.line_count(), orig_lines);

    let redone = doc.redo().expect("redo");
    assert_eq!(redone, after);
    assert_eq!(doc.byte_len(), orig_bytes + inserted.len());
    let _ = doc.undo();
    assert_eq!(doc.byte_len(), orig_bytes);
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn bench_rune_scroll_100k(path: &Path) {
    let (doc, first_ms, full_ms, max_step_ms, hb_stall_ms) = bench_open_and_pump(path);
    println!(
        "[lines-100k open] bytes={} lines={} first_screen={:.2}ms full_ready={:.2}ms max_main_step={:.2}ms hb_max_stall={:.2}ms",
        doc.byte_len(),
        doc.line_count(),
        first_ms,
        full_ms,
        max_step_ms,
        hb_stall_ms
    );

    let mut fonts = TextSystem::default();
    fonts.set_respect_user_font_smoothing(false);
    fonts.layout_rich("Warm fonts", &[], editor_style(), 2.0, None);
    for _ in 0..3 {
        fonts.end_commit();
    }

    let state = EditorApp {
        file_path: path.display().to_string(),
        doc,
        extra_docs: Vec::new(),
        layout: ViewportLayoutCache::default(),
        caret_byte: 0,
        preedit: PreeditState::default(),
        search: TextEdit::new(""),
        last_ime_status: "bench".to_owned(),
        last_frame_us: 0,
        scroll_pending_line: None,
        proc_start: Instant::now(),
        measure_startup: false,
        startup_armed: false,
        measure_idle_hold_ms: None,
        idle_ready_at: None,
    };

    let mut rt = Runtime::with_text(state, view, (1100.0, 760.0), Env::new(true, 2.0), fonts);
    rt.frame(0.0);
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }

    // 在真实 rune 渲染管线下用 wheel 真正滚动 1800 帧（对应 60fps 30s），覆盖整份 10 万行。
    let (_, max_y) = rt.scroll_max_f64("editor-viewport").unwrap_or((0.0, 0.0));
    let hb = HeartbeatProbe::start();
    let total_frames = 1800usize;
    let mut frame_ms_list = Vec::with_capacity(total_frames);
    let mut max_frame_ms = 0.0f64;
    let mut min_seen_y = f64::MAX;
    let mut max_seen_y = 0.0f64;
    let mut dir = -1.0f32;

    for _step in 0..total_frames {
        let cur_y = rt.scroll_offset_f64("editor-viewport").map_or(0.0, |(_, y)| y);
        if cur_y >= max_y - 100.0 {
            dir = 1.0;
        } else if cur_y <= 10.0 {
            dir = -1.0;
        }
        let t = Instant::now();
        rt.wheel(500.0, 400.0, dir * 1200.0);
        rt.frame(1.0 / 60.0);
        let dt_ms = t.elapsed().as_secs_f64() * 1000.0;
        if dt_ms > max_frame_ms {
            max_frame_ms = dt_ms;
        }
        frame_ms_list.push(dt_ms);
        let new_y = rt.scroll_offset_f64("editor-viewport").map_or(0.0, |(_, y)| y);
        min_seen_y = min_seen_y.min(new_y);
        max_seen_y = max_seen_y.max(new_y);
    }
    let (scroll_hb_stall, scroll_samples) = hb.finish();
    assert!(max_seen_y > 100_000.0, "scroll did not traverse 100k lines: max_seen_y={max_seen_y}");
    frame_ms_list.sort_by(f64::total_cmp);
    let p50 = percentile_sorted(&frame_ms_list, 0.50);
    let p95 = percentile_sorted(&frame_ms_list, 0.95);
    println!(
        "[lines-100k scroll 1800 frames (rune Runtime)] scroll_y=[{:.0}..{:.0} / max {:.0}] p50={:.3}ms p95={:.3}ms max={:.3}ms hb_max_stall={:.2}ms (hb_samples={})",
        min_seen_y, max_seen_y, max_y, p50, p95, max_frame_ms, scroll_hb_stall, scroll_samples
    );

    // 再测单次键入+退格在 100k 文档上的增量帧耗时（1000 次）。
    let mut key_ms_list = Vec::with_capacity(1000);
    for _ in 0..1000 {
        let t = Instant::now();
        rt.state.caret_byte = rt.state.doc.insert(rt.state.caret_byte, "x");
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        let prev = rt.state.doc.prev_char_boundary(rt.state.caret_byte);
        rt.state.caret_byte = rt.state.doc.delete(prev..rt.state.caret_byte);
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        key_ms_list.push(t.elapsed().as_secs_f64() * 1000.0 / 2.0);
    }
    key_ms_list.sort_by(f64::total_cmp);
    println!(
        "[lines-100k typing+frame (1000 ops)] p50={:.3}ms p95={:.3}ms max={:.3}ms",
        percentile_sorted(&key_ms_list, 0.50),
        percentile_sorted(&key_ms_list, 0.95),
        key_ms_list.last().copied().unwrap_or(0.0)
    );
    let _ = OVERSCAN_LINES;
}

fn run_bench(corpus_dir: &Path) {
    println!("=== Harnix M-1a Track 2 Full-Spec Benchmark ===");
    println!("corpus_dir={}", corpus_dir.display());

    // 1. file-100mb.txt
    let p100 = corpus_dir.join("file-100mb.txt");
    let (mut doc100, first100, full100, step100, hb100) = bench_open_and_pump(&p100);
    verify_edit_undo_and_coords(&mut doc100, "file-100mb");
    println!(
        "[file-100mb] bytes={} lines={} first_screen={:.2}ms full_ready={:.2}ms max_main_step={:.2}ms hb_max_stall={:.2}ms edit_undo=PASS",
        doc100.byte_len(),
        doc100.line_count(),
        first100,
        full100,
        step100,
        hb100
    );

    // 2. singleline-5mb.txt
    let p_sl = corpus_dir.join("singleline-5mb.txt");
    let (mut doc_sl, first_sl, full_sl, step_sl, hb_sl) = bench_open_and_pump(&p_sl);
    let mut cache = ViewportLayoutCache::default();
    let t_slice = Instant::now();
    let cached = cache.get_or_build(&doc_sl, 0);
    let slice_ms = t_slice.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cached.visible_text.chars().count(), VISIBLE_COLS);
    assert!(cached.degraded);
    verify_edit_undo_and_coords(&mut doc_sl, "singleline-5mb");
    println!(
        "[singleline-5mb] bytes={} lines={} first_screen={:.2}ms full_ready={:.2}ms max_main_step={:.2}ms hb_max_stall={:.2}ms slice_render_window={:.3}ms edit_undo=PASS",
        doc_sl.byte_len(),
        doc_sl.line_count(),
        first_sl,
        full_sl,
        step_sl,
        hb_sl,
        slice_ms
    );

    // 3. lines-100k.txt + rune Runtime scroll & typing
    let p_100k = corpus_dir.join("lines-100k.txt");
    bench_rune_scroll_100k(&p_100k);
}

fn run_window(state: EditorApp) {
    let spec = AppSpec {
        poll: Some(poll_app),
        on_key: Some(on_key),
        ..AppSpec::without_init("Harnix M-1a Track 1+2", (1100.0, 760.0), view)
    };
    App::new(spec)
        .with_state(state)
        .args(Vec::new())
        .on_ime(on_ime)
        .run();
}

fn main() {
    let proc_start = Instant::now();
    let args: Vec<String> = env::args().collect();
    match args.as_slice() {
        [_, flag, path] if flag == "--bench" => {
            run_bench(&PathBuf::from(path));
        }
        [_, flag, path] if flag == "--open" => {
            let state = EditorApp::from_path(&PathBuf::from(path), proc_start)
                .expect("failed to open target file");
            run_window(state);
        }
        [_, flag, path] if flag == "--measure-startup" => {
            let mut state = EditorApp::from_path(&PathBuf::from(path), proc_start)
                .expect("failed to open target file");
            state.measure_startup = true;
            run_window(state);
        }
        [_, flag, d1, f2, d3] if flag == "--measure-idle-rss" => {
            let mut state = EditorApp::from_path(&PathBuf::from(f2), proc_start)
                .expect("failed to open primary file");
            let (main_doc, extra_docs) =
                load_three_dir_corpus(&PathBuf::from(d1), &PathBuf::from(f2), &PathBuf::from(d3));
            state.doc = main_doc;
            state.extra_docs = extra_docs;
            state.measure_idle_hold_ms = Some(3000);
            run_window(state);
        }
        [_, flag, d1, f2, d3] if flag == "--measure-daemon-rss" => {
            let (main_doc, extra_docs) =
                load_three_dir_corpus(&PathBuf::from(d1), &PathBuf::from(f2), &PathBuf::from(d3));
            thread::sleep(Duration::from_secs(3));
            let (files, lines, bytes) = summarize_corpus(&main_doc, &extra_docs);
            let rss_kb = current_rss_kb();
            println!("IDLE_DAEMON_RSS_KB={rss_kb} FILES={files} LINES={lines} BYTES={bytes}");
        }
        _ => {
            eprintln!("用法:");
            eprintln!("  harnix-track12-spike --bench <corpus_dir>");
            eprintln!("  harnix-track12-spike --open <file>");
            eprintln!("  harnix-track12-spike --measure-startup <file>");
            eprintln!("  harnix-track12-spike --measure-idle-rss <dir1> <file2> <dir3>");
            eprintln!("  harnix-track12-spike --measure-daemon-rss <dir1> <file2> <dir3>");
            std::process::exit(2);
        }
    }
}
