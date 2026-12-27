//! 多模态 `fs_read` 支持：工作区图片尺寸解析 + 多模态视觉附件 + 零依赖纯 Rust PDF 文本/FlateDecode 抽取。
//!
//! - 图片（PNG / JPEG / WebP / GIF）：校验魔数与体积上限（5 MiB），解析真实像素宽高；
//!   当模型支持视觉时返回 `ToolAttachment::Image`，否则优雅降级为纯文本元信息。
//! - PDF：支持 `start_page` / `end_page` 分页读取；先用纯安全 Rust 解析 PDF 页对象、FlateDecode（RFC 1950/1951 Inflate）流与 `BT..ET` 文本指令，
//!   遇到复杂 CIDFont/对象流导致纯 Rust 文本为空时，可选尝试只读调用本机 `pdftotext` 兜底。

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::provider::{ToolAttachment, detect_image_mime, encode_base64};

pub const MAX_TOOL_IMAGE_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_TOOL_PDF_BYTES: usize = 20 * 1024 * 1024;
const MAX_PDF_PAGES_PER_READ: usize = 20;
const MAX_PDF_TEXT_BYTES: usize = 64 * 1024;
const MAX_INFLATE_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct MultimodalReadOutput {
    pub text: String,
    pub attachments: Vec<ToolAttachment>,
}

/// 根据扩展名或文件头判断是否为支持的视觉图片文件。
pub fn is_image_path(rel_path: &str, bytes: &[u8]) -> bool {
    let low = rel_path.trim().to_ascii_lowercase();
    let ext_ok = low.ends_with(".png")
        || low.ends_with(".jpg")
        || low.ends_with(".jpeg")
        || low.ends_with(".webp")
        || low.ends_with(".gif");
    ext_ok && detect_image_mime(bytes).is_some()
}

/// 根据扩展名和 `%PDF-` 文件头判断是否为 PDF 文件。
pub fn is_pdf_path(rel_path: &str, bytes: &[u8]) -> bool {
    rel_path.trim().to_ascii_lowercase().ends_with(".pdf") && bytes.starts_with(b"%PDF-")
}

/// 读取工作区图片文件，生成描述文本与（当模型支持视觉时的）多模态附件。
pub fn read_image_for_tool(
    rel_path: &str,
    bytes: &[u8],
    supports_vision: bool,
) -> Result<MultimodalReadOutput, String> {
    if bytes.len() > MAX_TOOL_IMAGE_BYTES {
        return Err(format!(
            "图片 `{rel_path}` 体积为 {:.2} MiB，超过单次读取上限 5 MiB",
            bytes.len() as f64 / (1024.0 * 1024.0)
        ));
    }
    let mime = detect_image_mime(bytes).ok_or_else(|| {
        format!("`{rel_path}` 不是受支持的有效图片格式（仅支持 PNG/JPEG/WebP/GIF）")
    })?;
    let dims = parse_image_dimensions(bytes)
        .map(|(w, h)| format!("{w}×{h}"))
        .unwrap_or_else(|| "未知尺寸".to_string());
    let kb = (bytes.len() as f64) / 1024.0;
    if !supports_vision {
        return Ok(MultimodalReadOutput {
            text: format!(
                "[图片文件 `{rel_path}` | {mime} | {dims} | {kb:.1} KiB]\n当前模型不支持视觉输入，无法直接查看图片画面；如需审查画面请切换至支持视觉的模型。"
            ),
            attachments: Vec::new(),
        });
    }
    let data_url = format!("data:{mime};base64,{}", encode_base64(bytes));
    Ok(MultimodalReadOutput {
        text: format!(
            "[已读取图片 `{rel_path}` | {mime} | {dims} | {kb:.1} KiB（已附带视觉图像块，可直接观察内容）]"
        ),
        attachments: vec![ToolAttachment::Image {
            path: rel_path.to_string(),
            mime: mime.to_string(),
            url_or_data: data_url,
        }],
    })
}

/// 解析常见无损/有损图片格式（PNG / GIF / JPEG / WebP）的像素宽高。
pub fn parse_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8B sig + 4B len + "IHDR" + 4B width + 4B height
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    // GIF87a / GIF89a: 6B sig + 2B LE width + 2B LE height
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return Some((w, h));
    }
    // WebP: RIFF....WEBP + VP8 / VP8L / VP8X
    if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        if &bytes[12..16] == b"VP8X" {
            let w = 1
                + (u32::from(bytes[24])
                    | (u32::from(bytes[25]) << 8)
                    | (u32::from(bytes[26]) << 16));
            let h = 1
                + (u32::from(bytes[27])
                    | (u32::from(bytes[28]) << 8)
                    | (u32::from(bytes[29]) << 16));
            return Some((w, h));
        }
        if &bytes[12..16] == b"VP8 " && bytes.len() >= 30 && bytes[23..26] == [0x9d, 0x01, 0x2a] {
            let w = u16::from_le_bytes([bytes[26], bytes[27]]) as u32 & 0x3FFF;
            let h = u16::from_le_bytes([bytes[28], bytes[29]]) as u32 & 0x3FFF;
            return Some((w, h));
        }
        if &bytes[12..16] == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2f {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            return Some((w, h));
        }
    }
    // JPEG: scan SOF0..SOF3 markers
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 4 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if matches!(marker, 0x00 | 0x01 | 0xD0..=0xD8) {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            if matches!(marker, 0xC0..=0xC3) && seg_len >= 7 {
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                return Some((w, h));
            }
            i += seg_len;
        }
    }
    None
}

/// 读取工作区 PDF 文件（支持按页范围抽取文本，零依赖纯 Rust 解析 + 可选 `pdftotext` 兜底）。
pub fn read_pdf_for_tool(
    rel_path: &str,
    abs_path: &Path,
    bytes: &[u8],
    start_page: Option<usize>,
    end_page: Option<usize>,
) -> Result<MultimodalReadOutput, String> {
    if bytes.len() > MAX_TOOL_PDF_BYTES {
        return Err(format!(
            "PDF `{rel_path}` 体积为 {:.2} MiB，超过单次读取上限 20 MiB",
            bytes.len() as f64 / (1024.0 * 1024.0)
        ));
    }
    let start = start_page.unwrap_or(1).max(1);
    let max_end = start.saturating_add(MAX_PDF_PAGES_PER_READ - 1);
    let requested_end = end_page.unwrap_or(max_end).max(start).min(max_end);

    let extracted_pages = extract_pdf_pages_pure_rust(bytes);
    let total_pages = extracted_pages.len();

    let mut body = String::new();
    let mut used_fallback = false;
    let mut out_of_range = false;
    if total_pages > 0 {
        if start > total_pages {
            out_of_range = true;
        } else {
            let actual_end = requested_end.min(total_pages);
            for (offset, page_text) in extracted_pages[(start - 1)..actual_end].iter().enumerate() {
                let pno = start + offset;
                if !page_text.trim().is_empty() {
                    body.push_str(&format!("--- 第 {pno} 页 ---\n{}\n\n", page_text.trim()));
                }
            }
        }
    }

    // 遇到复杂字体编码 / 对象流导致纯 Rust 文本为空（或仅抽到部分页）时，先尝试只读调用本机 pdftotext 兜底
    if body.trim().is_empty()
        && let Some(ext_text) = try_pdftotext_fallback(abs_path, start, requested_end)
        && !ext_text.trim().is_empty()
    {
        body = ext_text;
        used_fallback = true;
        out_of_range = false;
    }

    if out_of_range {
        return Err(format!(
            "PDF `{rel_path}` 共有 {total_pages} 页，请求的起始页 {start} 超出范围"
        ));
    }

    if body.trim().is_empty() {
        return Ok(MultimodalReadOutput {
            text: format!(
                "[PDF 文件 `{rel_path}` | 估算页数: {} | {:.1} KiB]\n未能从中提取出可搜索文本（可能是纯扫描图片型 PDF 或使用复杂自定义字体映射）。",
                total_pages.max(1),
                bytes.len() as f64 / 1024.0
            ),
            attachments: Vec::new(),
        });
    }

    if body.len() > MAX_PDF_TEXT_BYTES {
        let cut = body.floor_char_boundary(MAX_PDF_TEXT_BYTES);
        body.truncate(cut);
        body.push_str("\n…（PDF 文本超过 64 KiB 已截断，请通过 start_page / end_page 分页读取）");
    }

    let page_summary = if total_pages > 0 {
        format!(
            "共 {total_pages} 页，当前第 {start}-{} 页",
            requested_end.min(total_pages)
        )
    } else {
        format!("请求第 {start}-{requested_end} 页")
    };
    let engine = if used_fallback {
        "pdftotext"
    } else {
        "builtin"
    };
    Ok(MultimodalReadOutput {
        text: format!(
            "[PDF `{rel_path}` | {page_summary} | 提取器: {engine}]\n{}",
            body.trim()
        ),
        attachments: Vec::new(),
    })
}

fn try_pdftotext_fallback(abs_path: &Path, start_page: usize, end_page: usize) -> Option<String> {
    let mut child = Command::new("pdftotext")
        .args([
            "-f",
            &start_page.to_string(),
            "-l",
            &end_page.to_string(),
            "-enc",
            "UTF-8",
        ])
        .arg(abs_path)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout_pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let cap = MAX_PDF_TEXT_BYTES * 2;
        while buf.len() < cap {
            match stdout_pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(cap - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
                Err(_) => break,
            }
        }
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    let bytes = reader.join().ok()?;
    if !status.is_some_and(|s| s.success()) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

// ---------------- 纯安全 Rust PDF 流与文本抽取 ----------------

fn extract_pdf_pages_pure_rust(bytes: &[u8]) -> Vec<String> {
    // 扫描所有 `stream ... endstream` 块，解压 FlateDecode 后提取 `BT ... ET` 文本指令；
    // 若存在 `/Type /Page` 计数则尽量按页归组。
    let mut streams_text: Vec<String> = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = find_subslice(&bytes[pos..], b"stream") {
        let s_pos = pos + rel;
        // 避免误匹配 `endstream` 中的 `stream`
        if s_pos >= 3 && &bytes[s_pos - 3..s_pos] == b"end" {
            pos = s_pos + 6;
            continue;
        }
        // 把对象字典窗口严格限定在当前对象内（不超过上一个 endobj / endstream），避免串读前一个对象的 /Filter
        let raw_dict_start = s_pos.saturating_sub(1024);
        let raw_window = &bytes[raw_dict_start..s_pos];
        let obj_boundary = find_last_subslice(raw_window, b"endobj")
            .map(|o| o + 6)
            .into_iter()
            .chain(find_last_subslice(raw_window, b"endstream").map(|o| o + 9))
            .max()
            .unwrap_or(0);
        let dict_window = &raw_window[obj_boundary..];
        // 跳过明确标注为位图/不支持过滤器的二进制流，避免误把图像字节当作文本流扫描
        if find_subslice(dict_window, b"/DCTDecode").is_some()
            || find_subslice(dict_window, b"/JPXDecode").is_some()
            || find_subslice(dict_window, b"/JBIG2Decode").is_some()
            || find_subslice(dict_window, b"/CCITTFaxDecode").is_some()
        {
            pos = s_pos + 6;
            continue;
        }
        let is_flate = find_subslice(dict_window, b"/FlateDecode").is_some();

        let mut data_start = s_pos + 6;
        if bytes.get(data_start) == Some(&b'\r') && bytes.get(data_start + 1) == Some(&b'\n') {
            data_start += 2;
        } else if bytes.get(data_start) == Some(&b'\n') || bytes.get(data_start) == Some(&b'\r') {
            data_start += 1;
        } else {
            pos = s_pos + 6;
            continue;
        }
        let Some(end_rel) = find_subslice(&bytes[data_start..], b"endstream") else {
            break;
        };
        let mut data_end = data_start + end_rel;
        while data_end > data_start && matches!(bytes[data_end - 1], b'\r' | b'\n') {
            data_end -= 1;
        }
        let raw_stream = &bytes[data_start..data_end];
        pos = data_start + end_rel + 9;

        let decoded_owned;
        let content_bytes: &[u8] = if is_flate {
            match zlib_decompress(raw_stream) {
                Ok(buf) => {
                    decoded_owned = buf;
                    &decoded_owned
                }
                Err(_) => continue,
            }
        } else {
            raw_stream
        };

        let extracted = extract_text_from_pdf_content_stream(content_bytes);
        if !extracted.trim().is_empty() {
            streams_text.push(extracted);
        }
    }
    streams_text
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_last_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn extract_text_from_pdf_content_stream(stream: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    let mut in_text = false;
    let mut pending_strings: Vec<String> = Vec::new();
    let mut in_array = false;

    while i < stream.len() {
        let b = stream[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' && in_text {
            let (s, next_i) = parse_pdf_literal_string(stream, i + 1);
            pending_strings.push(s);
            i = next_i;
            continue;
        }
        if b == b'<' && stream.get(i + 1) != Some(&b'<') && in_text {
            let (s, next_i) = parse_pdf_hex_string(stream, i + 1);
            pending_strings.push(s);
            i = next_i;
            continue;
        }
        if b == b'[' && in_text {
            in_array = true;
            pending_strings.clear();
            i += 1;
            continue;
        }
        if b == b']' && in_text {
            in_array = false;
            i += 1;
            continue;
        }
        if b == b'<' && stream.get(i + 1) == Some(&b'<') {
            i += 2;
            continue;
        }
        if b == b'>' && stream.get(i + 1) == Some(&b'>') {
            i += 2;
            continue;
        }

        // 读取操作符或数字/名字 token
        let start = i;
        while i < stream.len()
            && !stream[i].is_ascii_whitespace()
            && !matches!(stream[i], b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'%')
        {
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let tok = &stream[start..i];
        match tok {
            b"BT" => {
                in_text = true;
                pending_strings.clear();
            }
            b"ET" => {
                in_text = false;
                pending_strings.clear();
                if !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
            }
            b"Tj" | b"TJ" | b"'" | b"\"" if in_text => {
                if !pending_strings.is_empty() {
                    if (tok == b"'" || tok == b"\"") && !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                    for part in pending_strings.drain(..) {
                        out.push_str(&part);
                    }
                }
            }
            b"T*" | b"Td" | b"TD" if in_text && !in_array => {
                if !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
            }
            _ => {
                // 在 TJ 数组中遇到较大负位移（如 -220）常表示词间空格
                if in_array
                    && let Ok(s) = std::str::from_utf8(tok)
                    && let Ok(num) = s.parse::<f32>()
                    && num <= -180.0
                {
                    pending_strings.push(" ".to_string());
                }
            }
        }
    }
    out
}

fn parse_pdf_literal_string(data: &[u8], mut i: usize) -> (String, usize) {
    let mut raw = Vec::new();
    let mut depth = 1usize;
    while i < data.len() && depth > 0 {
        let b = data[i];
        if b == b'\\' && i + 1 < data.len() {
            i += 1;
            match data[i] {
                b'n' => raw.push(b'\n'),
                b'r' => raw.push(b'\r'),
                b't' => raw.push(b'\t'),
                b'b' => raw.push(0x08),
                b'f' => raw.push(0x0C),
                b'(' | b')' | b'\\' => raw.push(data[i]),
                b'\r' => {
                    if data.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                }
                b'\n' => {}
                d @ b'0'..=b'7' => {
                    let mut val = (d - b'0') as u16;
                    for _ in 0..2 {
                        if let Some(&nd) = data.get(i + 1)
                            && (b'0'..=b'7').contains(&nd)
                        {
                            i += 1;
                            val = val * 8 + (nd - b'0') as u16;
                        } else {
                            break;
                        }
                    }
                    raw.push((val & 0xFF) as u8);
                }
                other => raw.push(other),
            }
            i += 1;
        } else if b == b'(' {
            depth += 1;
            raw.push(b);
            i += 1;
        } else if b == b')' {
            depth -= 1;
            if depth > 0 {
                raw.push(b);
            }
            i += 1;
        } else {
            raw.push(b);
            i += 1;
        }
    }
    (decode_pdf_text_bytes(&raw), i)
}

fn parse_pdf_hex_string(data: &[u8], mut i: usize) -> (String, usize) {
    let mut nibbles = Vec::new();
    while i < data.len() {
        let b = data[i];
        i += 1;
        if b == b'>' {
            break;
        }
        let val = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => continue,
        };
        nibbles.push(val);
    }
    if nibbles.len() % 2 == 1 {
        nibbles.push(0);
    }
    let mut raw = Vec::with_capacity(nibbles.len() / 2);
    for pair in nibbles.as_chunks::<2>().0 {
        raw.push((pair[0] << 4) | pair[1]);
    }
    (decode_pdf_text_bytes(&raw), i)
}

fn decode_pdf_text_bytes(raw: &[u8]) -> String {
    if raw.len() >= 2 && raw[0] == 0xFE && raw[1] == 0xFF {
        let u16s: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    raw.iter()
        .map(|&b| {
            if b >= 0x20 || matches!(b, b'\n' | b'\t') {
                b as char
            } else {
                ' '
            }
        })
        .collect()
}

// ---------------- 纯安全 Rust RFC 1950/1951 Zlib + Deflate 解压器 ----------------

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_count: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, ()> {
        while self.bit_count < n {
            let b = *self.data.get(self.byte_pos).ok_or(())?;
            self.byte_pos += 1;
            self.bit_buf |= u32::from(b) << self.bit_count;
            self.bit_count += 8;
        }
        let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
        let val = self.bit_buf & mask;
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let rem = self.bit_count % 8;
        if rem > 0 {
            self.bit_buf >>= rem;
            self.bit_count -= rem;
        }
    }

    fn read_aligned_u16(&mut self) -> Result<u16, ()> {
        self.align_byte();
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }
}

struct HuffmanTree {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffmanTree {
    fn from_lengths(lengths: &[u8]) -> Result<Self, ()> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len as usize >= 16 {
                return Err(());
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..16 {
            offsets[bits] = total;
            total = total.checked_add(counts[bits]).ok_or(())?;
        }
        let mut symbols = vec![0u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize] as usize;
                offsets[len as usize] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, ()> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..16 {
            code |= br.read_bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                return self
                    .symbols
                    .get((index + (code - first)) as usize)
                    .copied()
                    .ok_or(());
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(())
    }
}

pub(crate) fn zlib_decompress(input: &[u8]) -> Result<Vec<u8>, ()> {
    if input.len() < 2 {
        return Err(());
    }
    let cmf = input[0];
    let flg = input[1];
    // 校验 zlib 头（CM=8 且校验和能被 31 整除）
    let mut start = 0usize;
    if (cmf & 0x0F) == 8 && ((u16::from(cmf) << 8) | u16::from(flg)).is_multiple_of(31) {
        start = 2;
        if (flg & 0x20) != 0 {
            start += 4;
        }
    }
    if start >= input.len() {
        return Err(());
    }
    inflate_raw(&input[start..])
}

fn inflate_raw(input: &[u8]) -> Result<Vec<u8>, ()> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CLEN_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut br = BitReader::new(input);
    let mut out = Vec::new();
    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let len = br.read_aligned_u16()? as usize;
                let nlen = br.read_aligned_u16()? as usize;
                if (len ^ 0xFFFF) != nlen {
                    return Err(());
                }
                if out.len() + len > MAX_INFLATE_OUTPUT_BYTES {
                    return Err(());
                }
                for _ in 0..len {
                    out.push(br.read_bits(8)? as u8);
                }
            }
            1 | 2 => {
                let (lit_tree, dist_tree) = if btype == 1 {
                    let mut lit_lens = vec![0u8; 288];
                    for b in &mut lit_lens[0..144] {
                        *b = 8;
                    }
                    for b in &mut lit_lens[144..256] {
                        *b = 9;
                    }
                    for b in &mut lit_lens[256..280] {
                        *b = 7;
                    }
                    for b in &mut lit_lens[280..288] {
                        *b = 8;
                    }
                    let dist_lens = vec![5u8; 32];
                    (
                        HuffmanTree::from_lengths(&lit_lens)?,
                        HuffmanTree::from_lengths(&dist_lens)?,
                    )
                } else {
                    let hlit = br.read_bits(5)? as usize + 257;
                    let hdist = br.read_bits(5)? as usize + 1;
                    let hclen = br.read_bits(4)? as usize + 4;
                    let mut clen_lens = [0u8; 19];
                    for &idx in CLEN_ORDER.iter().take(hclen) {
                        clen_lens[idx] = br.read_bits(3)? as u8;
                    }
                    let clen_tree = HuffmanTree::from_lengths(&clen_lens)?;
                    let total = hlit + hdist;
                    let mut lens = Vec::with_capacity(total);
                    while lens.len() < total {
                        let sym = clen_tree.decode(&mut br)?;
                        match sym {
                            0..=15 => lens.push(sym as u8),
                            16 => {
                                let prev = *lens.last().ok_or(())?;
                                let repeat = br.read_bits(2)? as usize + 3;
                                for _ in 0..repeat {
                                    lens.push(prev);
                                }
                            }
                            17 => {
                                let repeat = br.read_bits(3)? as usize + 3;
                                lens.resize(lens.len() + repeat, 0);
                            }
                            18 => {
                                let repeat = br.read_bits(7)? as usize + 11;
                                lens.resize(lens.len() + repeat, 0);
                            }
                            _ => return Err(()),
                        }
                    }
                    if lens.len() > total {
                        return Err(());
                    }
                    (
                        HuffmanTree::from_lengths(&lens[..hlit])?,
                        HuffmanTree::from_lengths(&lens[hlit..])?,
                    )
                };

                loop {
                    let sym = lit_tree.decode(&mut br)?;
                    if sym < 256 {
                        if out.len() >= MAX_INFLATE_OUTPUT_BYTES {
                            return Err(());
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let lidx = (sym - 257) as usize;
                        if lidx >= LEN_BASE.len() {
                            return Err(());
                        }
                        let length =
                            usize::from(LEN_BASE[lidx]) + br.read_bits(LEN_EXTRA[lidx])? as usize;
                        let dsym = dist_tree.decode(&mut br)? as usize;
                        if dsym >= DIST_BASE.len() {
                            return Err(());
                        }
                        let dist =
                            usize::from(DIST_BASE[dsym]) + br.read_bits(DIST_EXTRA[dsym])? as usize;
                        if dist == 0
                            || dist > out.len()
                            || out.len() + length > MAX_INFLATE_OUTPUT_BYTES
                        {
                            return Err(());
                        }
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return Err(()),
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_dimension_and_multimodal_read_degrade_cleanly() {
        // 最小合法 2x3 PNG 头
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&2u32.to_be_bytes());
        png.extend_from_slice(&3u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);

        assert_eq!(parse_image_dimensions(&png), Some((2, 3)));
        assert!(is_image_path("docs/mock.png", &png));

        let with_vis = read_image_for_tool("docs/mock.png", &png, true).unwrap();
        assert!(with_vis.text.contains("2×3"));
        assert_eq!(with_vis.attachments.len(), 1);

        let no_vis = read_image_for_tool("docs/mock.png", &png, false).unwrap();
        assert!(no_vis.text.contains("不支持视觉"));
        assert!(no_vis.attachments.is_empty());
    }

    #[test]
    fn pure_rust_pdf_extracts_plain_and_flate_stored_streams() {
        let pdf = b"%PDF-1.4\n\
1 0 obj << /Length 44 >>\n\
stream\n\
BT /F1 12 Tf (Hello Harnix PDF Page 1) Tj ET\n\
endstream\n\
endobj\n\
2 0 obj << /Length 50 >>\n\
stream\n\
BT [(Page ) -200 (Two ) (Summary)] TJ ET\n\
endstream\n\
endobj\n";
        let res =
            read_pdf_for_tool("spec.pdf", Path::new("spec.pdf"), pdf, Some(1), Some(2)).unwrap();
        assert!(
            res.text.contains("Hello Harnix PDF Page 1"),
            "text={}",
            res.text
        );
        assert!(
            res.text.contains("Page  Two Summary") || res.text.contains("Page Two Summary"),
            "text={}",
            res.text
        );
        assert!(res.text.contains("共 2 页"), "text={}", res.text);

        // 验证纯 Rust zlib/deflate（无压缩 stored 块）解压
        let payload = b"BT (Flate OK) Tj ET";
        let len = payload.len() as u16;
        let nlen = !len;
        let mut z = vec![0x78, 0x01, 0x01]; // zlib hdr + bfinal=1, btype=0
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&nlen.to_le_bytes());
        z.extend_from_slice(payload);
        let inflated = zlib_decompress(&z).unwrap();
        assert_eq!(inflated, payload);
    }
}
