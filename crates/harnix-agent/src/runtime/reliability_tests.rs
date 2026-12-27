use super::*;

fn runtime(root: &Path) -> Arc<AgentRuntime> {
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    AgentRuntime::open(
        ws,
        root.join("state"),
        root.join("ckpt.json"),
        AgentRuntimeConfig::default(),
    )
    .unwrap()
}

fn provenance(ws: &Path) -> TaskProvenance {
    TaskProvenance {
        task_id: "t-adv".into(),
        workspace_root: ws.display().to_string(),
        role: "implementer".into(),
        prompt: "stack".into(),
        model_binding: ModelBinding {
            provider: "ollama".into(),
            model: "test".into(),
            source_layer: "test".into(),
            fallbacks: vec![],
            warnings: vec![],
        },
        selected_provider: String::new(),
        selected_model: String::new(),
        reasoning_effort: ReasoningEffort::Auto,
        egress_mode: DataEgressMode::LocalOnly,
        loaded_instructions: vec![],
        degradations: vec![],
        messages: vec![],
        tool_records: vec![],
        patch_ids: vec![],
        snapshot_ids: vec![],
        assistant_summary: String::new(),
        total_input_tokens: 0,
        total_output_tokens: 0,
        total_cache_read_tokens: 0,
        total_cache_write_tokens: 0,
        status: "running".into(),
        error: None,
        created_ms: now_unix_ms(),
        finished_ms: None,
        task_plan: vec![],
        modified_files: vec![],
        verification_status: "none".into(),
        last_verification_command: None,
        session_id: None,
        structured_output: None,
        estimated_cost_usd: 0.0,
    }
}

#[test]
fn project_context_finds_transitive_dependents_and_renamed_dependencies() {
    let root = tempfile::tempdir().unwrap();
    let rt = runtime(root.path());
    let ws = &rt.workspace_canon;
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers = ['base', 'middle', 'ui', 'other']\n",
    )
    .unwrap();
    for (dir, dep) in [
        ("base", ""),
        ("middle", "alias = { path = '../base', package = 'base' }"),
        ("ui", "middle = { path = '../middle' }"),
        ("other", ""),
    ] {
        fs::create_dir_all(ws.join(dir).join("src")).unwrap();
        fs::write(ws.join(dir).join("src/lib.rs"), "").unwrap();
        fs::write(
            ws.join(dir).join("Cargo.toml"),
            format!("[package]\nname = '{dir}'\nversion = '0.1.0'\n[dependencies]\n{dep}\n"),
        )
        .unwrap();
    }
    let detail = rt.tool_project_context("base/src/lib.rs").unwrap();
    assert!(
        detail.contains("middle") && detail.contains("ui"),
        "{detail}"
    );
    assert!(!detail.contains("other"));
}

#[tokio::test]
async fn first_write_waits_for_unseen_directory_rules() {
    let root = tempfile::tempdir().unwrap();
    let rt = runtime(root.path());
    let ws = &rt.workspace_canon;
    fs::create_dir(ws.join("ui")).unwrap();
    fs::write(ws.join("ui/AGENTS.md"), "Read the style guide first").unwrap();
    let mut prov = provenance(ws);
    let mut writes = vec![];
    let rec = rt
        .execute_tool_recording_writes(
            "t-adv",
            None,
            ExecutionMode::Execute,
            "w1",
            "fs_write",
            &json!({"path":"ui/new/component.rs", "content":"old choice"}),
            &AgentRuntimeConfig::default(),
            &[],
            None,
            None,
            None,
            &mut prov,
            &mut writes,
        )
        .await;
    assert!(!ws.join("ui/new/component.rs").exists());
    assert!(rec.is_error && rec.output.contains("Read the style guide first"));
    assert!(writes.is_empty() && prov.snapshot_ids.is_empty());
}

#[tokio::test]
async fn undo_preserves_independent_edits_even_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let rt = runtime(root.path());
    let ws = rt.workspace_canon.clone();
    fs::write(ws.join("a.rs"), "A\nB\nC\nD\n").unwrap();
    fs::write(ws.join("other.rs"), "initial").unwrap();
    let mut prov = provenance(&ws);
    rt.apply_or_propose_write(
        "t-adv",
        None,
        ExecutionMode::Execute,
        "a.rs",
        "changed\nB\nC\nD\n",
        "",
        &[],
        &mut prov,
    )
    .await
    .unwrap();
    fs::write(ws.join("a.rs"), "changed\nB\nC\nuser\n").unwrap();
    fs::write(ws.join("other.rs"), "user").unwrap();
    fs::write(ws.join("new.rs"), "user").unwrap();
    drop(rt);
    let reopened = runtime(root.path());
    reopened
        .rollback_snapshot(&prov.snapshot_ids[0], true)
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(ws.join("other.rs")).unwrap(), "user");
    assert_eq!(fs::read_to_string(ws.join("new.rs")).unwrap(), "user");
    assert_eq!(
        fs::read_to_string(ws.join("a.rs")).unwrap(),
        "A\nB\nC\nuser\n"
    );
}

#[tokio::test]
async fn undo_conflict_keeps_all_files_untouched() {
    let root = tempfile::tempdir().unwrap();
    let rt = runtime(root.path());
    let ws = &rt.workspace_canon;
    let mut prov = provenance(ws);
    let mut writes = vec![];
    let rec = rt.execute_tool_recording_writes(
        "t-adv", None, ExecutionMode::Execute, "w", "apply_patch",
        &json!({"patch":"*** Begin Patch\n*** Add File: a.rs\n+one\n*** Add File: b.rs\n+two\n*** End Patch"}),
        &AgentRuntimeConfig::default(), &[], None, None, None, &mut prov, &mut writes
    ).await;
    assert!(!rec.is_error, "{}", rec.output);
    fs::write(ws.join("b.rs"), "user").unwrap();
    let result = rt.rollback_snapshot(&prov.snapshot_ids[0], true).await;
    assert!(result.unwrap_err().contains("b.rs"));
    assert!(ws.join("a.rs").exists());
    assert_eq!(fs::read_to_string(ws.join("b.rs")).unwrap(), "user");
}

#[test]
fn single_line_to_multiline_keeps_crlf() {
    assert_eq!(
        apply_edit_to_text("a", "a\r\nb\r\n", "a", "x\ny", false).unwrap(),
        "x\r\ny\r\nb\r\n"
    );
}

#[tokio::test]
async fn pending_delete_survives_restart_and_differs_from_empty_write() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let ws = &rt.workspace_canon;
    fs::write(ws.join("remove"), "content").unwrap();
    fs::write(ws.join("keep"), "content").unwrap();
    rt.tool_fs_delete(
        "del",
        None,
        ExecutionMode::Advisor,
        "remove",
        "remove",
        &[],
        &mut provenance(ws),
    )
    .await
    .unwrap();
    rt.tool_propose_patch("keep", "keep", "", "[删除请求] fake")
        .await
        .unwrap();
    rt.shutdown().await;
    drop(rt);
    let rt = runtime(tmp.path());
    let patches = rt.status_snapshot().await.pending_patches;
    assert_eq!(patches.len(), 2);
    let items: Vec<_> = patches
        .iter()
        .map(|p| PatchBatchItem {
            patch_id: p.patch_id.clone(),
            approval_token: p.approval_token.clone(),
            accepted_hunks: vec![],
        })
        .collect();
    assert!(
        rt.decide_patches_batch(&items, true, false, &[])
            .await
            .is_err()
    );
    let (applied, _, blocked) = rt
        .decide_patches_batch(&items, true, true, &[])
        .await
        .unwrap();
    assert_eq!(applied.len(), 2);
    assert!(blocked.is_empty());
    assert!(!rt.workspace_canon.join("remove").exists());
    assert_eq!(fs::read(rt.workspace_canon.join("keep")).unwrap(), b"");
    rt.shutdown().await;
    drop(rt);
    assert!(
        runtime(tmp.path())
            .status_snapshot()
            .await
            .pending_patches
            .is_empty()
    );
}

#[tokio::test]
async fn approved_delete_removes_even_empty_file() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let ws = &rt.workspace_canon;
    fs::write(ws.join("remove"), "").unwrap();
    rt.tool_fs_delete(
        "del",
        None,
        ExecutionMode::Advisor,
        "remove",
        "remove",
        &[],
        &mut provenance(ws),
    )
    .await
    .unwrap();
    let patch = rt.status_snapshot().await.pending_patches.remove(0);
    rt.decide_patch(&patch.patch_id, true, true, &patch.approval_token, &[])
        .await
        .unwrap();
    assert!(!ws.join("remove").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn executable_mode_survives_direct_and_reviewed_edit() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let file = rt.workspace_canon.join("run.sh");
    fs::write(&file, "old\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    rt.apply_or_propose_write(
        "write",
        None,
        ExecutionMode::Execute,
        "run.sh",
        "new\n",
        "edit",
        &[],
        &mut provenance(&rt.workspace_canon),
    )
    .await
    .unwrap();
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let patch = rt
        .tool_propose_patch("review", "run.sh", "again\n", "edit")
        .await
        .unwrap();
    rt.decide_patch(&patch.patch_id, true, true, &patch.approval_token, &[])
        .await
        .unwrap();
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[tokio::test]
async fn stale_multi_edit_never_overwrites_newer_version() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let ws = &rt.workspace_canon;
    let file = ws.join("target.rs");
    fs::write(&file, "concurrent").unwrap();
    let plan = vec![(
        "target.rs".to_string(),
        file.clone(),
        "old".into(),
        "lost".into(),
    )];
    let result = rt
        .apply_multi_file_contents(
            "a",
            None,
            ExecutionMode::Execute,
            "edit",
            plan,
            &[],
            &mut provenance(ws),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "concurrent");
}

#[tokio::test]
async fn creation_conflicts_with_concurrently_created_empty_file() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let p = rt
        .tool_propose_patch("create", "file.rs", "new", "add")
        .await
        .unwrap();
    fs::write(rt.workspace_canon.join("file.rs"), "").unwrap();
    assert!(rt.patch_disk_conflict(&p).is_some());
    assert!(
        rt.decide_patch(&p.patch_id, true, true, &p.approval_token, &[])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn reread_required_for_stale_whole_file_write() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let file = rt.workspace_canon.join("lib.rs");
    let mut prov = provenance(&rt.workspace_canon);
    let cfg = AgentRuntimeConfig::default();
    let args = json!({"path":"lib.rs","content":"first"});
    fs::write(&file, "initial").unwrap();
    for (task, tool, conflict) in [
        ("a", "fs_read", false),
        ("b", "fs_write", false),
        ("a", "fs_write", true),
        ("a", "fs_read", false),
        ("a", "fs_write", false),
    ] {
        let mut req = args.clone();
        if task == "b" {
            req["content"] = json!("second");
        }
        let rec = rt
            .execute_agent_tool(
                task,
                None,
                ExecutionMode::Execute,
                "call",
                tool,
                &req,
                &cfg,
                &[],
                None,
                None,
                &mut prov,
            )
            .await;
        assert_eq!(rec.is_error, conflict, "{task} {tool}: {}", rec.output);
        if conflict {
            assert_eq!(fs::read_to_string(&file).unwrap(), "second");
        }
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "first");
}

#[tokio::test]
async fn worktree_collects_rename_large_file_and_merges_local_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let other = tempfile::tempdir().unwrap();
    let child = runtime(other.path());
    let ws = &rt.workspace_canon;
    let wt = &child.workspace_canon;
    for root in [ws, wt] {
        fs::write(root.join("old name"), "original").unwrap();
        fs::write(root.join("both"), "first\nmiddle\nlast\n").unwrap();
    }
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(wt)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.org",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "-qm",
        "base",
    ]);
    // Windows 文件名不能包含 `>`，保留中文、空格和连字符，在 Windows 上换一个合法名字。
    let renamed = if cfg!(windows) {
        "新 - 文件"
    } else {
        "新 -> 文件"
    };
    fs::rename(wt.join("old name"), wt.join(renamed)).unwrap();
    fs::write(wt.join("large"), "x".repeat(530_000)).unwrap();
    fs::write(ws.join("both"), "ours\nmiddle\nlast\n").unwrap();
    fs::write(wt.join("both"), "theirs\nmiddle\nlast\n").unwrap();
    assert!(
        rt.collect_worktree(&child, "HEAD", "task", &[], "change")
            .await
            .is_err()
    );
    assert!(rt.pending_patches.lock().await.is_empty());
    fs::write(wt.join("both"), "first\nmiddle\ntheirs\n").unwrap();
    let changes = rt
        .collect_worktree(&child, "HEAD", "task", &[], "change")
        .await
        .unwrap();
    assert_eq!(changes.len(), 4);
    assert!(changes.iter().any(|p| p.rel_path == "old name" && p.delete));
    assert!(
        changes
            .iter()
            .any(|p| p.rel_path == renamed && p.new_content == "original")
    );
    assert!(
        changes
            .iter()
            .any(|p| p.rel_path == "both" && p.new_content == "ours\nmiddle\ntheirs\n")
    );
    assert!(
        changes
            .iter()
            .any(|p| p.rel_path == "large" && p.new_content.len() == 530_000)
    );
    assert_eq!(
        fs::read_to_string(ws.join("both")).unwrap(),
        "ours\nmiddle\nlast\n"
    );
}

#[tokio::test]
async fn competing_patches_cannot_overwrite_each_other() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let file = rt.workspace_canon.join("same");
    fs::write(&file, "base").unwrap();
    let a = rt
        .tool_propose_patch("a", "same", "one", "edit")
        .await
        .unwrap();
    let b = rt
        .tool_propose_patch("b", "same", "two", "edit")
        .await
        .unwrap();
    let items: Vec<_> = [&a, &b]
        .iter()
        .map(|p| PatchBatchItem {
            patch_id: p.patch_id.clone(),
            approval_token: p.approval_token.clone(),
            accepted_hunks: vec![],
        })
        .collect();
    assert!(
        rt.decide_patches_batch(&items, true, true, &[])
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "base");
    let (first, second) = tokio::join!(
        rt.decide_patch(&a.patch_id, true, true, &a.approval_token, &[]),
        rt.decide_patch(&b.patch_id, true, true, &b.approval_token, &[])
    );
    assert_ne!(first.is_ok(), second.is_ok());
    let expected = if first.is_ok() { "one" } else { "two" };
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
}

#[tokio::test]
async fn queue_save_failure_restores_files_and_keeps_token_usable() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let file = rt.workspace_canon.join("script");
    fs::write(&file, "before").unwrap();
    let p = rt
        .tool_propose_patch("a", "script", "after", "edit")
        .await
        .unwrap();
    let store = tmp.path().join("state/pending.enc");
    let backup = tmp.path().join("state/backup");
    fs::rename(&store, &backup).unwrap();
    fs::create_dir(&store).unwrap();
    assert!(
        rt.decide_patch(&p.patch_id, true, true, &p.approval_token, &[])
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "before");
    fs::remove_dir(&store).unwrap();
    fs::rename(&backup, &store).unwrap();
    rt.decide_patch(&p.patch_id, true, true, &p.approval_token, &[])
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "after");
}

#[tokio::test]
async fn missing_read_does_not_allow_overwrite_after_creation() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let ws = &rt.workspace_canon;
    assert!(rt.tool_fs_read_range("a", "new", None, None).is_err());
    fs::write(ws.join("new"), "created").unwrap();
    let result = rt
        .apply_or_propose_write(
            "a",
            None,
            ExecutionMode::Execute,
            "new",
            "changed",
            "write",
            &[],
            &mut provenance(ws),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(ws.join("new")).unwrap(), "created");
}

#[test]
fn lossy_summary_keeps_original_goal_and_latest_user_correction() {
    let messages = vec![
        ChatMessage::text(ChatRole::System, "sys"),
        ChatMessage::text(
            ChatRole::User,
            "修复预览，不能改变快捷键\n\n<ide_live_context note=\"old\">PRIVATE_TERM</ide_live_context>",
        ),
        ChatMessage::text(ChatRole::Assistant, "开始"),
        ChatMessage::text(ChatRole::User, "[用户运行中补充指令]\n只改桌面端"),
        ChatMessage::text(ChatRole::Assistant, "继续"),
        ChatMessage::text(ChatRole::User, "跑测试"),
    ];
    let state = CompactionState {
        anchor_message_index: 5,
        pruned_before_index: 5,
        summary: "预览待修复".into(),
        mode: "llm".into(),
        compacted_at_ms: 42,
        saved_chars: 0,
    };
    let active = build_active_context_messages(&messages, Some(&state));
    let texts = active
        .iter()
        .map(|m| {
            m.content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    assert!(texts[1].contains("不能改变快捷键"));
    assert!(texts[1].contains("只改桌面端"));
    assert!(!texts.join("").contains("PRIVATE_TERM"));
    assert_eq!(texts.last().unwrap(), "跑测试");
}

#[test]
fn terminal_context_is_absent_from_session_and_task_logs() {
    let root = tempfile::tempdir().unwrap();
    let rt = runtime(root.path());
    let mut prov = provenance(&rt.workspace_canon);
    prov.messages.push(ChatMessage::text(
        ChatRole::User,
        "检查构建\n\n<ide_live_context note=\"test\">PRIVATE_TERMINAL_LINE</ide_live_context>",
    ));
    rt.save_provenance(&prov).unwrap();
    let persisted = rt.load_provenance("t-adv").unwrap();
    let contents = serde_json::to_string(&persisted.messages).unwrap();
    assert!(contents.contains("检查构建"));
    assert!(!contents.contains("PRIVATE_TERMINAL_LINE"));
    assert!(
        serde_json::to_string(&prov.messages)
            .unwrap()
            .contains("PRIVATE_TERMINAL_LINE")
    );
}

#[tokio::test]
async fn unreadable_session_is_not_replaced_by_a_new_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let path = rt.sessions_dir.join("broken.json");
    fs::write(&path, "{").unwrap();
    let req = serde_json::from_value(json!({
        "workspace_root": rt.workspace_root, "session_id":"broken", "prompt":"继续",
        "mode": ExecutionMode::Execute, "role":"implementer","extra_instruction_files":[],
        "dirty_files":[],"enable_package_proxy":false,"proxy_offline_only":true
    }))
    .unwrap();
    let err = rt.start_session_turn(req).await.unwrap_err();
    assert!(err.contains("broken"), "{err}");
    assert_eq!(fs::read_to_string(path).unwrap(), "{");
}
