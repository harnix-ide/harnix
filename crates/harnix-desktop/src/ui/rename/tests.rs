use super::*;
use harnix_protocol::{FsReadResp, LspTextEdit, WorkspaceAccess};

fn remote_rename() -> (DesktopState, Box<LspQueryResp>) {
    let mut s = DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
    let remote = RemoteTarget {
        host: "example".into(),
        remote_workspace: "/work".into(),
        ..Default::default()
    };
    s.remote = Some(remote.clone());
    s.snapshot.connected = true;
    s.snapshot.is_remote = true;
    let mut resp = LspQueryResp::default();
    for (path, text, col) in [
        ("main.go", "🦀 Twice()", 3),
        ("math.go", "func Twice() {}", 5),
    ] {
        let open = path == "main.go";
        let digest = compute_sha256_hex(text.as_bytes());
        let mut disk = FsReadResp {
            size_bytes: text.len() as u64,
            modified_ms: 42,
            sha256: digest.clone(),
            ..Default::default()
        };
        if open {
            s.tabs.push(TabDoc::from_remote(
                path.into(),
                42,
                EditorDocument::from_text(text),
                remote.clone(),
            ));
        } else {
            disk.content = text.as_bytes().to_vec();
        }
        resp.rename_files.push(LspRenameFile {
            rel_path: path.into(),
            disk: Some(disk),
            open_sha256: if open { digest } else { String::new() },
        });
        resp.edits.push(LspTextEdit {
            file_path: path.into(),
            start_col_utf16: col,
            end_col_utf16: col + 5,
            new_text: "Double".into(),
            ..Default::default()
        });
    }
    s.move_to_location(TextPosition::new(0, 5), None);
    s.execute_command("lsp.rename", None);
    assert_eq!(s.rename.old, "Twice");
    s.rename.request.query = "Double".into();
    (s, Box::new(resp))
}

#[test]
fn invalid_rename_never_touches_the_first_file() {
    for case in 0..8 {
        let (mut s, mut resp) = remote_rename();
        match case {
            0 => resp.edits[1].end_col_utf16 = 100,
            1 => resp.edits.push(resp.edits[1].clone()),
            2 => resp.edits[1].new_text = "Other".into(),
            3 => resp.edits[0].start_col_utf16 = 1,
            4 => resp.rename_files[1].disk.as_mut().unwrap().content[5] = b'a',
            5 => {
                resp.rename_files[1].rel_path = "../math.go".into();
                resp.edits[1].file_path = "../math.go".into();
            }
            6 => {
                resp.rename_files.remove(1);
            }
            _ => {
                resp.edits.remove(0);
                resp.rename_files.remove(0);
            }
        }
        assert!(s.finish_rename(resp).is_err(), "场景 {case}");
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.tabs[0].doc.export_string(), "🦀 Twice()");
    }
}

#[test]
fn rename_rechecks_permissions_and_contents_before_applying() {
    for case in 0..7 {
        let (mut s, mut resp) = remote_rename();
        s.finish_rename(resp.clone()).unwrap();
        assert!(s.rename.preview.is_some());
        assert_eq!(s.tabs.len(), 1);
        match case {
            0 => resp.rename_files[1].disk.as_mut().unwrap().modified_ms += 1,
            1 => s.tabs[0].remote_modified_ms += 1,
            2 => s.tabs[0].saving = Some(1),
            3 => {
                s.access.state = Some(WorkspaceAccess {
                    canonical_root: "/work".into(),
                    blocked_paths: vec!["/work/math.go".into()],
                    ..Default::default()
                })
            }
            4 => s.tabs[0].conflicted = true,
            5 => s.remote.as_mut().unwrap().host = "other".into(),
            _ => {
                resp.edits.pop();
                resp.rename_files.pop();
            }
        }
        assert!(s.finish_rename(resp).is_err(), "场景 {case}");
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.tabs[0].doc.export_string(), "🦀 Twice()");
    }
}

#[test]
fn remote_rename_keeps_unsaved_text_and_discards_canceled_replies() {
    let (mut s, mut resp) = remote_rename();
    let tab = &mut s.tabs[0];
    tab.cursors.set_single(tab.doc.byte_len());
    tab.doc.insert_at_cursors(&mut tab.cursors, " // 草稿");
    resp.rename_files[0].open_sha256 = compute_sha256_hex(tab.doc.export_string().as_bytes());
    s.move_to_location(TextPosition::new(0, 5), None);
    s.open_rename(None);
    s.rename.request.query = "Double".into();
    s.finish_rename(resp.clone()).unwrap();
    s.rename.pending = Some(2);
    s.dialog = None;
    s.receive_assist(2, Ok(resp.clone()));
    assert_eq!(s.tabs.len(), 1);
    assert_eq!(s.tabs[0].doc.export_string(), "🦀 Twice() // 草稿");
    s.open_rename(None);
    s.rename.request.query = "Double".into();
    s.finish_rename(resp.clone()).unwrap();
    s.finish_rename(resp).unwrap();
    assert_eq!(s.tabs[0].doc.export_string(), "🦀 Double() // 草稿");
    assert_eq!(s.tabs[1].doc.export_string(), "func Double() {}");
    assert_eq!(s.tabs[1].remote_origin, s.remote);
    assert_eq!(s.tabs[1].remote_rel_path.as_deref(), Some("math.go"));
    assert_eq!(s.tabs[1].remote_modified_ms, 42);
    s.execute_command("editor.undo", None);
    assert_eq!(s.tabs[0].doc.export_string(), "🦀 Twice() // 草稿");
    assert!(s.tabs[0].doc.is_dirty());
}
