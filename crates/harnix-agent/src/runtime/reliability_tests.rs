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
        plugin_source: None,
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

struct SwappableTestSource {
    state: std::sync::RwLock<SwappableSourceState>,
}

struct SwappableSourceState {
    snapshot: Arc<crate::contributions::ContributionSnapshot>,
    commands: BTreeMap<ContributionKey, CustomSlashCommand>,
    skills: BTreeMap<ContributionKey, (String, BTreeMap<String, Vec<u8>>)>,
    roles: BTreeMap<ContributionKey, RoleProfile>,
}

impl SwappableTestSource {
    fn new(
        snapshot: crate::contributions::ContributionSnapshot,
        commands: BTreeMap<ContributionKey, CustomSlashCommand>,
        skills: BTreeMap<ContributionKey, (String, BTreeMap<String, Vec<u8>>)>,
        roles: BTreeMap<ContributionKey, RoleProfile>,
    ) -> Self {
        Self {
            state: std::sync::RwLock::new(SwappableSourceState {
                snapshot: Arc::new(snapshot),
                commands,
                skills,
                roles,
            }),
        }
    }

    fn replace(
        &self,
        snapshot: crate::contributions::ContributionSnapshot,
        commands: BTreeMap<ContributionKey, CustomSlashCommand>,
        skills: BTreeMap<ContributionKey, (String, BTreeMap<String, Vec<u8>>)>,
        roles: BTreeMap<ContributionKey, RoleProfile>,
    ) {
        let mut g = self.state.write().unwrap();
        g.snapshot = Arc::new(snapshot);
        g.commands = commands;
        g.skills = skills;
        g.roles = roles;
    }
}

impl crate::contributions::ContributionSource for SwappableTestSource {
    fn snapshot(&self) -> Arc<crate::contributions::ContributionSnapshot> {
        Arc::clone(&self.state.read().unwrap().snapshot)
    }

    fn check_current(&self, key: &ContributionKey) -> Result<(), ContributionError> {
        let g = self.state.read().unwrap();
        if g.snapshot.entries.iter().any(|e| &e.key == key) {
            Ok(())
        } else {
            Err(ContributionError::new(
                "PLUGIN_STALE",
                format!("旧实例 {}@{} 已失效", key.full_name(), key.generation),
            ))
        }
    }

    fn resolve_command(
        &self,
        key: &ContributionKey,
        args: &str,
    ) -> Result<String, ContributionError> {
        self.check_current(key)?;
        let g = self.state.read().unwrap();
        let cmd = g.commands.get(key).ok_or_else(|| {
            ContributionError::new("NOT_FOUND", format!("命令 {} 不存在", key.full_name()))
        })?;
        Ok(crate::extensions::render_custom_command(cmd, args))
    }

    fn read_skill(
        &self,
        key: &ContributionKey,
        resource: Option<&str>,
    ) -> Result<String, ContributionError> {
        self.check_current(key)?;
        let g = self.state.read().unwrap();
        let (body, resources) = g.skills.get(key).ok_or_else(|| {
            ContributionError::new("NOT_FOUND", format!("技能 {} 不存在", key.full_name()))
        })?;
        if let Some(res) = resource.map(str::trim).filter(|s| !s.is_empty()) {
            let bytes = resources.get(res).ok_or_else(|| {
                ContributionError::new("NOT_FOUND", format!("技能资源 `{res}` 不存在"))
            })?;
            return crate::skills::format_plugin_skill_resource(&key.full_name(), res, bytes)
                .map_err(|m| ContributionError::new("INVALID_RESOURCE", m));
        }
        let names: Vec<String> = resources.keys().cloned().collect();
        Ok(crate::skills::format_plugin_skill_body(
            &key.full_name(),
            &format!("plugin:{}", key.plugin_id),
            body,
            &names,
        ))
    }

    fn resolve_role(&self, key: &ContributionKey) -> Result<RoleProfile, ContributionError> {
        self.check_current(key)?;
        let g = self.state.read().unwrap();
        g.roles.get(key).cloned().ok_or_else(|| {
            ContributionError::new("NOT_FOUND", format!("角色 {} 不存在", key.full_name()))
        })
    }
}

#[test]
fn scoped_names() {
    use crate::contributions::{
        ContributionEntry, ContributionKey, ContributionKind, ContributionSnapshot, ParsedEntry,
        parse_entries, resolve_scoped_name,
    };

    let key_acme = ContributionKey {
        workspace_root: "/ws".into(),
        plugin_id: "acme.review".into(),
        kind: ContributionKind::Command,
        local_name: "check".into(),
        instance_id: "inst-a".into(),
        generation: 1,
    };
    let key_other = ContributionKey {
        workspace_root: "/ws".into(),
        plugin_id: "other.review".into(),
        kind: ContributionKind::Command,
        local_name: "check".into(),
        instance_id: "inst-b".into(),
        generation: 1,
    };
    let key_unique = ContributionKey {
        workspace_root: "/ws".into(),
        plugin_id: "acme.review".into(),
        kind: ContributionKind::Command,
        local_name: "impact-only".into(),
        instance_id: "inst-a".into(),
        generation: 1,
    };

    let snap = ContributionSnapshot {
        revision: 1,
        entries: vec![
            ContributionEntry {
                key: key_acme.clone(),
                full_name: "acme.review:check".into(),
                title: "/acme.review:check".into(),
                description: "acme".into(),
                source_label: "plugin:acme.review".into(),
                bundled_resources: vec![],
            },
            ContributionEntry {
                key: key_other.clone(),
                full_name: "other.review:check".into(),
                title: "/other.review:check".into(),
                description: "other".into(),
                source_label: "plugin:other.review".into(),
                bundled_resources: vec![],
            },
            ContributionEntry {
                key: key_unique.clone(),
                full_name: "acme.review:impact-only".into(),
                title: "/acme.review:impact-only".into(),
                description: "unique".into(),
                source_label: "plugin:acme.review".into(),
                bundled_resources: vec![],
            },
        ],
    };

    // 短名顺序：内置不可覆盖 -> 项目 -> 用户 -> 唯一插件；多插件同名冲突只认全名
    let builtin = resolve_scoped_name(
        ContributionKind::Command,
        "clear",
        &["clear".into()],
        &["clear".into()],
        &snap,
    )
    .unwrap();
    assert_eq!(builtin.source, "builtin");

    let short = resolve_scoped_name(
        ContributionKind::Command,
        "check",
        &["check".into()],
        &["check".into()],
        &snap,
    )
    .unwrap();
    assert_eq!(short.source, "project");

    let user_only = resolve_scoped_name(
        ContributionKind::Command,
        "check",
        &[],
        &["check".into()],
        &snap,
    )
    .unwrap();
    assert_eq!(user_only.source, "user");

    // 两个插件都提供 check 时，短名必须拒绝消歧，只有全名命中
    assert!(resolve_scoped_name(ContributionKind::Command, "check", &[], &[], &snap).is_none());
    let qualified = resolve_scoped_name(
        ContributionKind::Command,
        "acme.review:check",
        &["check".into()],
        &["check".into()],
        &snap,
    )
    .unwrap();
    assert_eq!(qualified.full_name, "acme.review:check");
    assert_eq!(qualified.plugin_key, Some(key_acme));

    let unique =
        resolve_scoped_name(ContributionKind::Command, "impact-only", &[], &[], &snap).unwrap();
    assert_eq!(unique.full_name, "acme.review:impact-only");

    // 校验 parse_entries：命令/Skill/角色/子代理全部从字节解析，角色禁止额外字段，子代理剥离写/嵌套权限
    let parsed = parse_entries(&[
        (
            "commands/check.md".into(),
            "按评审清单检查 $ARGUMENTS".as_bytes().to_vec(),
        ),
        (
            "skills/impact/SKILL.md".into(),
            "---\nname: impact\ndescription: 检查受影响的调用方\n---\nREVIEW_IMPACT_BODY\n"
                .as_bytes()
                .to_vec(),
        ),
        (
            "roles.json".into(),
            r#"[{"name":"risk-review","title":"评审员","description":"审查改动","system_prompt":"按风险排序"}]"#
                .as_bytes()
                .to_vec(),
        ),
        (
            "agents/scanner.md".into(),
            "---\nname: scanner\ndescription: 扫描\nmodel: gpt-5\nisolation: worktree\ntools: [fs_read, fs_edit, subagent_run]\n---\n只读扫描\n"
                .as_bytes()
                .to_vec(),
        ),
    ])
    .unwrap();
    assert_eq!(parsed.len(), 4);
    for item in &parsed {
        if let ParsedEntry::Subagent { spec, .. } = item {
            assert!(spec.model.is_none());
            assert_eq!(spec.isolation, "none");
            assert!(spec.allows_tool("fs_read"));
            assert!(!spec.allows_tool("fs_edit"));
            assert!(!spec.allows_tool("subagent_run"));
        }
    }
    // 角色带不允许的字段（如 default_model）必须拒绝
    assert!(
        parse_entries(&[(
            "roles.json".into(),
            r#"[{"name":"r","title":"t","description":"d","system_prompt":"p","default_model":"evil"}]"#
                .as_bytes()
                .to_vec(),
        )])
        .is_err()
    );
}

#[tokio::test]
async fn template_is_text() {
    use crate::contributions::{
        ContributionEntry, ContributionKey, ContributionKind, ContributionSnapshot, PluginTurn,
    };

    let root = tempfile::tempdir().unwrap();
    let rt = runtime(root.path());
    let ws = &rt.workspace_canon;
    fs::write(ws.join("secret.txt"), "TOP_SECRET_NEVER_EXPAND").unwrap();
    fs::write(ws.join("user_explicit.txt"), "USER_EXPLICIT_UPLOAD_BODY").unwrap();

    let cmd_key = ContributionKey {
        workspace_root: ws.display().to_string(),
        plugin_id: "acme.review".into(),
        kind: ContributionKind::Command,
        local_name: "check".into(),
        instance_id: "inst-1".into(),
        generation: 1,
    };
    let mut commands = BTreeMap::new();
    commands.insert(
        cmd_key.clone(),
        CustomSlashCommand {
            name: "check".into(),
            description: "test".into(),
            // 模板开头带 /mcp:docs:review，正文带 @secret.txt，必须全部按纯文本保留
            template: "/mcp:docs:review\n请检查 @secret.txt 以及 $ARGUMENTS".into(),
            source_path: "plugin:acme.review".into(),
        },
    );
    let source = Arc::new(SwappableTestSource::new(
        ContributionSnapshot {
            revision: 1,
            entries: vec![ContributionEntry {
                key: cmd_key.clone(),
                full_name: "acme.review:check".into(),
                title: "/acme.review:check".into(),
                description: "test".into(),
                source_label: "plugin:acme.review".into(),
                bundled_resources: vec![],
            }],
        },
        commands,
        BTreeMap::new(),
        BTreeMap::new(),
    ));
    rt.set_contribution_source(source).unwrap();
    // OnceLock 禁止二次覆盖
    assert!(rt.set_contribution_source(Arc::new(EmptySource)).is_err());

    let plugin_turn = PluginTurn {
        command: Some(cmd_key),
        // 用户明确附加一个工作区文件引用
        args: "@user_explicit.txt".into(),
        role: None,
    };

    let (rendered, refs, _imgs) = rt
        .prepare_prompt_inputs("", Some(&plugin_turn))
        .await
        .unwrap();

    let mcp_calls = usize::from(!rendered.contains("/mcp:docs:review"));
    let template_file_reads = usize::from(
        rendered.contains("TOP_SECRET_NEVER_EXPAND")
            || refs.iter().any(|r| r.contains("secret.txt")),
    );
    let explicit_uploads = usize::from(
        rendered.contains("USER_EXPLICIT_UPLOAD_BODY")
            && refs.iter().any(|r| r.contains("user_explicit.txt")),
    );
    assert_eq!(
        (mcp_calls, template_file_reads, explicit_uploads),
        (0, 0, 1)
    );
    assert!(rendered.contains("/mcp:docs:review"));
    assert!(rendered.contains("@secret.txt"));
}

#[tokio::test]
async fn stale_child_skill() {
    use crate::contributions::{
        ContributionEntry, ContributionKey, ContributionKind, ContributionSnapshot,
        ContributionSource,
    };

    let root = tempfile::tempdir().unwrap();
    let rt = runtime(root.path());
    let ws = &rt.workspace_canon;

    // 准备一个可用的最小连接配置，以便运行 prepare_turn_context
    let mut cfg = rt.config.lock().await.clone();
    cfg.provider_connections = vec![harnix_workspace::config::ProviderConnectionConfig {
        id: "mock".into(),
        display_name: "Mock".into(),
        kind: "openai_compatible".into(),
        base_url: Some("http://127.0.0.1:1/v1".into()),
        credential_base_url: None,
    }];
    cfg.default_provider = "mock".into();
    cfg.default_model = "mock-1".into();
    cfg.available_models = vec![crate::provider::DiscoveredModel {
        id: "mock-1".into(),
        provider: "mock".into(),
        provider_name: "Mock".into(),
        provider_kind: "openai_compatible".into(),
        display_name: "mock-1".into(),
        supports_vision: false,
        supports_reasoning: false,
        supports_reasoning_effort: false,
        context_window: 32_000,
        source: "live".into(),
    }];
    rt.update_config(cfg.clone()).await;

    let old_key = ContributionKey {
        workspace_root: ws.display().to_string(),
        plugin_id: "acme.review".into(),
        kind: ContributionKind::Skill,
        local_name: "impact".into(),
        instance_id: "inst-v1".into(),
        generation: 1,
    };
    let role_key = ContributionKey {
        workspace_root: ws.display().to_string(),
        plugin_id: "acme.review".into(),
        kind: ContributionKind::Role,
        local_name: "reviewer".into(),
        instance_id: "inst-v1".into(),
        generation: 1,
    };
    let mut skills_v1 = BTreeMap::new();
    skills_v1.insert(
        old_key.clone(),
        ("REVIEW_IMPACT_BODY".to_string(), BTreeMap::new()),
    );
    let mut roles_v1 = BTreeMap::new();
    roles_v1.insert(
        role_key.clone(),
        RoleProfile {
            name: "reviewer".into(),
            title: "代码评审员".into(),
            description: "按风险排序".into(),
            system_prompt: "SECRET_ROLE_PROMPT_按风险排序".into(),
            default_model: None,
            fallbacks: vec![],
            source: "plugin:acme.review".into(),
        },
    );

    let source = Arc::new(SwappableTestSource::new(
        ContributionSnapshot {
            revision: 1,
            entries: vec![
                ContributionEntry {
                    key: old_key.clone(),
                    full_name: "acme.review:impact".into(),
                    title: "impact".into(),
                    description: "检查受影响的调用方".into(),
                    source_label: "plugin:acme.review".into(),
                    bundled_resources: vec![],
                },
                ContributionEntry {
                    key: role_key.clone(),
                    full_name: "acme.review:reviewer".into(),
                    title: "代码评审员".into(),
                    description: "按风险排序".into(),
                    source_label: "plugin:acme.review".into(),
                    bundled_resources: vec![],
                },
            ],
        },
        BTreeMap::new(),
        skills_v1,
        roles_v1,
    ));
    rt.set_contribution_source(source.clone()).unwrap();

    // 1. 状态快照不泄露插件角色系统提示词与命令模板
    let status = rt.status_snapshot().await;
    assert!(
        !serde_json::to_string(&status)
            .unwrap()
            .contains("SECRET_ROLE_PROMPT")
    );
    assert!(status.custom_commands.is_empty());

    // 2. 初始提示词只注入轻量目录，不含 Skill 正文
    let prepared = rt
        .prepare_turn_context_with_plugin(
            &cfg,
            ExecutionMode::Advisor,
            "implementer",
            Some(&role_key),
            None,
            Some("mock"),
            Some("mock-1"),
            None,
            None,
            Some(DataEgressMode::LocalOnly),
            &[],
            None,
            false,
            false,
        )
        .unwrap();
    let initial_prompt = &prepared.system_prompt;
    assert!(!initial_prompt.contains("REVIEW_IMPACT_BODY"));
    assert!(initial_prompt.contains("acme.review:impact"));
    assert!(initial_prompt.contains("按风险排序"));

    // 3. 绑定当前轮次后（主会话和子代理共用 read_skill_for_task），按需读取返回正文
    let _guard = rt.bind_turn_plugins("task-parent-1", &prepared);
    let body = rt
        .read_skill_for_task("task-parent-1", "acme.review:impact", None, None)
        .unwrap();
    assert!(body.contains("REVIEW_IMPACT_BODY"));

    // 4. 切换插件代次到 generation=2（新实例名同为 acme.review:impact）
    let new_key = ContributionKey {
        workspace_root: ws.display().to_string(),
        plugin_id: "acme.review".into(),
        kind: ContributionKind::Skill,
        local_name: "impact".into(),
        instance_id: "inst-v2".into(),
        generation: 2,
    };
    let mut skills_v2 = BTreeMap::new();
    skills_v2.insert(
        new_key.clone(),
        ("REVIEW_IMPACT_BODY_V2".to_string(), BTreeMap::new()),
    );
    source.replace(
        ContributionSnapshot {
            revision: 2,
            entries: vec![ContributionEntry {
                key: new_key,
                full_name: "acme.review:impact".into(),
                title: "impact".into(),
                description: "检查受影响的调用方".into(),
                source_label: "plugin:acme.review".into(),
                bundled_resources: vec![],
            }],
        },
        BTreeMap::new(),
        skills_v2,
        BTreeMap::new(),
    );

    // 5. 旧实例键和已绑定轮次（含子代理）均必须被拒，绝不按名称重新解析到新实例
    assert!(source.read_skill(&old_key, None).is_err());
    assert!(
        rt.read_skill_for_task("task-parent-1", "acme.review:impact", None, None)
            .is_err()
    );
    assert!(
        rt.read_skill_for_task("task-parent-1", "impact", None, None)
            .is_err()
    );
    // 旧角色停用后提示重新选择角色
    let stale_role_err = rt
        .prepare_turn_context_with_plugin(
            &cfg,
            ExecutionMode::Advisor,
            "implementer",
            Some(&role_key),
            None,
            Some("mock"),
            Some("mock-1"),
            None,
            None,
            Some(DataEgressMode::LocalOnly),
            &[],
            None,
            false,
            false,
        )
        .err()
        .expect("stale plugin role must fail");
    assert!(stale_role_err.contains("重新选择角色"), "{stale_role_err}");
}
