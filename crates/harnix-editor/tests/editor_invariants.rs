//! `harnix-editor` 单元测试与 `proptest` 不变量测试。

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use harnix_core::{LineMap, TextPosition};
use harnix_editor::{
    CursorSet, DocumentBackend, EditorDocument, ExternalChangeState, HighlightKind, LanguageId,
    LineEnding, LocalDiskBackend, MarkdownBlock, OpenError, OpenPayload, SaveError,
    SyntaxHighlighter, TextEncoding, ViewportCache, parse_markdown,
};
use proptest::prelude::*;

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    std::env::temp_dir().join(format!("hx-ed-{tag}-{}-{nanos}", std::process::id()))
}

proptest! {
    #[test]
    fn prop_editor_document_matches_harnix_core_linemap_positions(
        s in "([a-zA-Z0-9\r\n中日韩😀🦀]{0,60})"
    ) {
        let map = LineMap::new(&s);
        let doc = EditorDocument::from_text(&s);
        prop_assert_eq!(doc.line_count(), map.line_count() as usize);
        prop_assert_eq!(doc.byte_len(), s.len());

        for offset in 0..=s.len() {
            if s.is_char_boundary(offset) {
                let expected = map.position_of(offset);
                let actual = doc.byte_to_pos(offset);
                prop_assert_eq!(actual, expected);
                if let Some(back_map) = map.byte_offset_of(expected) {
                    prop_assert_eq!(doc.pos_to_byte(expected), Some(back_map));
                }
            }
        }
    }

    #[test]
    fn prop_multicursor_insert_undo_redo_round_trips(
        initial in "[a-z0-9\n]{1,40}",
        insert_text in "[A-Z中]{1,4}",
    ) {
        let mut doc = EditorDocument::from_text(&initial);
        let mut cursors = CursorSet::single(0);
        if initial.len() >= 2 {
            cursors.add(doc.clamp_char_boundary(initial.len() / 2));
        }

        doc.insert_at_cursors(&mut cursors, &insert_text);
        let after_insert = doc.export_string();
        prop_assert!(after_insert.contains(&insert_text));

        prop_assert!(doc.undo(&mut cursors));
        prop_assert_eq!(doc.export_string(), initial);

        prop_assert!(doc.redo(&mut cursors));
        prop_assert_eq!(doc.export_string(), after_insert);
    }
}

#[test]
fn encoding_round_trip_utf16_bom_and_binary_rejection() {
    let dir = unique_temp_dir("enc");
    fs::create_dir_all(&dir).expect("create temp dir");
    let backend = LocalDiskBackend;

    // 1. UTF-16 LE BOM 含 NUL 字节但不被误判为二进制（FR-A18）
    let utf16_path = dir.join("utf16le.txt");
    let mut raw_le = vec![0xFFu8, 0xFE];
    for u in "Hello 中文 😀\r\n第二行".encode_utf16() {
        raw_le.extend_from_slice(&u.to_le_bytes());
    }
    fs::write(&utf16_path, &raw_le).expect("write utf16le");

    let payload = backend.open_document(&utf16_path).expect("open utf16le");
    let OpenPayload::InMemory { text, meta } = payload else {
        panic!("expected in-memory payload");
    };
    assert_eq!(meta.encoding, TextEncoding::Utf16LeBom);
    assert_eq!(meta.line_ending, LineEnding::Crlf);
    assert_eq!(text, "Hello 中文 😀\n第二行");

    let new_sha = backend
        .save_atomic(
            &utf16_path,
            "Updated 中文\nLine2",
            meta.encoding,
            meta.line_ending,
            Some(&meta.disk_sha256),
            false,
        )
        .expect("save utf16le");
    assert!(!new_sha.is_empty());

    let OpenPayload::InMemory { text: reloaded, .. } =
        backend.open_document(&utf16_path).expect("reopen utf16le")
    else {
        panic!("expected in-memory");
    };
    assert_eq!(reloaded, "Updated 中文\nLine2");

    // 2. 真正的二进制文件直接拒绝
    let bin_path = dir.join("bin.dat");
    fs::write(&bin_path, [0u8, 1, 2, 3, 255]).expect("write bin");
    assert!(matches!(
        backend.open_document(&bin_path),
        Err(OpenError::BinaryFile)
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn external_conflict_detection_never_overwrites_dirty_silently() {
    let dir = unique_temp_dir("conflict");
    fs::create_dir_all(&dir).expect("create dir");
    let path = dir.join("note.txt");
    fs::write(&path, "v1").expect("write v1");

    let backend = LocalDiskBackend;
    let OpenPayload::InMemory { text, meta } = backend.open_document(&path).expect("open v1")
    else {
        panic!("expected in memory");
    };
    let mut doc = EditorDocument::from_loaded_text(&text, meta);

    // 外部悄悄改写了磁盘文件
    fs::write(&path, "v2-external").expect("external write");

    // dirty 时检查外部变更必须报冲突而非静默覆盖
    let change = backend
        .check_external_change(&path, doc.disk_sha256(), true)
        .expect("check external");
    assert!(matches!(change, ExternalChangeState::DirtyConflict { .. }));

    // 未 force 时保存也必须拒绝
    let err = backend
        .save_atomic(
            &path,
            "v2-local",
            doc.encoding(),
            doc.line_ending(),
            Some(doc.disk_sha256()),
            false,
        )
        .expect_err("must reject stale sha");
    assert!(matches!(err, SaveError::ExternalConflict { .. }));

    // clean 时检查自动返回 CleanReload
    let clean = backend
        .check_external_change(&path, doc.disk_sha256(), false)
        .expect("clean reload");
    assert!(matches!(clean, ExternalChangeState::CleanReload { .. }));

    // 显式强制覆盖后保存成功
    let forced_sha = backend
        .save_atomic(
            &path,
            "v2-local",
            doc.encoding(),
            doc.line_ending(),
            Some(doc.disk_sha256()),
            true,
        )
        .expect("force overwrite");
    doc.mark_saved(forced_sha);
    assert_eq!(fs::read_to_string(&path).expect("read"), "v2-local");

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn symlink_preserves_link_and_rejects_dangling() {
    use std::os::unix::fs::symlink;

    let dir = unique_temp_dir("sym");
    fs::create_dir_all(&dir).expect("dir");
    let real_target = dir.join("real.txt");
    let link_path = dir.join("alias.txt");
    let dangling_path = dir.join("broken.txt");
    fs::write(&real_target, "hello").expect("real");
    symlink(&real_target, &link_path).expect("symlink");
    symlink(dir.join("missing.txt"), &dangling_path).expect("dangling");

    let backend = LocalDiskBackend;
    assert!(matches!(
        backend.open_document(&dangling_path),
        Err(OpenError::DanglingSymlink(_))
    ));

    let OpenPayload::InMemory { meta, .. } = backend.open_document(&link_path).expect("open link")
    else {
        panic!("expected in-memory");
    };
    backend
        .save_atomic(
            &link_path,
            "updated-via-link",
            meta.encoding,
            meta.line_ending,
            Some(&meta.disk_sha256),
            false,
        )
        .expect("save via link");

    assert!(
        fs::symlink_metadata(&link_path)
            .expect("link meta")
            .file_type()
            .is_symlink(),
        "alias must remain a symlink"
    );
    assert_eq!(
        fs::read_to_string(&real_target).expect("read target"),
        "updated-via-link"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tree_sitter_rust_and_go_highlight_and_degrade_above_threshold() {
    let rust_doc = EditorDocument::from_text("fn main() {\n    let x = \"hi\"; // note\n}\n");
    let mut rust_hl = SyntaxHighlighter::new(LanguageId::Rust);
    rust_hl.sync_document(&rust_doc);
    let mut cache = ViewportCache::default();
    let line0 = cache.get_or_build(&rust_doc, &rust_hl, 0);
    assert!(
        line0.spans.iter().any(|s| s.kind == HighlightKind::Keyword),
        "expected Rust keyword span, got {:?}",
        line0.spans
    );

    let go_doc = EditorDocument::from_text("package main\nfunc add(a int) int { return a }\n");
    let mut go_hl = SyntaxHighlighter::new(LanguageId::Go);
    go_hl.sync_document(&go_doc);
    let mut go_cache = ViewportCache::default();
    let go_line1 = go_cache.get_or_build(&go_doc, &go_hl, 1);
    assert!(
        go_line1
            .spans
            .iter()
            .any(|s| s.kind == HighlightKind::Keyword)
    );

    // 超过 2 MiB 时自动降级且不报错
    let big = "let a = 1;\n".repeat(220_000);
    let big_doc = EditorDocument::from_text(&big);
    rust_hl.sync_document(&big_doc);
    assert!(rust_hl.is_degraded());
}

#[test]
fn markdown_sanitizes_script_blocks_remote_images_and_extracts_outline() {
    let md = "# 标题一\n\n<script>alert(1)</script>\n![remote](https://evil.com/a.png)\n![local](assets/pic.png)\n- [x] 已完成\n";
    let parsed = parse_markdown(md);
    assert_eq!(parsed.headings.len(), 1);
    assert_eq!(parsed.headings[0].title, "标题一");
    assert!(
        parsed
            .blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::Paragraph(p) if p.contains("&lt;script&gt;")))
    );
    assert!(
        parsed
            .blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::ImageBlocked { .. }))
    );
    assert!(
        parsed.blocks.iter().any(
            |b| matches!(b, MarkdownBlock::LocalImage { path, .. } if path == "assets/pic.png")
        )
    );
    assert!(
        parsed
            .blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::TaskItem { checked: true, .. }))
    );

    // 顺带校验 TextPosition 基本导入使用
    let p = TextPosition::new(0, 0);
    assert_eq!(p.line, 0);
}

#[test]
fn markdown_parses_gfm_table_hr_and_sanitizes_unsafe_links() {
    let md = "| 名称 | 状态 |\n| :--- | ---: |\n| LSP | 就绪 |\n| PTY | 保活 |\n\n---\n\n[点我](javascript:alert(1)) 与 [官网](https://example.com)\n";
    let parsed = parse_markdown(md);
    assert!(parsed.blocks.iter().any(|b| matches!(
        b,
        MarkdownBlock::Table { headers, rows }
            if headers == &vec!["名称".to_string(), "状态".to_string()]
            && rows.len() == 2
            && rows[0] == vec!["LSP".to_string(), "就绪".to_string()]
    )));
    assert!(
        parsed
            .blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::HorizontalRule))
    );
    assert!(parsed.blocks.iter().any(|b| matches!(
        b,
        MarkdownBlock::Paragraph(p)
            if p.contains("blocked:unsafe-link") && p.contains("外链·无referrer: https://example.com")
    )));
}

#[test]
fn replacing_a_completion_range_keeps_the_original_caret_on_undo() {
    let mut doc = EditorDocument::from_text("🦀name");
    let mut cursors = CursorSet::single(6);
    let revision = doc.revision();
    assert!(!doc.replace_range(&mut cursors, 2..6, "bad"));
    assert!(!doc.replace_range(&mut cursors, 4..12, "bad"));
    assert_eq!(doc.revision(), revision);
    assert!(doc.replace_range(&mut cursors, 4..8, "名称"));
    assert_eq!(doc.export_string(), "🦀名称");
    assert_eq!(cursors.primary(), 10);
    assert!(doc.undo(&mut cursors));
    assert_eq!(doc.export_string(), "🦀name");
    assert_eq!(cursors.primary(), 6);
    assert!(cursors.selection().is_none());
    assert!(doc.redo(&mut cursors));
    assert_eq!(doc.export_string(), "🦀名称");
}

#[test]
fn formatting_edits_are_checked_together_and_undo_as_one_step() {
    let mut doc = EditorDocument::from_text("🦀a  b   c");
    let mut cursors = CursorSet::single(8);
    for edits in [
        vec![(5..7, " ".into()), (6..9, "oops".into())],
        vec![(1..3, "bad".into()), (5..7, " ".into())],
        vec![(5..7, " ".into()), (8..88, "bad".into())],
    ] {
        assert!(doc.apply_edits(&mut cursors, edits).is_err());
        assert_eq!(doc.export_string(), "🦀a  b   c");
        assert!(!doc.undo(&mut cursors));
    }
    let edits = vec![(8..11, " ".into()), (5..7, " ".into())];
    assert_eq!(doc.apply_edits(&mut cursors, edits), Ok(2));
    assert_eq!(doc.export_string(), "🦀a b c");
    assert_eq!(cursors.primary(), 7);
    assert!(doc.undo(&mut cursors));
    assert_eq!(doc.export_string(), "🦀a  b   c");
    assert_eq!(cursors.primary(), 8);
    assert!(doc.redo(&mut cursors));
    assert_eq!(doc.export_string(), "🦀a b c");
}
