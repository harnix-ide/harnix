//! 会话与任务溯源持久化、索引、全文检索、手动压缩与分叉回滚（从 `runtime.rs` 拆分）。

use super::*;

// 有些模型要求每个工具调用都有对应结果。中断时保留已知结果，其余标记为未知，禁止自动重放。
fn complete_interrupted_calls(messages: &mut Vec<ChatMessage>) {
    let (call, results) = match messages.as_slice() {
        [.., call, results] if results.role == ChatRole::Tool => (call, Some(results)),
        [.., call] => (call, None),
        [] => return,
    };
    if call.role != ChatRole::Assistant {
        return;
    }
    let mut missing = Vec::new();
    for block in &call.content {
        let ContentBlock::ToolCall { id, .. } = block else {
            continue;
        };
        if results.is_some_and(|m| {
            m.content.iter().any(|b| {
                matches!(
                    b, ContentBlock::ToolResult { tool_call_id, .. } if tool_call_id == id
                )
            })
        }) {
            continue;
        }
        missing.push(ContentBlock::ToolResult {
            tool_call_id: id.clone(),
            content: "上次运行中断，工具结果未知。请先核对文件和进程状态，避免重复执行。".into(),
            is_error: true,
            attachments: vec![],
        });
    }
    if !missing.is_empty() {
        if let Some(last) = messages.last_mut()
            && last.role == ChatRole::Tool
        {
            last.content.extend(missing);
        } else {
            messages.push(ChatMessage {
                role: ChatRole::Tool,
                content: missing,
            });
        }
    }
}

impl AgentRuntime {
    pub fn list_provenance(&self) -> io::Result<Vec<TaskProvenance>> {
        let mut list = Vec::new();
        if !self.provenance_dir.is_dir() {
            return Ok(list);
        }
        for entry in fs::read_dir(&self.provenance_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json")
                && path.is_file()
                && let Ok(bytes) = fs::read(&path)
                && let Ok(prov) = serde_json::from_slice::<TaskProvenance>(&bytes)
            {
                list.push(prov);
            }
        }
        list.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
        Ok(list)
    }

    pub fn load_provenance(&self, task_id: &str) -> io::Result<TaskProvenance> {
        let safe_id = task_id.replace(['/', '\\', '.'], "_");
        let path = self.provenance_dir.join(format!("{safe_id}.json"));
        let bytes = fs::read(path)?;
        serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub(super) fn save_provenance(&self, prov: &TaskProvenance) -> io::Result<()> {
        let safe_id = prov.task_id.replace(['/', '\\', '.'], "_");
        let path = self.provenance_dir.join(format!("{safe_id}.json"));
        let mut persisted = prov.clone();
        strip_transient_context(&mut persisted.messages);
        let bytes = serde_json::to_vec_pretty(&persisted)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)
    }

    pub(super) fn session_index_path(&self) -> PathBuf {
        self.sessions_dir.join("index.json")
    }

    pub(super) fn load_session_index(&self) -> Option<Vec<SessionIndexEntry>> {
        let raw = fs::read(self.session_index_path()).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    pub(super) fn save_session_index(&self, entries: &[SessionIndexEntry]) -> io::Result<()> {
        let path = self.session_index_path();
        let bytes = serde_json::to_vec(entries)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)
    }

    pub(super) fn rebuild_session_index(&self) -> io::Result<Vec<SessionIndexEntry>> {
        let mut out = Vec::new();
        if !self.sessions_dir.is_dir() {
            return Ok(out);
        }
        for entry in fs::read_dir(&self.sessions_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.file_name().is_some_and(|n| n == "index.json") {
                continue;
            }
            if path.extension().is_some_and(|e| e == "json")
                && path.is_file()
                && let Ok(bytes) = fs::read(&path)
                && let Ok(sess) = serde_json::from_slice::<AgentSession>(&bytes)
            {
                out.push(session_to_index_entry(&sess));
            }
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
        let _ = self.save_session_index(&out);
        Ok(out)
    }

    pub fn save_session(&self, session: &AgentSession) -> io::Result<()> {
        let _io_guard = self
            .session_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let safe_id = session.session_id.replace(['/', '\\', '.'], "_");
        let path = self.sessions_dir.join(format!("{safe_id}.json"));
        let mut persisted = session.clone();
        strip_transient_context(&mut persisted.messages);
        let bytes = serde_json::to_vec(&persisted)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)?;

        let mut entries = self
            .load_session_index()
            .unwrap_or_else(|| self.rebuild_session_index().unwrap_or_default());
        entries.retain(|e| e.session_id != session.session_id);
        entries.push(session_to_index_entry(session));
        entries.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
        let _ = self.save_session_index(&entries);
        Ok(())
    }

    pub fn load_session(&self, session_id: &str) -> io::Result<AgentSession> {
        let safe_id = session_id.replace(['/', '\\', '.'], "_");
        let path = self.sessions_dir.join(format!("{safe_id}.json"));
        let bytes = fs::read(path)?;
        let mut session: AgentSession = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        // 旧版会把整条待审记录当作工具输出保存，继续对话前去掉审批信息。
        for block in session.messages.iter_mut().flat_map(|m| &mut m.content) {
            if let ContentBlock::ToolResult { content, .. } = block {
                clean_legacy_patch(content);
            }
        }
        for record in &mut session.tool_records {
            clean_legacy_patch(&mut record.output);
        }
        // FR-F14：重启或异常退出后仍停留在 running 且不在活跃集合的会话，明确标为 interrupted。
        if session.status == "running" {
            let is_active = self
                .running_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&session.session_id);
            if !is_active {
                session.status = "interrupted".to_string();
                if session.error.is_none() {
                    session.error = Some(
                        "上次任务未正常结束（可能因服务端重启或异常中断），请先核对文件改动和工具记录后再继续。".to_string(),
                    );
                }
            }
        }
        if matches!(
            session.status.as_str(),
            "interrupted" | "failed" | "cancelled" | "paused"
        ) {
            complete_interrupted_calls(&mut session.messages);
        }
        Ok(session)
    }

    pub fn list_sessions(&self) -> io::Result<Vec<AgentSessionSummary>> {
        let mut entries = {
            let _io_guard = self
                .session_io_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match self.load_session_index() {
                Some(list) => list,
                None => self.rebuild_session_index()?,
            }
        };
        entries.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
        Ok(entries
            .into_iter()
            .map(|e| AgentSessionSummary {
                session_id: e.session_id,
                title: e.title,
                mode: e.mode,
                role: e.role,
                provider: e.provider,
                model: e.model,
                status: e.status,
                message_count: e.message_count,
                updated_ms: e.updated_ms,
            })
            .collect())
    }

    pub fn delete_session(&self, session_id: &str) -> io::Result<bool> {
        let _io_guard = self
            .session_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let safe_id = session_id.replace(['/', '\\', '.'], "_");
        let path = self.sessions_dir.join(format!("{safe_id}.json"));
        if path.is_file() {
            fs::remove_file(path)?;
            if let Some(mut entries) = self.load_session_index() {
                entries.retain(|e| e.session_id != session_id);
                let _ = self.save_session_index(&entries);
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// 检索工作区历史会话：优先查 `index.json` 标题与触及文件，未命中再倒序扫描原始 `messages`。
    pub fn search_sessions(&self, query: &str) -> io::Result<Vec<SessionSearchHit>> {
        let mut entries = {
            let _io_guard = self
                .session_io_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match self.load_session_index() {
                Some(list) => list,
                None => self.rebuild_session_index()?,
            }
        };
        entries.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));

        let q = query.trim();
        if q.is_empty() {
            return Ok(entries
                .into_iter()
                .take(50)
                .map(|e| SessionSearchHit {
                    session_id: e.session_id,
                    title: e.title.clone(),
                    mode: e.mode,
                    role: e.role,
                    provider: e.provider,
                    model: e.model,
                    status: e.status,
                    message_count: e.message_count,
                    updated_ms: e.updated_ms,
                    matched_snippet: e.title,
                    matched_in: "title".to_string(),
                })
                .collect());
        }

        let q_lower = q.to_ascii_lowercase();
        let mut hits = Vec::new();
        for e in entries {
            if let Some(pos) = e.title.to_ascii_lowercase().find(&q_lower) {
                hits.push(SessionSearchHit {
                    session_id: e.session_id,
                    title: e.title.clone(),
                    mode: e.mode,
                    role: e.role,
                    provider: e.provider,
                    model: e.model,
                    status: e.status,
                    message_count: e.message_count,
                    updated_ms: e.updated_ms,
                    matched_snippet: extract_snippet(&e.title, pos, q.len()),
                    matched_in: "title".to_string(),
                });
            } else if let Some(file) = e
                .touched_files
                .iter()
                .find(|f| f.to_ascii_lowercase().contains(&q_lower))
            {
                hits.push(SessionSearchHit {
                    session_id: e.session_id,
                    title: e.title,
                    mode: e.mode,
                    role: e.role,
                    provider: e.provider,
                    model: e.model,
                    status: e.status,
                    message_count: e.message_count,
                    updated_ms: e.updated_ms,
                    matched_snippet: format!("文件: {file}"),
                    matched_in: "file".to_string(),
                });
            } else if let Ok(sess) = self.load_session(&e.session_id)
                && let Some(snippet) = find_query_in_messages(&sess.messages, &q_lower, q.len())
            {
                hits.push(SessionSearchHit {
                    session_id: e.session_id,
                    title: e.title,
                    mode: e.mode,
                    role: e.role,
                    provider: e.provider,
                    model: e.model,
                    status: e.status,
                    message_count: e.message_count,
                    updated_ms: e.updated_ms,
                    matched_snippet: snippet,
                    matched_in: "content".to_string(),
                });
            }
            if hits.len() >= 30 {
                break;
            }
        }
        Ok(hits)
    }

    /// 手动触发结构化压缩：保留最近对话尾部，对早期消息调模型或走本地确定性兜底摘要。
    pub async fn compact_session(
        &self,
        session_id: &str,
        focus_hint: Option<&str>,
        api_key_override: Option<&str>,
    ) -> Result<(AgentSession, CompactionState), String> {
        let _run_guard = self.try_lock_session_run(session_id)?;
        let mut session = self
            .load_session(session_id)
            .map_err(|e| format!("读取会话 `{session_id}` 失败: {e}"))?;
        let cfg = self.config.lock().await.clone();

        let prepared = self.prepare_turn_context(
            &cfg,
            session.mode,
            &session.role,
            None,
            (!session.provider.trim().is_empty()).then_some(session.provider.as_str()),
            (!session.model.trim().is_empty()).then_some(session.model.as_str()),
            None,
            api_key_override,
            None,
            &[],
            None,
            false,
            false,
        )?;
        let context_char_budget =
            (prepared.provider_cfg.capabilities.context_window as usize).saturating_mul(3);
        let prev_anchor = session
            .compaction
            .as_ref()
            .map_or(0, |c| c.anchor_message_index);
        let sys_offset = usize::from(
            session
                .messages
                .first()
                .is_some_and(|m| m.role == ChatRole::System),
        );
        let slice_start = prev_anchor.max(sys_offset);

        let mut tail_start =
            find_safe_tail_start(&session.messages, 4, (context_char_budget / 4).max(1024));
        if tail_start <= slice_start {
            tail_start =
                find_safe_tail_start(&session.messages, 1, (context_char_budget / 4).max(1024));
        }
        if tail_start <= slice_start {
            return Err("当前对话轮次较短，尚无需压缩上下文".to_string());
        }

        let mut resilient = ResilientProvider::new(prepared.provider_cfg);
        let prev_summary = session
            .compaction
            .as_ref()
            .map(|c| c.summary.as_str())
            .filter(|s| !s.trim().is_empty());
        let saved_chars = estimate_messages_chars(&session.messages[slice_start..tail_start]);

        let (summary, mode) = summarize_slice_or_fallback(
            &mut resilient,
            &session.messages[slice_start..tail_start],
            &session.touched_files,
            &session.task_plan,
            None,
            prev_summary,
            focus_hint,
        )
        .await;

        let state = CompactionState {
            anchor_message_index: tail_start,
            pruned_before_index: tail_start,
            summary,
            mode: mode.to_string(),
            compacted_at_ms: now_unix_ms(),
            saved_chars,
        };
        session.compaction = Some(state.clone());
        session.updated_ms = now_unix_ms();
        self.save_session(&session)
            .map_err(|e| format!("保存压缩后会话失败: {e}"))?;

        let _ = self.audit.lock().await.append(
            "context_compacted",
            &session.session_id,
            json!({
                "session_id": session.session_id,
                "mode": state.mode,
                "anchor_message_index": state.anchor_message_index,
                "saved_chars": state.saved_chars,
            }),
        );
        let _ = self.audit.lock().await.flush_checkpoint();
        self.emit_event(
            &session.session_id,
            "context_compacted",
            &format!(
                "已结构化压缩历史对话（方式: {}，收回约 {} 字符）",
                state.mode, state.saved_chars
            ),
            &json!({
                "session_id": session.session_id,
                "mode": state.mode,
                "anchor_message_index": state.anchor_message_index,
                "saved_chars": state.saved_chars,
                "summary": state.summary,
            }),
        );
        Ok((session, state))
    }

    /// 对指定历史用户消息节点执行分叉（Fork）或回退（仅回退对话 / 仅恢复代码 / 对话与代码一起回退）。
    pub async fn branch_session(
        &self,
        session_id: &str,
        target_message_index: usize,
        action: SessionBranchAction,
        is_trusted_input: bool,
        dirty_files: &[String],
    ) -> Result<SessionBranchResult, String> {
        let _run_guard = if action != SessionBranchAction::Fork {
            Some(self.try_lock_session_run(session_id)?)
        } else {
            None
        };
        let mut session = self
            .load_session(session_id)
            .map_err(|e| format!("读取会话 `{session_id}` 失败: {e}"))?;
        if target_message_index >= session.messages.len() {
            return Err(format!(
                "目标消息下标 {target_message_index} 超出当前会话长度 {}",
                session.messages.len()
            ));
        }
        if session.messages[target_message_index].role != ChatRole::User {
            return Err("只能从用户消息节点执行分叉或回退".to_string());
        }
        if !session.turn_checkpoints.is_empty()
            && !session
                .turn_checkpoints
                .iter()
                .any(|cp| cp.message_index == target_message_index)
        {
            return Err("请选择用户发起的轮次，不能在自动提醒或插话处分叉。".into());
        }
        let rewound_prompt = extract_raw_user_prompt_text(&session.messages[target_message_index]);

        let now = now_unix_ms();
        match action {
            SessionBranchAction::Fork => {
                // 插话和自动提醒也使用 User 角色，只有真正的轮次检查点才是分界。
                let end_exclusive = session
                    .turn_checkpoints
                    .iter()
                    .find(|cp| cp.message_index > target_message_index)
                    .map(|cp| cp.message_index)
                    .or_else(|| {
                        if !session.turn_checkpoints.is_empty() {
                            return None;
                        }
                        session
                            .messages
                            .iter()
                            .enumerate()
                            .skip(target_message_index + 1)
                            .find_map(|(i, msg)| (msg.role == ChatRole::User).then_some(i))
                    })
                    .unwrap_or(session.messages.len());
                let mut forked = session.clone();
                forked.session_id = format!("sess-fork-{now}");
                if !forked.title.starts_with("[分支]") {
                    forked.title = format!("[分支] {}", forked.title);
                }
                forked.forked_from = Some(session.session_id);
                // 避免 OpenCode #31032 双重计费：分叉会话自身用量从 0 重新累计
                forked.total_input_tokens = 0;
                forked.total_output_tokens = 0;
                forked.total_cache_read_tokens = 0;
                forked.total_cache_write_tokens = 0;
                forked.estimated_cost_usd = 0.0;
                rewind_session_messages(&mut forked, end_exclusive, now);
                forked.status = "completed".to_string();
                forked.error = None;
                forked.created_ms = now;
                forked.updated_ms = now;
                self.save_session(&forked)
                    .map_err(|e| format!("保存分叉会话失败: {e}"))?;

                let _ = self.audit.lock().await.append(
                    "session_forked",
                    &forked.session_id,
                    json!({
                        "source_session_id": forked.forked_from,
                        "forked_session_id": forked.session_id,
                        "target_message_index": target_message_index,
                    }),
                );
                let _ = self.audit.lock().await.flush_checkpoint();
                Ok(SessionBranchResult {
                    session: forked,
                    restored_snapshot_id: None,
                    pre_rewind_snapshot_id: None,
                    rewound_prompt: None,
                })
            }
            SessionBranchAction::RewindConversation => {
                rewind_session_messages(&mut session, target_message_index, now);
                self.save_session(&session)
                    .map_err(|e| format!("保存回退会话失败: {e}"))?;
                let _ = self.audit.lock().await.append(
                    "session_rewound",
                    &session.session_id,
                    json!({
                        "session_id": session.session_id,
                        "action": action.as_str(),
                        "target_message_index": target_message_index,
                    }),
                );
                let _ = self.audit.lock().await.flush_checkpoint();
                Ok(SessionBranchResult {
                    session,
                    restored_snapshot_id: None,
                    pre_rewind_snapshot_id: None,
                    rewound_prompt,
                })
            }
            SessionBranchAction::RestoreCodeOnly | SessionBranchAction::RewindBoth => {
                let _write = self.workspace_write.lock().await;
                if !is_trusted_input {
                    return Err(
                        "安全拦截：恢复代码快照必须由真实人工界面点击触发（is_trusted_input=true）"
                            .to_string(),
                    );
                }
                if !dirty_files.is_empty() {
                    return Err(format!(
                        "当前有未保存的编辑器修改，请先保存或关闭后再恢复代码：{}",
                        dirty_files.join(", ")
                    ));
                }
                let snap_id = session
                    .turn_checkpoints
                    .iter()
                    .find(|cp| cp.message_index == target_message_index)
                    .and_then(|cp| cp.pre_edit_snapshot_id.clone())
                    .ok_or_else(|| {
                        "该节点尚未记录写前代码快照，请改用「仅回退对话」".to_string()
                    })?;

                let mut ids = Vec::new();
                for cp in session
                    .turn_checkpoints
                    .iter()
                    .filter(|cp| cp.message_index >= target_message_index)
                {
                    if cp.write_snapshots.is_empty() {
                        ids.extend(cp.pre_edit_snapshot_id.iter().cloned());
                    } else {
                        ids.extend_from_slice(&cp.write_snapshots);
                    }
                }
                let safety = self
                    .capture_snapshot_async(format!("pre-rewind-{now}"))
                    .await
                    .map_err(|e| format!("回退前创建保底快照失败: {e}"))?;
                if action == SessionBranchAction::RewindBoth {
                    rewind_session_messages(&mut session, target_message_index, now);
                } else {
                    session.updated_ms = now;
                }
                session.snapshot_ids.push(safety.id.clone());
                self.restore_edits(&ids, &safety.id, || {
                    self.save_session(&session)
                        .map_err(|e| format!("保存回退会话失败: {e}"))
                })?;
                let _ = self.audit.lock().await.append(
                    "session_rewound",
                    &session.session_id,
                    json!({
                        "session_id": session.session_id,
                        "action": action.as_str(),
                        "target_message_index": target_message_index,
                        "restored_snapshot_id": snap_id,
                        "pre_rewind_snapshot_id": safety.id,
                    }),
                );
                let _ = self.audit.lock().await.flush_checkpoint();
                Ok(SessionBranchResult {
                    session,
                    restored_snapshot_id: Some(snap_id),
                    pre_rewind_snapshot_id: Some(safety.id),
                    rewound_prompt: if action == SessionBranchAction::RewindBoth {
                        rewound_prompt
                    } else {
                        None
                    },
                })
            }
        }
    }
}
