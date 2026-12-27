//! 工作区文件读写、多模态读取、批量编辑、Codex `apply_patch` 与删除工具（从 `runtime.rs` 拆分）。

use super::*;

impl AgentRuntime {
    // 工具返回后模型才能看到新规则。这一批写入必须等下一次请求再决定。
    async fn check_write_instructions(
        &self,
        prov: &mut TaskProvenance,
        paths: &[String],
    ) -> Result<(), String> {
        let mut loaded = prov.loaded_instructions.iter().cloned().collect();
        let extras = self.config.lock().await.extra_instruction_files.clone();
        let mut remaining = 96 * 1024;
        let rules = discover_new_instructions_for_paths(
            &self.workspace_canon,
            paths,
            &extras,
            &mut loaded,
            &mut remaining,
        );
        if rules.is_empty() {
            return Ok(());
        }
        prov.loaded_instructions
            .extend(rules.iter().map(|i| i.rel_path.clone()));
        Err(format!(
            "本次没有写入。请先读下面的目录规则，再决定是否重新提交修改。{}",
            format_dynamic_instructions_notice(&rules)
        ))
    }

    pub(super) fn tool_fs_find(
        &self,
        pattern: &str,
        rel_path: &str,
        max_results: usize,
    ) -> Result<String, String> {
        let trimmed = rel_path.trim();
        let rel = if trimmed.is_empty() { "." } else { trimmed };
        let start = ensure_inside_workspace(&self.workspace_canon, Path::new(rel))
            .ok_or_else(|| format!("权限拒绝：目录 `{rel}` 越出工作区或不存在"))?;
        if !start.is_dir() {
            return Err(format!("`{rel}` 不是目录"));
        }
        let pat = pattern.trim().replace('\\', "/");
        if pat.is_empty() {
            return Err("fs_find 的 pattern 不能为空".to_string());
        }
        let cap = max_results.clamp(1, 300);
        // 归一化为工作区相对路径，避免绝对路径或 `src//sub` 导致 rg 输出无法与 match_path_pattern 对齐
        let rg_rel = start
            .strip_prefix(&self.workspace_canon)
            .ok()
            .map(|p| p.display().to_string().replace('\\', "/"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ".".to_string());
        let mut out = Vec::new();
        // 大仓库快路径：优先使用 `rg --files --hidden`（多线程且自动遵守 `.gitignore`），失败时无缝回退内置遍历
        let mut rg_cmd = std::process::Command::new("rg");
        rg_cmd
            .arg("--files")
            .arg("--hidden")
            .arg("--color=never")
            .arg("--path-separator")
            .arg("/")
            .arg("-g")
            .arg("!.git")
            .arg("-g")
            .arg("!target")
            .arg("-g")
            .arg("!node_modules");
        // 仅对安全且不含路径分隔符的通配符文件名下推 `--iglob`（与 match_wildcard 大小写无关语义一致）；
        // 普通子串可能命中目录名，含 `/` 或 `-`/`!` 开头模式统一由 Rust 端 match_path_pattern 精确过滤。
        let clean_pat = pat.trim_start_matches("./");
        if !clean_pat.contains('/')
            && !clean_pat.starts_with(['-', '!'])
            && clean_pat.contains(['*', '?'])
        {
            rg_cmd.arg("--iglob").arg(clean_pat);
        }
        rg_cmd
            .arg("--")
            .arg(&rg_rel)
            .current_dir(&self.workspace_canon)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut hit_cap = false;
        // rg --files 退出码 0 表示有匹配、1 表示无匹配（均为正常结束），仅缺失命令或退出码 >= 2 时回退遍历
        let rg_used = if let Ok(rg_out) = rg_cmd.output()
            && rg_out.status.code().is_some_and(|c| c == 0 || c == 1)
        {
            let text = String::from_utf8_lossy(&rg_out.stdout);
            for line in text.lines() {
                let norm = line.trim().strip_prefix("./").unwrap_or(line.trim());
                if norm.is_empty() {
                    continue;
                }
                if match_path_pattern(norm, &pat) {
                    out.push(norm.to_string());
                }
            }
            out.sort();
            if out.len() > cap {
                hit_cap = true;
                out.truncate(cap);
            }
            true
        } else {
            false
        };
        if !rg_used {
            collect_found_paths(&self.workspace_canon, &start, &pat, cap + 1, &mut out);
            out.sort();
            if out.len() > cap {
                hit_cap = true;
                out.truncate(cap);
            }
        }
        if out.is_empty() {
            Ok(format!("未找到匹配 `{pat}` 的文件"))
        } else {
            let suffix = if hit_cap {
                format!("\n... [已达上限 {cap} 条结果]")
            } else {
                String::new()
            };
            Ok(format!("{}{suffix}", out.join("\n")))
        }
    }

    pub(super) fn tool_fs_list(&self, rel_path: &str, max_depth: usize) -> Result<String, String> {
        let trimmed = rel_path.trim();
        let rel = if trimmed.is_empty() { "." } else { trimmed };
        let start = ensure_inside_workspace(&self.workspace_canon, Path::new(rel))
            .ok_or_else(|| format!("权限拒绝：目录 `{rel}` 越出工作区或不存在"))?;
        if !start.is_dir() {
            return Err(format!("`{rel}` 不是目录"));
        }
        let mut items = Vec::new();
        collect_dir_tree(&self.workspace_canon, &start, 0, max_depth, &mut items);
        if items.is_empty() {
            Ok("(空目录)".to_string())
        } else {
            Ok(items.join("\n"))
        }
    }

    pub(super) async fn pending_patch_content(
        &self,
        task_id: &str,
        rel_path: &str,
    ) -> Option<(String, String)> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() {
            return None;
        }
        let patches = self.pending_patches.lock().await;
        patches
            .iter()
            .rev()
            .find(|p| p.task_id == task_id && p.rel_path == rel && p.status == "pending")
            .map(|p| (p.patch_id.clone(), p.new_content.clone()))
    }

    #[cfg(test)]
    pub(super) fn compute_exact_edit_content(
        &self,
        rel_path: &str,
        old_text: &str,
        new_text: &str,
    ) -> Result<String, String> {
        self.compute_exact_edit_content_with_options(rel_path, old_text, new_text, false, None)
    }

    pub(super) fn compute_exact_edit_content_with_options(
        &self,
        rel_path: &str,
        old_text: &str,
        new_text: &str,
        replace_all: bool,
        base_override: Option<&str>,
    ) -> Result<String, String> {
        self.compute_exact_edit_content_with_strategy(
            rel_path,
            old_text,
            new_text,
            replace_all,
            base_override,
        )
        .map(|out| out.updated)
    }

    pub(super) fn compute_exact_edit_content_with_strategy(
        &self,
        rel_path: &str,
        old_text: &str,
        new_text: &str,
        replace_all: bool,
        base_override: Option<&str>,
    ) -> Result<fuzzy_edit::EditApplyOutcome, String> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(format!("非法相对路径: `{rel}`"));
        }
        if old_text.is_empty() {
            return Err("fs_edit 的 old_text 不能为空（创建新文件请用 fs_write）".to_string());
        }
        let current = match base_override {
            Some(buf) => buf.to_string(),
            None => {
                let target = ensure_inside_workspace(&self.workspace_canon, Path::new(&rel))
                    .ok_or_else(|| format!("文件不存在或越界: `{rel}`"))?;
                fs::read_to_string(&target).map_err(|e| format!("读取失败: {e}"))?
            }
        };
        apply_edit_to_text_with_strategy(&rel, &current, old_text, new_text, replace_all)
    }

    pub(super) fn compute_batch_edit_content(
        &self,
        rel_path: &str,
        edits: &[Value],
        base_override: Option<&str>,
    ) -> Result<String, String> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(format!("非法相对路径: `{rel}`"));
        }
        if edits.is_empty() {
            return Err("fs_edit 的 edits 数组不能为空".to_string());
        }
        let mut current = match base_override {
            Some(buf) => buf.to_string(),
            None => {
                let target = ensure_inside_workspace(&self.workspace_canon, Path::new(&rel))
                    .ok_or_else(|| format!("文件不存在或越界: `{rel}`"))?;
                fs::read_to_string(&target).map_err(|e| format!("读取失败: {e}"))?
            }
        };
        for (idx, item) in edits.iter().enumerate() {
            let old_text = item
                .get("old_text")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("edits[{idx}] 缺少字符串字段 old_text"))?;
            let new_text = item
                .get("new_text")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("edits[{idx}] 缺少字符串字段 new_text"))?;
            let replace_all = item
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if old_text.is_empty() {
                return Err(format!("edits[{idx}].old_text 不能为空"));
            }
            current = apply_edit_to_text(&rel, &current, old_text, new_text, replace_all)
                .map_err(|e| format!("整批编辑已取消（edits[{idx}] 失败）：{e}"))?;
        }
        Ok(current)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn apply_or_propose_write(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        rel_path: &str,
        new_content: &str,
        summary: &str,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(format!("非法相对路径: `{rel}`"));
        }
        if mode == ExecutionMode::Plan {
            return Err("规划模式（Plan）不允许写入或生成修改补丁，请先输出方案。".to_string());
        }
        self.check_write_instructions(prov, std::slice::from_ref(&rel))
            .await?;
        let pending = self.pending_patch_content(task_id, &rel).await.is_some();
        let trigger = detect_human_exec_trigger(&rel);
        let is_dirty = dirty_files.iter().any(|d| {
            let dn = d.replace('\\', "/");
            dn == rel || dn.ends_with(&format!("/{rel}"))
        });

        // 询问审核模式一律入待审队列；自动判断模式下命中触发器/脏缓冲/待审则降级；完全放行跳过触发器降级但仍保护脏缓冲与已有待审补丁。
        let trigger_downgrade = mode != ExecutionMode::Full && trigger.is_some();
        if mode == ExecutionMode::Advisor || trigger_downgrade || is_dirty || pending {
            let patch = self
                .tool_propose_patch(task_id, &rel, new_content, summary)
                .await?;
            prov.patch_ids.push(patch.patch_id.clone());
            let mut note = pending_note(&patch);
            if mode.allows_direct_write() {
                let reason = if let Some(warn) = trigger.filter(|_| trigger_downgrade) {
                    format!("命中人类执行触发器（{warn}）")
                } else {
                    if is_dirty {
                        "文件存在未保存的编辑器脏修改（FR-F7）".to_string()
                    } else {
                        "已有待审补丁".to_string()
                    }
                };
                note = format!("执行模式安全降级：因{reason}，已改为生成待审补丁队列。\n{note}");
            }
            return Ok(note);
        }

        let target = self.write_target(&rel)?;
        let old = read_text(&target)?;
        self.check_observed(task_id, &target, old.as_deref())?;
        let base = old.as_deref().unwrap_or_default();
        let new_content = preserve_crlf(base, new_content);
        let unified_diff = build_simple_unified_diff(&rel, base, &new_content);
        let snap = self
            .capture_snapshot_async(format!("auto-exec-{task_id}"))
            .await
            .map_err(|e| format!("写前创建外部影子快照失败: {e}"))?;

        self.commit_recorded(
            &snap.id,
            &[Change {
                path: &target,
                old: old.as_deref(),
                new: Some(&new_content),
            }],
            || Ok(()),
        )?;
        self.observe(task_id, &target, Some(new_content.as_bytes()));
        prov.snapshot_ids.push(snap.id.clone());
        let mut audit_payload = json!({
            "session_id": session_id.unwrap_or(""),
            "rel_path": rel,
            "snapshot_id": snap.id,
            "summary": summary,
        });
        if mode == ExecutionMode::Full
            && let Some(warn) = trigger
            && let Some(obj) = audit_payload.as_object_mut()
        {
            obj.insert("trigger_bypassed_full_mode".into(), json!(warn));
        }
        let _ = self
            .audit
            .lock()
            .await
            .append("file_edited", task_id, audit_payload);
        let _ = self.audit.lock().await.flush_checkpoint();
        self.emit_event(
            task_id,
            "file_edited",
            &format!("已直接写入 {rel} (回滚快照 {})", snap.id),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "rel_path": rel,
                "snapshot_id": snap.id,
                "unified_diff": unified_diff,
            }),
        );

        Ok(format!(
            "已写入 `{rel}`（已保存写前外部快照 {} 供随时回滚）\n{unified_diff}",
            snap.id
        ))
    }

    #[cfg(test)]
    pub(super) fn tool_fs_read_range(
        &self,
        task_id: &str,
        rel_path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
    ) -> Result<String, String> {
        self.tool_fs_read_multimodal(
            task_id,
            "test-read",
            rel_path,
            start_line,
            end_line,
            None,
            None,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn tool_fs_read_multimodal(
        &self,
        task_id: &str,
        call_id: &str,
        rel_path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        start_page: Option<usize>,
        end_page: Option<usize>,
        supports_vision: bool,
    ) -> Result<String, String> {
        let trimmed = rel_path.trim().replace('\\', "/");
        if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains("..") {
            return Err(format!("非法相对路径: `{trimmed}`"));
        }
        let Some(target) = ensure_inside_workspace(&self.workspace_canon, Path::new(&trimmed))
        else {
            if let Ok(path) = self.write_target(&trimmed)
                && matches!(path.try_exists(), Ok(false))
            {
                self.observe(task_id, &path, None);
            }
            return Err(format!("权限拒绝：路径 {trimmed} 越出当前工作区或不存在"));
        };
        if target.is_dir() {
            return Err(format!("`{trimmed}` 是目录，请改用 fs_list 查看"));
        }
        let bytes = fs::read(&target).map_err(|e| format!("读取失败: {e}"))?;
        self.observe(task_id, &target, Some(&bytes));
        if is_image_path(&trimmed, &bytes) {
            let mm = read_image_for_tool(&trimmed, &bytes, supports_vision)?;
            self.store_tool_attachments(task_id, call_id, mm.attachments);
            return Ok(mm.text);
        }
        if is_pdf_path(&trimmed, &bytes) {
            let mm = read_pdf_for_tool(&trimmed, &target, &bytes, start_page, end_page)?;
            self.store_tool_attachments(task_id, call_id, mm.attachments);
            return Ok(mm.text);
        }
        let text = String::from_utf8_lossy(&bytes);
        Ok(format_numbered_lines(
            &trimmed,
            &text,
            start_line,
            end_line,
            400,
            64 * 1024,
        ))
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_fs_search_advanced(
        &self,
        query: &str,
        regex: bool,
        glob: &str,
        case_sensitive: bool,
        files_only: bool,
        context_lines: usize,
        max_results: usize,
    ) -> Result<String, String> {
        self.tool_fs_search_advanced_in(
            query,
            ".",
            regex,
            glob,
            case_sensitive,
            files_only,
            context_lines,
            max_results,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_fs_search_advanced_in(
        &self,
        query: &str,
        rel_path: &str,
        regex: bool,
        glob: &str,
        case_sensitive: bool,
        files_only: bool,
        context_lines: usize,
        max_results: usize,
    ) -> Result<String, String> {
        let q = query.trim();
        if q.is_empty() {
            return Err("检索关键字不能为空".to_string());
        }
        let raw_rel = rel_path.trim().replace('\\', "/");
        let target_rel = if raw_rel.is_empty() { "." } else { &raw_rel };
        if target_rel.starts_with('/')
            || target_rel.contains("..")
            || target_rel == ".git"
            || target_rel.starts_with(".git/")
        {
            return Err(format!("非法搜索路径: `{target_rel}`"));
        }
        let search_root = ensure_inside_workspace(&self.workspace_canon, Path::new(target_rel))
            .ok_or_else(|| format!("权限拒绝：搜索路径 `{target_rel}` 越出工作区或不存在"))?;
        let cap = max_results.clamp(1, 300);

        let mut cmd = tokio::process::Command::new("rg");
        cmd.arg("--hidden")
            .arg("--no-heading")
            .arg("--color=never")
            .arg("--path-separator")
            .arg("/");
        if files_only {
            cmd.arg("--count-matches");
        } else {
            cmd.arg("--line-number").arg("--column");
            if context_lines > 0 {
                cmd.arg("-C").arg(context_lines.min(5).to_string());
            }
        }
        if !regex {
            cmd.arg("--fixed-strings");
        }
        if !case_sensitive {
            cmd.arg("-i");
        }
        cmd.arg("-g")
            .arg("!.git")
            .arg("-g")
            .arg("!target")
            .arg("-g")
            .arg("!node_modules");
        let trimmed_glob = glob.trim();
        if !trimmed_glob.is_empty() {
            cmd.arg("-g").arg(trimmed_glob);
        }
        let rg_target_rel = search_root
            .strip_prefix(&self.workspace_canon)
            .ok()
            .map(|p| p.display().to_string().replace('\\', "/"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ".".to_string());
        cmd.arg("--").arg(q).arg(&rg_target_rel);
        cmd.current_dir(&self.workspace_canon)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Ok(out) = cmd.output().await {
            let code = out.status.code().unwrap_or(-1);
            if code == 1 {
                return Ok("未找到匹配文本".to_string());
            }
            if code == 2 && regex && out.stdout.is_empty() {
                let err_msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if !err_msg.is_empty() {
                    return Err(format!("正则语法或检索参数无效: {err_msg}"));
                }
            }
            // 仓库内存在个别坏符号链接或无权文件时 rg 会返回退出码 2 但 stdout 仍有完整有效命中，直接采用避免退回全盘慢遍历
            if code == 0 || (code == 2 && !out.stdout.is_empty()) {
                let raw = String::from_utf8_lossy(&out.stdout);
                let lines: Vec<&str> = raw.lines().take(cap).collect();
                if lines.is_empty() {
                    return Ok("未找到匹配文本".to_string());
                }
                let truncated = raw.lines().nth(cap).is_some();
                let mut text = lines.join("\n");
                if truncated {
                    text.push_str(&format!("\n... [已达上限 {cap} 条命中]"));
                }
                if text.len() > 64 * 1024 {
                    text.truncate(text.floor_char_boundary(64 * 1024));
                    text.push_str("\n... [输出已截断至 64KiB]");
                }
                return Ok(text);
            }
        }

        // 回退：无 rg 时使用内置递归检索（支持大小写、path 子目录/单文件、files_only、context_lines 与简易 glob）
        let mut hits = Vec::new();
        if search_root.is_file() {
            collect_search_hits_in_file(
                &self.workspace_canon,
                &search_root,
                q,
                trimmed_glob,
                case_sensitive,
                files_only,
                context_lines.min(5),
                cap,
                &mut hits,
            );
        } else {
            collect_search_hits_filtered(
                &self.workspace_canon,
                &search_root,
                q,
                trimmed_glob,
                case_sensitive,
                files_only,
                context_lines.min(5),
                cap,
                &mut hits,
            );
        }
        if hits.is_empty() {
            Ok("未找到匹配文本".to_string())
        } else {
            Ok(hits.join("\n"))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_fs_delete(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        rel_path: &str,
        summary: &str,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(format!("非法相对路径: `{rel}`"));
        }
        if rel == ".git" || rel.starts_with(".git/") {
            return Err("安全拒绝：禁止通过 fs_delete 修改 .git 目录".to_string());
        }
        let target = ensure_inside_workspace(&self.workspace_canon, Path::new(&rel))
            .ok_or_else(|| format!("文件不存在或越界: `{rel}`"))?;
        if target.is_dir() {
            return Err(format!("`{rel}` 是目录，fs_delete 仅支持删除单个文件"));
        }

        if mode == ExecutionMode::Plan {
            return Err("规划模式（Plan）不允许删除文件。".to_string());
        }
        self.check_write_instructions(prov, std::slice::from_ref(&rel))
            .await?;
        let pending = self.pending_patch_content(task_id, &rel).await.is_some();
        let trigger = detect_human_exec_trigger(&rel);
        let is_dirty = dirty_files.iter().any(|d| {
            let dn = d.replace('\\', "/");
            dn == rel || dn.ends_with(&format!("/{rel}"))
        });

        let trigger_downgrade = mode != ExecutionMode::Full && trigger.is_some();
        if mode == ExecutionMode::Advisor || trigger_downgrade || is_dirty || pending {
            let patch = self.propose_change(task_id, &rel, None, summary).await?;
            prov.patch_ids.push(patch.patch_id.clone());
            let mut note = pending_note(&patch);
            if mode.allows_direct_write() {
                let reason = if let Some(warn) = trigger.filter(|_| trigger_downgrade) {
                    format!("命中人类执行触发器（{warn}）")
                } else {
                    if is_dirty {
                        "文件存在未保存的编辑器脏修改（FR-F7）".to_string()
                    } else {
                        "已有待审补丁".to_string()
                    }
                };
                note = format!("执行模式安全降级：因{reason}，已改为生成待审删除提案。\n{note}");
            }
            return Ok(note);
        }

        let target = self.write_target(&rel)?;
        let old = read_text(&target)?.ok_or("文件已不存在")?;
        self.check_observed(task_id, &target, Some(&old))?;
        let snap = self
            .capture_snapshot_async(format!("auto-delete-{task_id}"))
            .await
            .map_err(|e| format!("删前创建外部影子快照失败: {e}"))?;
        self.commit_recorded(
            &snap.id,
            &[Change {
                path: &target,
                old: Some(&old),
                new: None,
            }],
            || Ok(()),
        )?;
        self.observe(task_id, &target, None);
        prov.snapshot_ids.push(snap.id.clone());

        let mut audit_payload = json!({
            "session_id": session_id.unwrap_or(""),
            "rel_path": rel,
            "snapshot_id": snap.id,
            "summary": summary,
        });
        if mode == ExecutionMode::Full
            && let Some(warn) = trigger
            && let Some(obj) = audit_payload.as_object_mut()
        {
            obj.insert("trigger_bypassed_full_mode".into(), json!(warn));
        }
        let _ = self
            .audit
            .lock()
            .await
            .append("file_deleted", task_id, audit_payload);
        let _ = self.audit.lock().await.flush_checkpoint();
        self.emit_event(
            task_id,
            "file_deleted",
            &format!("已删除 {rel} (回滚快照 {})", snap.id),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "rel_path": rel,
                "snapshot_id": snap.id,
            }),
        );
        Ok(format!(
            "已删除 `{rel}`（已保存删前外部快照 {} 供随时回滚）",
            snap.id
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn apply_multi_file_contents(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        batch_summary: &str,
        planned_inputs: Vec<(String, PathBuf, String, String)>,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<(String, Vec<String>), String> {
        let paths: Vec<_> = planned_inputs.iter().map(|(rel, ..)| rel.clone()).collect();
        self.check_write_instructions(prov, &paths).await?;
        struct PlannedEdit {
            rel: String,
            target: PathBuf,
            old_content: String,
            new_content: String,
            unified_diff: String,
            trigger: Option<&'static str>,
            is_dirty: bool,
        }
        let planned: Vec<PlannedEdit> = planned_inputs
            .into_iter()
            .map(|(rel, target, old_content, new_content)| {
                let new_content = preserve_crlf(&old_content, &new_content);
                let unified_diff = build_simple_unified_diff(&rel, &old_content, &new_content);
                let trigger = detect_human_exec_trigger(&rel);
                let is_dirty = dirty_files.iter().any(|d| {
                    let dn = d.replace('\\', "/");
                    dn == rel || dn.ends_with(&format!("/{rel}"))
                });
                PlannedEdit {
                    rel,
                    target,
                    old_content,
                    new_content,
                    unified_diff,
                    trigger,
                    is_dirty,
                }
            })
            .collect();

        if mode == ExecutionMode::Plan {
            return Err("规划模式（Plan）不允许批量修改文件。".to_string());
        }
        // 阶段 2：Advisor 模式，或任一文件命中触发器/脏缓冲，则整批安全降级进待审队列（绝不返回令牌）。
        let downgrade_reason = planned.iter().find_map(|p| {
            if mode != ExecutionMode::Full
                && let Some(warn) = p.trigger
            {
                Some(format!("`{}` 命中人类执行触发器（{warn}）", p.rel))
            } else if p.is_dirty {
                Some(format!("`{}` 存在未保存的编辑器脏修改（FR-F7）", p.rel))
            } else {
                None
            }
        });
        let mut downgrade_reason = downgrade_reason;
        for p in &planned {
            let target = self.write_target(&p.rel)?;
            if target != p.target {
                return Err(format!("文件路径不一致 {}", p.rel));
            }
            if self.pending_patch_content(task_id, &p.rel).await.is_some() {
                downgrade_reason.get_or_insert_with(|| format!("{} 已有待审补丁", p.rel));
            } else {
                check_base(&target, Some(&p.old_content))?;
                self.check_observed(task_id, &target, Some(&p.old_content))?;
            }
        }
        if mode == ExecutionMode::Advisor || downgrade_reason.is_some() {
            let mut notes = Vec::with_capacity(planned.len());
            let changes: Vec<_> = planned
                .iter()
                .map(|p| (p.rel.as_str(), Some(p.new_content.as_str()), batch_summary))
                .collect();
            for patch in self.propose_changes(task_id, &changes).await? {
                prov.patch_ids.push(patch.patch_id.clone());
                notes.push(pending_note(&patch));
            }
            let header = if mode.allows_direct_write() {
                format!(
                    "执行模式安全降级：因{}，本批 {} 个文件已全部转为待审补丁队列（尚未写入磁盘）：",
                    downgrade_reason.unwrap_or_default(),
                    planned.len()
                )
            } else {
                format!(
                    "已为 {} 个文件生成待审补丁（尚未写入磁盘，等待人工审阅批准）：",
                    planned.len()
                )
            };
            return Ok((format!("{header}\n{}", notes.join("\n")), Vec::new()));
        }

        // Execute 模式且全部为普通干净文件：单次外部快照 + 原子写盘，任一失败整批回滚。
        let snap = self
            .capture_snapshot_async(format!("auto-multi-exec-{task_id}-{}", planned.len()))
            .await
            .map_err(|e| format!("写前创建外部影子快照失败: {e}"))?;

        for p in &planned {
            self.write_target(&p.rel)?;
        }
        let changes: Vec<_> = planned
            .iter()
            .map(|p| Change {
                path: &p.target,
                old: Some(&p.old_content),
                new: Some(&p.new_content),
            })
            .collect();
        self.commit_recorded(&snap.id, &changes, || Ok(()))
            .map_err(|e| format!("跨文件写入中断，快照 {}，{e}", snap.id))?;
        for p in &planned {
            self.observe(task_id, &p.target, Some(p.new_content.as_bytes()));
        }
        prov.snapshot_ids.push(snap.id.clone());
        let mut diffs = Vec::with_capacity(planned.len());
        for p in &planned {
            let mut audit_payload = json!({
                "session_id": session_id.unwrap_or(""),
                "rel_path": p.rel,
                "snapshot_id": snap.id,
                "summary": batch_summary,
                "multi_edit": true,
            });
            if mode == ExecutionMode::Full
                && let Some(warn) = p.trigger
                && let Some(obj) = audit_payload.as_object_mut()
            {
                obj.insert("trigger_bypassed_full_mode".into(), json!(warn));
            }
            let _ = self
                .audit
                .lock()
                .await
                .append("file_edited", task_id, audit_payload);
            self.emit_event(
                task_id,
                "file_edited",
                &format!("已批量写入 {} (回滚快照 {})", p.rel, snap.id),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "rel_path": p.rel,
                    "snapshot_id": snap.id,
                    "unified_diff": p.unified_diff,
                    "multi_edit": true,
                }),
            );
            if p.old_content != p.new_content {
                diffs.push(p.unified_diff.clone());
            }
        }
        let _ = self.audit.lock().await.flush_checkpoint();

        let file_list = planned
            .iter()
            .map(|p| p.rel.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let written_paths: Vec<String> = planned.iter().map(|p| p.rel.clone()).collect();
        let body = format!(
            "已原子写入 {} 个文件（{}，单次写前外部快照 {} 供整体回滚）\n{}",
            planned.len(),
            file_list,
            snap.id,
            diffs.join("\n")
        );
        Ok((
            truncate_command_output(&body, 12 * 1024, 12 * 1024),
            written_paths,
        ))
    }

    pub(super) async fn tool_fs_multi_edit(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        args: &Value,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<(String, Vec<String>), String> {
        let files_arr = args
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| "fs_multi_edit 缺少 files 数组".to_string())?;
        if files_arr.is_empty() {
            return Err("fs_multi_edit 的 files 不能为空".to_string());
        }
        if files_arr.len() > 20 {
            return Err(format!(
                "fs_multi_edit 单批最多支持 20 个文件，当前 {} 个",
                files_arr.len()
            ));
        }
        let batch_summary = args
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("跨文件原子编辑");

        // 阶段 1：全部文件在内存中预检并计算结果，任一失败零写盘、零快照、零待审补丁。
        let mut seen_paths = HashSet::new();
        let mut planned_inputs: Vec<(String, PathBuf, String, String)> =
            Vec::with_capacity(files_arr.len());

        for (idx, item) in files_arr.iter().enumerate() {
            let rel_raw = item
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("files[{idx}] 缺少字符串字段 path"))?;
            let rel = rel_raw.trim().replace('\\', "/");
            if rel.is_empty()
                || rel.starts_with('/')
                || rel.contains("..")
                || rel == ".git"
                || rel.starts_with(".git/")
            {
                return Err(format!("files[{idx}] 非法相对路径: `{rel}`"));
            }
            if !seen_paths.insert(rel.clone()) {
                return Err(format!(
                    "files[{idx}] 路径 `{rel}` 在同一批中重复出现，请合并到同一个文件项的 edits 数组内"
                ));
            }
            let target = self.workspace_canon.join(&rel);
            if let Some(parent) = target.parent()
                && parent.exists()
            {
                let canon_parent = parent
                    .canonicalize()
                    .map_err(|e| format!("files[{idx}] 解析父目录失败: {e}"))?;
                if !canon_parent.starts_with(&self.workspace_canon) {
                    return Err(format!(
                        "安全拦截：files[{idx}] 路径 `{rel}` 指向工作区外部"
                    ));
                }
            }
            let pending = self.pending_patch_content(task_id, &rel).await;
            let old_content = match pending {
                Some((_, text)) => text,
                None => read_text(&self.write_target(&rel)?)?
                    .ok_or_else(|| format!("文件不存在 {rel}"))?,
            };
            let base_override = Some(old_content.as_str());
            let new_content = if let Some(edits_arr) = item.get("edits").and_then(Value::as_array) {
                self.compute_batch_edit_content(&rel, edits_arr, base_override)
                    .map_err(|e| format!("跨文件编辑已整批取消（files[{idx}] `{rel}`）：{e}"))?
            } else {
                let old_text = item.get("old_text").and_then(Value::as_str).unwrap_or("");
                let new_text = item
                    .get("new_text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("files[{idx}] 缺少 edits 数组或 new_text 字段"))?;
                let replace_all = item
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.compute_exact_edit_content_with_options(
                    &rel,
                    old_text,
                    new_text,
                    replace_all,
                    base_override,
                )
                .map_err(|e| format!("跨文件编辑已整批取消（files[{idx}] `{rel}`）：{e}"))?
            };
            planned_inputs.push((rel, target, old_content, new_content));
        }

        self.apply_multi_file_contents(
            task_id,
            session_id,
            mode,
            batch_summary,
            planned_inputs,
            dirty_files,
            prov,
        )
        .await
    }

    /// 执行 Codex 风格 `apply_patch`（原子支持新增、修改、重命名与删除多个文件，遵守 Plan/Advisor/Execute/Full 安全模式）。
    pub(super) async fn tool_apply_patch(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        args: &Value,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<(String, Vec<String>), String> {
        if mode == ExecutionMode::Plan {
            return Err("规划模式（Plan）不允许应用补丁。".to_string());
        }
        let patch_text = args
            .get("patch")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "apply_patch 缺少非空 patch 字符串".to_string())?;
        let summary = args
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("统一多文件补丁");
        let ops = parse_apply_patch(patch_text)?;
        if ops.len() > 24 {
            return Err(format!(
                "apply_patch 单次最多支持 24 个文件操作，当前 {} 个",
                ops.len()
            ));
        }

        // 阶段 1：内存全量预检与内容计算
        struct PlannedPatchChange {
            rel: String,
            target: PathBuf,
            old: Option<String>,
            new: Option<String>,
            unified_diff: String,
            trigger: Option<&'static str>,
            is_dirty: bool,
        }
        let mut seen_paths = HashSet::new();
        let mut planned: Vec<PlannedPatchChange> = Vec::new();
        let is_dirty_rel = |rel: &str| {
            dirty_files.iter().any(|d| {
                let dn = d.replace('\\', "/");
                dn == rel || dn.ends_with(&format!("/{rel}"))
            })
        };

        for op in ops {
            match op {
                PatchFileOp::Add { path, content } => {
                    let target = self.write_target(&path)?;
                    if !seen_paths.insert(path.clone()) {
                        return Err(format!("apply_patch 中路径 `{path}` 重复出现"));
                    }
                    let existing = read_text(&target)?;
                    if existing.is_some() {
                        return Err(format!(
                            "apply_patch 新增失败：文件 `{path}` 已存在，请改用 `*** Update File:`"
                        ));
                    }
                    self.check_observed(task_id, &target, None)?;
                    let diff = build_simple_unified_diff(&path, "", &content);
                    planned.push(PlannedPatchChange {
                        trigger: detect_human_exec_trigger(&path),
                        is_dirty: is_dirty_rel(&path),
                        rel: path,
                        target,
                        old: None,
                        new: Some(content),
                        unified_diff: diff,
                    });
                }
                PatchFileOp::Delete { path } => {
                    let target = self.write_target(&path)?;
                    if !seen_paths.insert(path.clone()) {
                        return Err(format!("apply_patch 中路径 `{path}` 重复出现"));
                    }
                    let existing = read_text(&target)?
                        .ok_or_else(|| format!("apply_patch 删除失败：文件 `{path}` 不存在"))?;
                    self.check_observed(task_id, &target, Some(&existing))?;
                    let diff = build_simple_unified_diff(&path, &existing, "");
                    planned.push(PlannedPatchChange {
                        trigger: detect_human_exec_trigger(&path),
                        is_dirty: is_dirty_rel(&path),
                        rel: path,
                        target,
                        old: Some(existing),
                        new: None,
                        unified_diff: diff,
                    });
                }
                PatchFileOp::Update {
                    path,
                    move_to,
                    hunks,
                } => {
                    let target = self.write_target(&path)?;
                    if !seen_paths.insert(path.clone()) {
                        return Err(format!("apply_patch 中路径 `{path}` 重复出现"));
                    }
                    let pending = self.pending_patch_content(task_id, &path).await;
                    let disk_existing = read_text(&target)?;
                    let base = match (&pending, &disk_existing) {
                        (Some((_, ptext)), _) => ptext.clone(),
                        (None, Some(dtext)) => {
                            self.check_observed(task_id, &target, Some(dtext))?;
                            dtext.clone()
                        }
                        (None, None) => {
                            return Err(format!("apply_patch 更新失败：文件 `{path}` 不存在"));
                        }
                    };
                    let updated = if hunks.is_empty() {
                        base.clone()
                    } else {
                        apply_hunks_to_text(&path, &base, &hunks)?
                    };
                    let effective_move = move_to.filter(|dest| dest != &path);
                    if let Some(dest) = effective_move {
                        let dest_target = self.write_target(&dest)?;
                        if !seen_paths.insert(dest.clone()) {
                            return Err(format!("apply_patch 目标路径 `{dest}` 重复出现"));
                        }
                        if read_text(&dest_target)?.is_some() {
                            return Err(format!(
                                "apply_patch 重命名失败：目标文件 `{dest}` 已存在"
                            ));
                        }
                        self.check_observed(task_id, &dest_target, None)?;
                        let del_diff = build_simple_unified_diff(&path, &base, "");
                        let add_diff = build_simple_unified_diff(&dest, "", &updated);
                        planned.push(PlannedPatchChange {
                            trigger: detect_human_exec_trigger(&path),
                            is_dirty: is_dirty_rel(&path),
                            rel: path,
                            target,
                            old: disk_existing,
                            new: None,
                            unified_diff: del_diff,
                        });
                        planned.push(PlannedPatchChange {
                            trigger: detect_human_exec_trigger(&dest),
                            is_dirty: is_dirty_rel(&dest),
                            rel: dest,
                            target: dest_target,
                            old: None,
                            new: Some(updated),
                            unified_diff: add_diff,
                        });
                    } else {
                        let diff = build_simple_unified_diff(&path, &base, &updated);
                        planned.push(PlannedPatchChange {
                            trigger: detect_human_exec_trigger(&path),
                            is_dirty: is_dirty_rel(&path),
                            rel: path,
                            target,
                            old: disk_existing,
                            new: Some(updated),
                            unified_diff: diff,
                        });
                    }
                }
            }
        }

        let paths: Vec<_> = planned.iter().map(|p| p.rel.clone()).collect();
        self.check_write_instructions(prov, &paths).await?;
        // 阶段 2：Advisor 或命中触发器/脏缓冲/已有待审补丁 -> 整批降级为待审补丁队列
        let mut downgrade_reason = planned.iter().find_map(|p| {
            if mode != ExecutionMode::Full
                && let Some(warn) = p.trigger
            {
                Some(format!("`{}` 命中人类执行触发器（{warn}）", p.rel))
            } else if p.is_dirty {
                Some(format!("`{}` 存在未保存的编辑器脏修改（FR-F7）", p.rel))
            } else {
                None
            }
        });
        for p in &planned {
            if self.pending_patch_content(task_id, &p.rel).await.is_some() {
                downgrade_reason.get_or_insert_with(|| format!("`{}` 已有待审补丁", p.rel));
            }
        }
        if mode == ExecutionMode::Advisor || downgrade_reason.is_some() {
            let changes: Vec<_> = planned
                .iter()
                .map(|p| (p.rel.as_str(), p.new.as_deref(), summary))
                .collect();
            let mut notes = Vec::with_capacity(planned.len());
            for patch in self.propose_changes(task_id, &changes).await? {
                prov.patch_ids.push(patch.patch_id.clone());
                notes.push(pending_note(&patch));
            }
            let header = if mode.allows_direct_write() {
                format!(
                    "执行模式安全降级：因{}，apply_patch 的 {} 项变更已全部转为待审补丁队列：",
                    downgrade_reason.unwrap_or_default(),
                    planned.len()
                )
            } else {
                format!(
                    "已为 apply_patch 生成 {} 项待审补丁（尚未写入磁盘）：",
                    planned.len()
                )
            };
            return Ok((format!("{header}\n{}", notes.join("\n")), Vec::new()));
        }

        // 阶段 3：单次写前外部快照 + 原子落盘
        let snap = self
            .capture_snapshot_async(format!("apply-patch-{task_id}"))
            .await
            .map_err(|e| format!("写前创建外部影子快照失败: {e}"))?;
        let changes: Vec<Change<'_>> = planned
            .iter()
            .map(|p| Change {
                path: p.target.as_path(),
                old: p.old.as_deref(),
                new: p.new.as_deref(),
            })
            .collect();
        self.commit_recorded(&snap.id, &changes, || Ok(()))?;

        let mut written_rels = Vec::with_capacity(planned.len());
        let mut diffs = Vec::with_capacity(planned.len());
        for p in &planned {
            self.observe(task_id, &p.target, p.new.as_deref().map(str::as_bytes));
            written_rels.push(p.rel.clone());
            diffs.push(p.unified_diff.clone());
            let _ = self.audit.lock().await.append(
                "file_edited",
                task_id,
                json!({
                    "session_id": session_id.unwrap_or(""),
                    "rel_path": p.rel,
                    "snapshot_id": snap.id,
                    "summary": summary,
                    "tool": "apply_patch",
                }),
            );
            self.emit_event(
                task_id,
                "file_edited",
                &format!("apply_patch 已写入 {} (回滚快照 {})", p.rel, snap.id),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "rel_path": p.rel,
                    "snapshot_id": snap.id,
                    "unified_diff": p.unified_diff,
                }),
            );
        }
        prov.snapshot_ids.push(snap.id.clone());
        let _ = self.audit.lock().await.flush_checkpoint();
        Ok((
            format!(
                "apply_patch 已原子应用 {} 项文件变更（写前快照 {}）：{}\n{}",
                written_rels.len(),
                snap.id,
                written_rels.join(", "),
                diffs.join("\n")
            ),
            written_rels,
        ))
    }
}
