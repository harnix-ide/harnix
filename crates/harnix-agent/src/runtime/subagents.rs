//! 统一子代理编排引擎：复用于 `subagent_explore` / `subagent_review` / 后台并行与续跑。
//! 提供自动上下文压缩、循环保护、动态目录规则、运行中插话纠偏、磁盘持久化续跑与并发槽位管理。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

use super::{
    AgentRuntime, AgentRuntimeConfig, BoxFuture, CompactionState, ExecutionMode, TaskProvenance,
    ToolExecutionRecord, agent_tool_specs, build_active_context_messages_with_options,
    estimate_messages_chars, estimate_tool_specs_tokens, extract_tool_rel_paths,
    is_readonly_agent_tool, join_all_boxed, next_subagent_id, normalized_call_signature,
    now_unix_ms, readonly_explore_tool_specs, reviewer_inherited_selection,
    shrink_oversized_tool_results_for_retry, summarize_subagent_tools, truncate_command_output,
};
use crate::instructions::{
    discover_new_instructions_for_paths, ensure_inside_workspace,
    format_dynamic_instructions_notice,
};
use crate::provider::{
    ChatMessage, ChatRequest, ChatRole, ContentBlock, DataEgressMode, ProviderConfig,
    ProviderError, ReasoningEffort, ResilientProvider, ToolSpec,
};

pub(super) const MAX_CONCURRENT_BACKGROUND_SUBAGENTS: usize = 4;

/// 持久化落盘的子代理对话与状态，支持跨轮次或在父会话压缩后继续续跑（resume）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedSubagentState {
    pub subagent_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
    pub kind: String,
    pub goal: String,
    pub scope: String,
    pub model: String,
    pub provider_id: String,
    pub model_name: String,
    pub egress_mode: DataEgressMode,
    pub reasoning_effort: ReasoningEffort,
    pub status: String,
    pub steps: u32,
    pub tool_calls: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub elapsed_ms: u64,
    pub summary: String,
    pub final_output: String,
    pub error: Option<String>,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub compaction: Option<CompactionState>,
    #[serde(default)]
    pub loaded_instructions: Vec<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

/// 子代理运行中插话通道：通过 `accepting` 与 `queue` 同锁原子切换，杜绝收尾窗口投递丢消息。
pub(super) struct SteerChannel {
    pub accepting: bool,
    pub queue: VecDeque<String>,
}

impl SteerChannel {
    pub fn new() -> Self {
        Self {
            accepting: true,
            queue: VecDeque::new(),
        }
    }
}

#[derive(Clone)]
pub(super) struct BackgroundSubagentHandle {
    pub subagent_id: String,
    pub parent_task_id: String,
    pub session_id: Option<String>,
    pub kind: String,
    pub goal: String,
    pub scope: String,
    pub model: String,
    pub base_in: u64,
    pub base_out: u64,
    pub base_cache_r: u64,
    pub base_cache_w: u64,
    pub cancel: Arc<AtomicBool>,
    pub detached: Arc<AtomicBool>,
    pub steer_channel: Arc<StdMutex<SteerChannel>>,
    pub done_notify: Arc<Notify>,
    pub finished: Arc<AtomicBool>,
    pub tokens_accounted: Arc<AtomicBool>,
    pub outcome: Arc<StdMutex<Option<SubagentRunOutcome>>>,
}

impl BackgroundSubagentHandle {
    pub fn matches_scope(&self, task_id: &str, session_id: Option<&str>) -> bool {
        match (session_id, self.session_id.as_deref()) {
            (Some(s1), Some(s2)) if !s1.is_empty() && !s2.is_empty() => s1 == s2,
            _ => self.parent_task_id == task_id,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct SubagentRunOutcome {
    pub subagent_id: String,
    pub parent_task_id: String,
    pub session_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub steps: u32,
    pub tool_calls: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub elapsed_ms: u64,
    pub final_output: String,
    pub error: Option<String>,
    /// 隔离 worktree 子代理转入父工作区待审队列的补丁 `(patch_id, rel_path)`。
    pub staged_patches: Vec<(String, String)>,
}

impl SubagentRunOutcome {
    pub fn matches_scope(&self, task_id: &str, session_id: Option<&str>) -> bool {
        match (session_id, self.session_id.as_deref()) {
            (Some(s1), Some(s2)) if !s1.is_empty() && !s2.is_empty() => s1 == s2,
            _ => self.parent_task_id == task_id,
        }
    }
}

/// 工作区级子代理状态与后台并发管理器。
pub(super) struct SubagentManager {
    dir: PathBuf,
    io_lock: StdMutex<()>,
    worktree_git_lock: Mutex<()>,
    active: Mutex<HashMap<String, BackgroundSubagentHandle>>,
    completed_recent: Mutex<VecDeque<SubagentRunOutcome>>,
    any_done_notify: Arc<Notify>,
}

impl SubagentManager {
    pub fn open(state_dir: &Path) -> std::io::Result<Self> {
        let dir = state_dir.join("subagents");
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            io_lock: StdMutex::new(()),
            worktree_git_lock: Mutex::new(()),
            active: Mutex::new(HashMap::new()),
            completed_recent: Mutex::new(VecDeque::new()),
            any_done_notify: Arc::new(Notify::new()),
        })
    }

    pub fn save_state(&self, st: &PersistedSubagentState) -> Result<(), String> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.dir.join(format!("{}.json", st.subagent_id));
        let tmp = self.dir.join(format!("{}.json.tmp", st.subagent_id));
        let data = serde_json::to_vec(st).map_err(|e| format!("序列化子代理状态失败: {e}"))?;
        fs::write(&tmp, data).map_err(|e| format!("写入子代理临时状态失败: {e}"))?;
        fs::rename(&tmp, &path).map_err(|e| format!("替换子代理状态文件失败: {e}"))?;
        Ok(())
    }

    pub fn load_state(&self, subagent_id: &str) -> Result<PersistedSubagentState, String> {
        let safe_id = subagent_id.trim();
        if safe_id.is_empty()
            || safe_id.contains('/')
            || safe_id.contains('\\')
            || safe_id.contains("..")
        {
            return Err(format!("非法子代理编号: `{subagent_id}`"));
        }
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.dir.join(format!("{safe_id}.json"));
        let raw = fs::read_to_string(&path).map_err(|_| format!("未找到子代理记录 `{safe_id}`"))?;
        serde_json::from_str(&raw).map_err(|e| format!("解析子代理记录 `{safe_id}` 失败: {e}"))
    }

    pub async fn active_count(&self) -> usize {
        self.active
            .lock()
            .await
            .values()
            .filter(|h| !h.finished.load(Ordering::SeqCst))
            .count()
    }

    pub async fn register_background(
        &self,
        handle: BackgroundSubagentHandle,
    ) -> Result<(), String> {
        let mut map = self.active.lock().await;
        if map
            .get(&handle.subagent_id)
            .is_some_and(|h| !h.finished.load(Ordering::SeqCst))
        {
            return Err(format!(
                "子代理 `{}` 正在后台运行中，请使用 subagent_send 发送纠偏指令或先调用 subagent_wait 等待完成。",
                handle.subagent_id
            ));
        }
        let running = map
            .values()
            .filter(|h| !h.finished.load(Ordering::SeqCst))
            .count();
        if running >= MAX_CONCURRENT_BACKGROUND_SUBAGENTS {
            return Err(format!(
                "后台子代理并发数已达上限（{running}/{MAX_CONCURRENT_BACKGROUND_SUBAGENTS}），请先调用 subagent_wait 等待部分子代理完成。"
            ));
        }
        map.insert(handle.subagent_id.clone(), handle);
        Ok(())
    }

    pub async fn mark_background_finished(&self, subagent_id: &str, outcome: SubagentRunOutcome) {
        let mut map = self.active.lock().await;
        if let Some(handle) = map.get(subagent_id).cloned() {
            if let Ok(mut slot) = handle.outcome.lock() {
                *slot = Some(outcome.clone());
            }
            handle.finished.store(true, Ordering::SeqCst);
            handle.done_notify.notify_waiters();
            // 若父任务已结束并标记 detached，结束即刻从 active 表清理，避免孤儿句柄内存泄漏。
            if handle.detached.load(Ordering::SeqCst) {
                map.remove(subagent_id);
            }
        }
        drop(map);
        let mut recent = self.completed_recent.lock().await;
        recent.retain(|x| x.subagent_id != outcome.subagent_id);
        recent.push_back(outcome);
        while recent.len() > 24 {
            recent.pop_front();
        }
        self.any_done_notify.notify_waiters();
    }

    pub async fn get_handle(&self, subagent_id: &str) -> Option<BackgroundSubagentHandle> {
        self.active.lock().await.get(subagent_id).cloned()
    }

    /// 取消并清理归属指定父任务且尚未结束的后台子代理，避免父任务结束/取消后留下孤儿后台调用或句柄泄漏。
    pub async fn cancel_for_task(&self, parent_task_id: &str) {
        let mut map = self.active.lock().await;
        let mut touched_any = false;
        for h in map.values() {
            if h.parent_task_id == parent_task_id {
                h.detached.store(true, Ordering::SeqCst);
                if !h.finished.load(Ordering::SeqCst) {
                    h.cancel.store(true, Ordering::SeqCst);
                    h.done_notify.notify_waiters();
                    touched_any = true;
                }
            }
        }
        map.retain(|_, h| {
            !(h.parent_task_id == parent_task_id && h.finished.load(Ordering::SeqCst))
        });
        if touched_any {
            self.any_done_notify.notify_waiters();
        }
    }

    pub async fn shutdown_all(&self) {
        let handles: Vec<BackgroundSubagentHandle> =
            self.active.lock().await.values().cloned().collect();
        for h in handles {
            h.cancel.store(true, Ordering::SeqCst);
            h.done_notify.notify_waiters();
        }
        self.any_done_notify.notify_waiters();
    }
}

pub(super) struct ReadonlySubagentParams {
    pub subagent_id: String,
    pub kind: &'static str,
    pub kind_label_zh: &'static str,
    pub goal: String,
    pub scope: String,
    pub provider_cfg: ProviderConfig,
    pub reasoning_effort: ReasoningEffort,
    pub user_config_dir: Option<PathBuf>,
    pub extra_instruction_files: Vec<String>,
    pub tools: Vec<ToolSpec>,
    pub forbid_web_and_git_commit: bool,
    pub messages: Vec<ChatMessage>,
    pub compaction: Option<CompactionState>,
    pub loaded_instructions: Vec<String>,
    pub prior_steps: u32,
    pub prior_tool_calls: usize,
    pub prior_in: u64,
    pub prior_out: u64,
    pub prior_cache_r: u64,
    pub prior_cache_w: u64,
    pub created_ms: u64,
    pub max_steps: Option<u32>,
}

impl AgentRuntime {
    /// 统一加固的只读子代理主循环（explore / review / resume 共用）：
    /// 带 8192 输出预算、自动上下文压缩与 ContextTooLong 恢复、循环保护、动态目录规则、并发只读工具与运行中插话纠偏。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_readonly_subagent_loop(
        &self,
        parent_task_id: &str,
        session_id: Option<&str>,
        mut params: ReadonlySubagentParams,
        cancel_flag: Arc<AtomicBool>,
        steer_channel: Arc<StdMutex<SteerChannel>>,
    ) -> SubagentRunOutcome {
        let sub_id = params.subagent_id.clone();
        let sub_egress = params.provider_cfg.egress_mode;
        let sub_model = format!("{}/{}", params.provider_cfg.id, params.provider_cfg.model);
        let sub_started_ms = now_unix_ms();
        let tool_specs_tokens = estimate_tool_specs_tokens(&params.tools);
        let context_window_tokens =
            (params.provider_cfg.capabilities.context_window as u64).max(8_192);
        let context_char_budget = (context_window_tokens as usize).saturating_mul(3);

        let mut resilient = ResilientProvider::new(params.provider_cfg.clone());
        let mut total_tools = params.prior_tool_calls;
        let mut steps_used = params.prior_steps;
        let mut sub_in = params.prior_in;
        let mut sub_out = params.prior_out;
        let mut sub_cache_r = params.prior_cache_r;
        let mut sub_cache_w = params.prior_cache_w;
        let mut last_prompt_tokens: u64 = 0;
        let mut consecutive_same_failure: HashMap<String, u32> = HashMap::new();
        let mut readonly_repeat_counts: HashMap<String, u32> = HashMap::new();
        let mut loaded_inst_set: HashSet<String> =
            params.loaded_instructions.iter().cloned().collect();
        let mut remaining_inst_bytes: usize = 64 * 1024;
        let mut final_text = String::new();
        let mut sub_err: Option<String> = None;

        for step_iter in 0u32.. {
            if let Some(limit) = params.max_steps
                && step_iter >= limit
            {
                sub_err = Some(format!(
                    "{}已达到自定义步数上限（{limit} 步）",
                    params.kind_label_zh
                ));
                break;
            }
            if cancel_flag.load(Ordering::SeqCst) {
                sub_err = Some(format!("用户已取消，已中止{}", params.kind_label_zh));
                break;
            }
            // 排空主代理中途发来的插话纠偏指令
            {
                let mut drained = Vec::new();
                if let Ok(mut ch) = steer_channel.lock() {
                    while let Some(msg) = ch.queue.pop_front() {
                        if !msg.trim().is_empty() {
                            drained.push(msg);
                        }
                    }
                }
                if !drained.is_empty() {
                    let combined = drained.join("\n");
                    params.messages.push(ChatMessage::text(
                        ChatRole::User,
                        format!("[主代理补充指令]\n{combined}"),
                    ));
                    consecutive_same_failure.clear();
                    readonly_repeat_counts.clear();
                }
            }

            if self
                .maybe_compact_before_step(
                    parent_task_id,
                    session_id,
                    Some(&sub_id),
                    &params.messages,
                    &[],
                    &[],
                    "none",
                    context_window_tokens,
                    context_char_budget,
                    tool_specs_tokens,
                    last_prompt_tokens,
                    &mut params.compaction,
                    &mut resilient,
                )
                .await
            {
                last_prompt_tokens = 0;
            }

            let high_watermark_dedup = params.compaction.is_some()
                || last_prompt_tokens.saturating_mul(100)
                    >= context_window_tokens.saturating_mul(55);
            let mut active_messages = build_active_context_messages_with_options(
                &params.messages,
                params.compaction.as_ref(),
                high_watermark_dedup,
            );

            steps_used += 1;
            self.emit_event(
                parent_task_id,
                "subagent_progress",
                &format!("{} · 第 {steps_used} 步", params.kind_label_zh),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "subagent_id": sub_id,
                    "kind": params.kind,
                    "step": steps_used,
                    "tool_calls": total_tools,
                    "active_tool": "",
                    "input_tokens": sub_in,
                    "output_tokens": sub_out,
                    "elapsed_ms": now_unix_ms().saturating_sub(sub_started_ms),
                }),
            );

            let mut emergency_compacted = false;
            let resp = loop {
                let req = ChatRequest {
                    messages: active_messages.clone(),
                    tools: params.tools.clone(),
                    max_tokens: 8192,
                    temperature: Some(0.1),
                    stream: false,
                    reasoning_effort: params.reasoning_effort,
                };
                match resilient.complete(&req, None).await {
                    Ok(r) => break Ok(r),
                    Err(ProviderError::ContextTooLong { .. }) if !emergency_compacted => {
                        emergency_compacted = true;
                        let compacted = self
                            .force_compact_for_recovery(
                                parent_task_id,
                                session_id,
                                Some(&sub_id),
                                &params.messages,
                                &[],
                                &[],
                                "none",
                                context_char_budget,
                                &mut params.compaction,
                                &mut resilient,
                            )
                            .await;
                        if compacted {
                            active_messages = build_active_context_messages_with_options(
                                &params.messages,
                                params.compaction.as_ref(),
                                true,
                            );
                        }
                        let shrunk = if !compacted
                            || estimate_messages_chars(&active_messages) > context_char_budget
                        {
                            shrink_oversized_tool_results_for_retry(
                                &mut active_messages,
                                context_char_budget / 2,
                            )
                        } else {
                            false
                        };
                        if compacted || shrunk {
                            last_prompt_tokens = 0;
                            continue;
                        }
                        break Err(format!("{}上下文超限且无法继续压缩", params.kind_label_zh));
                    }
                    Err(e) => {
                        break Err(format!("{}调用失败: {e}", params.kind_label_zh));
                    }
                }
            };
            let resp = match resp {
                Ok(r) => r,
                Err(e) => {
                    sub_err = Some(e);
                    break;
                }
            };

            if resp.usage.input_tokens > 0 {
                last_prompt_tokens = resp.usage.input_tokens;
            }
            sub_in = sub_in.saturating_add(resp.usage.input_tokens);
            sub_out = sub_out.saturating_add(resp.usage.output_tokens);
            sub_cache_r = sub_cache_r.saturating_add(resp.usage.cache_read_tokens);
            sub_cache_w = sub_cache_w.saturating_add(resp.usage.cache_write_tokens);
            params.messages.push(ChatMessage {
                role: ChatRole::Assistant,
                content: resp.content.clone(),
            });

            let calls: Vec<(String, String, Value)> = resp
                .tool_calls()
                .into_iter()
                .map(|(id, name, a)| (id.to_string(), name.to_string(), a.clone()))
                .collect();
            if calls.is_empty() {
                // 在同一把锁下原子检查待处理插话或关闭接收窗口，杜绝收尾期间投递丢消息。
                let should_continue = if let Ok(mut ch) = steer_channel.lock() {
                    if !ch.queue.is_empty() {
                        true
                    } else {
                        ch.accepting = false;
                        false
                    }
                } else {
                    false
                };
                if should_continue {
                    continue;
                }
                final_text = resp.text_concat();
                break;
            }

            let active_names: Vec<&str> = calls.iter().map(|(_, name, _)| name.as_str()).collect();
            let active_summary = summarize_subagent_tools(&active_names);
            self.emit_event(
                parent_task_id,
                "subagent_progress",
                &format!(
                    "{} · 第 {steps_used} 步 · {active_summary}",
                    params.kind_label_zh
                ),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "subagent_id": sub_id,
                    "kind": params.kind,
                    "step": steps_used,
                    "tool_calls": total_tools,
                    "active_tool": active_summary,
                    "input_tokens": sub_in,
                    "output_tokens": sub_out,
                    "elapsed_ms": now_unix_ms().saturating_sub(sub_started_ms),
                }),
            );

            let mut futs: Vec<BoxFuture<'_, (ToolExecutionRecord, String)>> =
                Vec::with_capacity(calls.len());
            for (cid, tname, targs) in calls {
                let sig = normalized_call_signature(&tname, &targs);
                let prev_fail = consecutive_same_failure.get(&sig).copied().unwrap_or(0);
                let prev_ro = readonly_repeat_counts.get(&sig).copied().unwrap_or(0);
                let allowed_in_specs = params.tools.iter().any(|t| t.name == tname);
                let forbidden = !allowed_in_specs
                    || !(is_readonly_agent_tool(&tname) || tname == "skill_read")
                    || (params.forbid_web_and_git_commit
                        && matches!(
                            tname.as_str(),
                            "web_fetch" | "web_search" | "git_prepare_commit"
                        ));
                let kind_label = params.kind_label_zh;
                let user_cfg_dir = params.user_config_dir.clone();
                if forbidden {
                    futs.push(Box::pin(async move {
                        (
                            ToolExecutionRecord {
                                call_id: cid,
                                tool_name: tname.clone(),
                                arguments: targs,
                                output: format!("{kind_label}禁止调用工具 `{tname}`"),
                                is_error: true,
                                sandbox_backend: Some("subagent-readonly".to_string()),
                                exit_code: None,
                            },
                            sig,
                        )
                    }));
                } else if prev_fail >= 2 {
                    futs.push(Box::pin(async move {
                        (
                            ToolExecutionRecord {
                                call_id: cid,
                                tool_name: tname.clone(),
                                arguments: targs,
                                output: format!(
                                    "循环保护已拦截：工具 `{tname}` 相同参数已连续失败 {prev_fail} 次，请更换路径或直接汇总已有发现。"
                                ),
                                is_error: true,
                                sandbox_backend: Some("loop-guard".to_string()),
                                exit_code: None,
                            },
                            sig,
                        )
                    }));
                } else if prev_ro >= 2 {
                    futs.push(Box::pin(async move {
                        (
                            ToolExecutionRecord {
                                call_id: cid,
                                tool_name: tname.clone(),
                                arguments: targs,
                                output: "循环保护已拦截：该只读查询已用相同参数返回过结果，请直接复用已有上下文并输出结论。".to_string(),
                                is_error: true,
                                sandbox_backend: Some("loop-guard".to_string()),
                                exit_code: None,
                            },
                            sig,
                        )
                    }));
                } else if tname == "skill_read" {
                    futs.push(Box::pin(async move {
                        let skill_name = targs
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        let resource = targs.get("resource").and_then(Value::as_str);
                        let catalog = crate::skills::discover_skills(
                            &self.workspace_canon,
                            user_cfg_dir.as_deref(),
                        );
                        let rec = match catalog.read_skill(skill_name, resource) {
                            Ok(body) => ToolExecutionRecord {
                                call_id: cid,
                                tool_name: tname,
                                arguments: targs,
                                output: body,
                                is_error: false,
                                sandbox_backend: Some("subagent-readonly".to_string()),
                                exit_code: None,
                            },
                            Err(err) => ToolExecutionRecord {
                                call_id: cid,
                                tool_name: tname,
                                arguments: targs,
                                output: err,
                                is_error: true,
                                sandbox_backend: Some("subagent-readonly".to_string()),
                                exit_code: None,
                            },
                        };
                        (rec, sig)
                    }));
                } else {
                    let sub_supports_vision = params.provider_cfg.capabilities.supports_vision;
                    futs.push(Box::pin(async move {
                        let rec = self
                            .execute_readonly_agent_tool_with_vision(
                                parent_task_id,
                                &cid,
                                &tname,
                                &targs,
                                sub_egress,
                                sub_supports_vision,
                            )
                            .await;
                        (rec, sig)
                    }));
                }
            }
            let recs = join_all_boxed(futs).await;
            total_tools += recs.len();
            let mut tool_blocks: Vec<ContentBlock> = Vec::with_capacity(recs.len());
            for (mut r, sig) in recs {
                if r.is_error {
                    if r.sandbox_backend.as_deref() != Some("loop-guard") {
                        let c = consecutive_same_failure.entry(sig).or_insert(0);
                        *c = c.saturating_add(1);
                    }
                } else {
                    consecutive_same_failure.remove(&sig);
                    let c = readonly_repeat_counts.entry(sig).or_insert(0);
                    *c = c.saturating_add(1);
                    let rel_paths = extract_tool_rel_paths(&r.tool_name, &r.arguments);
                    if !rel_paths.is_empty() {
                        let newly_loaded = discover_new_instructions_for_paths(
                            &self.workspace_canon,
                            &rel_paths,
                            &params.extra_instruction_files,
                            &mut loaded_inst_set,
                            &mut remaining_inst_bytes,
                        );
                        if !newly_loaded.is_empty() {
                            for item in &newly_loaded {
                                if !params.loaded_instructions.contains(&item.rel_path) {
                                    params.loaded_instructions.push(item.rel_path.clone());
                                }
                            }
                            r.output
                                .push_str(&format_dynamic_instructions_notice(&newly_loaded));
                        }
                    }
                }
                let atts = self.take_tool_attachments(parent_task_id, &r.call_id);
                tool_blocks.push(ContentBlock::ToolResult {
                    tool_call_id: r.call_id,
                    content: truncate_command_output(&r.output, 4 * 1024, 4 * 1024),
                    is_error: r.is_error,
                    attachments: atts,
                });
            }
            params.messages.push(ChatMessage {
                role: ChatRole::Tool,
                content: tool_blocks,
            });
        }
        // 无论正常退出、取消还是出错退出，统一关闭运行中插话通道，确保并发 send 自动转入持久化续跑。
        if let Ok(mut ch) = steer_channel.lock() {
            ch.accepting = false;
        }

        let elapsed_ms = now_unix_ms().saturating_sub(sub_started_ms);
        let status_label = if cancel_flag.load(Ordering::SeqCst) {
            "cancelled"
        } else if sub_err.is_some() {
            "failed"
        } else {
            "completed"
        };
        let short_summary = sub_err
            .as_deref()
            .unwrap_or_else(|| final_text.trim())
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(160)
            .collect::<String>();

        let persisted = PersistedSubagentState {
            subagent_id: sub_id.clone(),
            session_id: session_id.map(str::to_string),
            kind: params.kind.to_string(),
            goal: params.goal.clone(),
            scope: params.scope.clone(),
            model: sub_model,
            provider_id: params.provider_cfg.id.clone(),
            model_name: params.provider_cfg.model.clone(),
            egress_mode: sub_egress,
            reasoning_effort: params.reasoning_effort,
            status: status_label.to_string(),
            steps: steps_used,
            tool_calls: total_tools,
            input_tokens: sub_in,
            output_tokens: sub_out,
            cache_read_tokens: sub_cache_r,
            cache_write_tokens: sub_cache_w,
            elapsed_ms,
            summary: short_summary.clone(),
            final_output: final_text.trim().to_string(),
            error: sub_err.clone(),
            messages: params.messages,
            compaction: params.compaction,
            loaded_instructions: params.loaded_instructions,
            created_ms: params.created_ms,
            updated_ms: now_unix_ms(),
        };
        let _ = self.subagents.save_state(&persisted);

        let _ = self.audit.lock().await.append(
            "subagent_completed",
            parent_task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": params.kind,
                "status": status_label,
                "steps": steps_used,
                "tool_calls": total_tools,
                "input_tokens": sub_in,
                "output_tokens": sub_out,
                "cache_read_tokens": sub_cache_r,
                "cache_write_tokens": sub_cache_w,
            }),
        );
        self.emit_event(
            parent_task_id,
            "subagent_completed",
            &format!(
                "{}已完成（{steps_used} 步 / {total_tools} 次工具）",
                params.kind_label_zh
            ),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": params.kind,
                "status": status_label,
                "steps": steps_used,
                "tool_calls": total_tools,
                "input_tokens": sub_in,
                "output_tokens": sub_out,
                "elapsed_ms": elapsed_ms,
                "summary": short_summary,
            }),
        );

        let cfg_snapshot = self.config.lock().await.clone();
        let _ = self
            .run_lifecycle_hooks(
                "subagent_stop",
                parent_task_id,
                session_id,
                &[
                    ("${subagent_id}", sub_id.as_str()),
                    ("${kind}", params.kind),
                    ("${status}", status_label),
                ],
                &cfg_snapshot,
                None,
            )
            .await;

        SubagentRunOutcome {
            subagent_id: sub_id,
            parent_task_id: parent_task_id.to_string(),
            session_id: session_id.map(str::to_string),
            kind: params.kind.to_string(),
            status: status_label.to_string(),
            steps: steps_used,
            tool_calls: total_tools,
            input_tokens: sub_in,
            output_tokens: sub_out,
            cache_read_tokens: sub_cache_r,
            cache_write_tokens: sub_cache_w,
            elapsed_ms,
            final_output: final_text.trim().to_string(),
            error: sub_err,
            staged_patches: Vec::new(),
        }
    }

    /// 构造 `subagent_explore`（新建或续跑）并支持同步返回或 `background=true` 后台并行启动。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn dispatch_subagent_explore(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        args: &Value,
        cfg: &AgentRuntimeConfig,
        active_provider: Option<&ProviderConfig>,
        cancel_flag: Option<Arc<AtomicBool>>,
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "subagent_explore 缺少非空 query".to_string())?;
        let background = args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let resume_id = args
            .get("resume_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(rid) = resume_id {
            return self
                .tool_subagent_send(
                    task_id,
                    session_id,
                    &json!({
                        "subagent_id": rid,
                        "message": query,
                        "background": background,
                    }),
                    cfg,
                    active_provider,
                    cancel_flag,
                    prov,
                )
                .await;
        }

        let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or(".");
        let scope = if scope_raw.trim().is_empty() {
            "."
        } else {
            scope_raw.trim()
        };
        if scope.starts_with('/')
            || scope.contains("..")
            || scope == ".git"
            || scope.starts_with(".git/")
        {
            return Err(format!("非法探索范围 scope: `{scope}`"));
        }
        if ensure_inside_workspace(&self.workspace_canon, Path::new(scope)).is_none() {
            return Err(format!("权限拒绝：探索范围 `{scope}` 越出工作区或不存在"));
        }

        let sub_cfg = match active_provider {
            Some(p) => p.clone(),
            None => super::resolve_connection_execution(
                cfg,
                &prov.model_binding.provider,
                &prov.model_binding.model,
                prov.egress_mode,
            )
            .map_err(|e| format!("构造探索子代理模型配置失败: {e}"))?,
        };
        let sub_id = next_subagent_id("sub-explore");
        let sub_model = format!("{}/{}", sub_cfg.id, sub_cfg.model);
        let params = ReadonlySubagentParams {
            subagent_id: sub_id.clone(),
            kind: "explore",
            kind_label_zh: "只读探索子代理",
            goal: query.to_string(),
            scope: scope.to_string(),
            provider_cfg: sub_cfg,
            reasoning_effort: prov.reasoning_effort,
            user_config_dir: cfg.user_config_dir.clone(),
            extra_instruction_files: cfg.extra_instruction_files.clone(),
            tools: readonly_explore_tool_specs(),
            forbid_web_and_git_commit: false,
            messages: vec![
                ChatMessage::text(
                    ChatRole::System,
                    "你是 Harnix 的只读代码探索子代理。你只能调用提供的只读工具（严禁假设不存在的工具或修改文件）。互不依赖的只读查询可在同一轮并发发起。用尽量少的步数查清问题，最后输出简洁、有证据的结论：精确的文件相对路径、行号范围、关键符号定义与调用关系。不要猜测未读取过的代码。",
                ),
                ChatMessage::text(ChatRole::User, format!("探索范围：{scope}\n问题：{query}")),
            ],
            compaction: None,
            loaded_instructions: Vec::new(),
            prior_steps: 0,
            prior_tool_calls: 0,
            prior_in: 0,
            prior_out: 0,
            prior_cache_r: 0,
            prior_cache_w: 0,
            created_ms: now_unix_ms(),
            max_steps: None,
        };

        if background {
            return self
                .spawn_readonly_subagent_background(task_id, session_id, params, cancel_flag, false)
                .await;
        }

        self.emit_event(
            task_id,
            "subagent_started",
            &format!("启动只读探索子代理: {query}"),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "explore",
                "goal": query,
                "scope": scope,
                "model": sub_model,
                "background": false,
            }),
        );
        let _ = self.audit.lock().await.append(
            "subagent_started",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "explore",
                "scope": scope,
                "query": query,
                "background": false,
            }),
        );

        let cancel = cancel_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let steer_ch = Arc::new(StdMutex::new(SteerChannel::new()));
        let outcome = self
            .run_readonly_subagent_loop(task_id, session_id, params, cancel, steer_ch)
            .await;
        fold_subagent_tokens(prov, &outcome);
        if let Some(err) = outcome.error {
            return Err(err);
        }
        let body = if outcome.final_output.is_empty() {
            format!(
                "[只读探索完成（编号 {}），共 {} 步 / {} 次只读工具，子代理未生成最终摘要]",
                outcome.subagent_id, outcome.steps, outcome.tool_calls
            )
        } else {
            format!(
                "[只读探索摘要 · 编号 {} · {} 步 / {} 次只读工具 · Token {}/{}]\n{}",
                outcome.subagent_id,
                outcome.steps,
                outcome.tool_calls,
                outcome.input_tokens,
                outcome.output_tokens,
                outcome.final_output
            )
        };
        Ok(truncate_command_output(&body, 4 * 1024, 4 * 1024))
    }

    /// 构造 `subagent_review`（新建或续跑）并支持同步返回或 `background=true` 后台并行启动。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn dispatch_subagent_review(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        args: &Value,
        cfg: &AgentRuntimeConfig,
        active_provider: Option<&ProviderConfig>,
        cancel_flag: Option<Arc<AtomicBool>>,
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let focus = args
            .get("focus")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("逻辑错误、安全边界、并发风险与缺失测试");
        let background = args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let resume_id = args
            .get("resume_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(rid) = resume_id {
            return self
                .tool_subagent_send(
                    task_id,
                    session_id,
                    &json!({
                        "subagent_id": rid,
                        "message": focus,
                        "background": background,
                    }),
                    cfg,
                    active_provider,
                    cancel_flag,
                    prov,
                )
                .await;
        }

        let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or(".");
        let scope = if scope_raw.trim().is_empty() {
            "."
        } else {
            scope_raw.trim()
        };
        if scope.starts_with('/')
            || scope.contains("..")
            || scope == ".git"
            || scope.starts_with(".git/")
        {
            return Err(format!("非法审查范围 scope: `{scope}`"));
        }
        if ensure_inside_workspace(&self.workspace_canon, Path::new(scope)).is_none() {
            return Err(format!("权限拒绝：审查范围 `{scope}` 越出工作区或不存在"));
        }

        let (inherit_provider, inherit_model) =
            reviewer_inherited_selection(cfg, &prov.selected_provider, &prov.selected_model);
        let prepared = self.prepare_turn_context(
            cfg,
            super::ExecutionMode::Plan,
            "reviewer",
            None,
            inherit_provider,
            inherit_model,
            None,
            None,
            Some(prov.egress_mode),
            &cfg.extra_instruction_files,
            Some(&format!(
                "{}/{}",
                prov.model_binding.provider, prov.model_binding.model
            )),
            false,
            false,
        )?;
        let sub_cfg = prepared.provider_cfg;
        let sub_model = format!("{}/{}", sub_cfg.id, sub_cfg.model);
        let sub_id = next_subagent_id("subrev");
        let sub_tools = review_subagent_tool_specs();
        let diff_preview = self
            .run_readonly_git(&["diff", "--stat"])
            .await
            .unwrap_or_default();
        let review_prompt = format!(
            "请以独立代码审查者身份，基于只读工具审阅当前工作区改动（不采信实现者口头自辩）。\n\
             审查范围：{scope}\n\
             审查重点：{focus}\n\
             当前 git diff --stat：\n{}\n\
             请只报告真实存在的问题，按严重程度列出文件路径、行号、原因和具体修改建议；若无明显问题请明确说明已核查的范围。",
            if diff_preview.trim().is_empty() {
                "（工作区暂无未暂存 diff，请按 scope 直接读取目标代码）"
            } else {
                diff_preview.trim()
            }
        );

        let params = ReadonlySubagentParams {
            subagent_id: sub_id.clone(),
            kind: "review",
            kind_label_zh: "独立审查子代理",
            goal: focus.to_string(),
            scope: scope.to_string(),
            provider_cfg: sub_cfg,
            reasoning_effort: prov.reasoning_effort,
            user_config_dir: cfg.user_config_dir.clone(),
            extra_instruction_files: cfg.extra_instruction_files.clone(),
            tools: sub_tools,
            forbid_web_and_git_commit: true,
            messages: vec![
                ChatMessage::text(ChatRole::System, prepared.system_prompt),
                ChatMessage::text(ChatRole::User, review_prompt),
            ],
            compaction: None,
            loaded_instructions: prepared.loaded_instruction_paths,
            prior_steps: 0,
            prior_tool_calls: 0,
            prior_in: 0,
            prior_out: 0,
            prior_cache_r: 0,
            prior_cache_w: 0,
            created_ms: now_unix_ms(),
            max_steps: None,
        };

        if background {
            return self
                .spawn_readonly_subagent_background(task_id, session_id, params, cancel_flag, false)
                .await;
        }

        let _ = self.audit.lock().await.append(
            "subagent_started",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "review",
                "scope": scope,
                "focus": focus,
                "background": false,
            }),
        );
        self.emit_event(
            task_id,
            "subagent_started",
            &format!("启动独立审查子代理（范围 `{scope}`）"),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "review",
                "goal": focus,
                "scope": scope,
                "model": sub_model,
                "background": false,
            }),
        );

        let cancel = cancel_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let steer_ch = Arc::new(StdMutex::new(SteerChannel::new()));
        let outcome = self
            .run_readonly_subagent_loop(task_id, session_id, params, cancel, steer_ch)
            .await;
        fold_subagent_tokens(prov, &outcome);
        if let Some(err) = outcome.error {
            return Err(format!("独立审查子代理失败: {err}"));
        }
        let body = if outcome.final_output.is_empty() {
            "审查已完成，但模型未返回文字结论。".to_string()
        } else {
            outcome.final_output
        };
        let warn_note = if prepared.model_binding.warnings.is_empty() {
            String::new()
        } else {
            format!("\n提醒：{}\n", prepared.model_binding.warnings.join("；"))
        };
        Ok(format!(
            "[独立代码审查 {} | {} 步 / {} 工具 / {}+{} tokens]{warn_note}\n{}",
            outcome.subagent_id,
            outcome.steps,
            outcome.tool_calls,
            outcome.input_tokens,
            outcome.output_tokens,
            truncate_command_output(&body, 4 * 1024, 4 * 1024)
        ))
    }

    async fn spawn_readonly_subagent_background(
        &self,
        parent_task_id: &str,
        session_id: Option<&str>,
        params: ReadonlySubagentParams,
        parent_cancel: Option<Arc<AtomicBool>>,
        resumed: bool,
    ) -> Result<String, String> {
        let rt = self
            .self_arc()
            .ok_or_else(|| "运行时引用不可用，无法启动后台子代理".to_string())?;
        let sub_id = params.subagent_id.clone();
        let kind = params.kind.to_string();
        let kind_label_zh = params.kind_label_zh;
        let goal = params.goal.clone();
        let scope = params.scope.clone();
        let model = format!("{}/{}", params.provider_cfg.id, params.provider_cfg.model);
        let cancel = Arc::new(AtomicBool::new(false));
        let detached = Arc::new(AtomicBool::new(false));
        let steer_channel = Arc::new(StdMutex::new(SteerChannel::new()));
        let done_notify = Arc::new(Notify::new());
        let handle = BackgroundSubagentHandle {
            subagent_id: sub_id.clone(),
            parent_task_id: parent_task_id.to_string(),
            session_id: session_id.map(str::to_string),
            kind: kind.clone(),
            goal: goal.clone(),
            scope: scope.clone(),
            model: model.clone(),
            base_in: params.prior_in,
            base_out: params.prior_out,
            base_cache_r: params.prior_cache_r,
            base_cache_w: params.prior_cache_w,
            cancel: Arc::clone(&cancel),
            detached: Arc::clone(&detached),
            steer_channel: Arc::clone(&steer_channel),
            done_notify: Arc::clone(&done_notify),
            finished: Arc::new(AtomicBool::new(false)),
            tokens_accounted: Arc::new(AtomicBool::new(false)),
            outcome: Arc::new(StdMutex::new(None)),
        };
        // 先注册并发槽位成功后再广播 subagent_started，避免超并发失败时在前端留下幽灵运行卡片
        self.subagents.register_background(handle).await?;
        let active_now = self.subagents.active_count().await;
        let _ = self.audit.lock().await.append(
            "subagent_started",
            parent_task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": kind,
                "scope": scope,
                "goal": goal,
                "resumed": resumed,
                "background": true,
            }),
        );
        self.emit_event(
            parent_task_id,
            "subagent_started",
            &if resumed {
                format!("续跑{kind_label_zh} `{sub_id}`")
            } else {
                format!("启动{kind_label_zh}: {goal}")
            },
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": kind,
                "goal": goal,
                "scope": scope,
                "model": model,
                "resumed": resumed,
                "background": true,
            }),
        );

        let tid = parent_task_id.to_string();
        let sid = session_id.map(str::to_string);
        let sub_id_spawn = sub_id.clone();
        tokio::spawn(async move {
            // 若父任务被取消，同步传递取消标志到后台子代理
            let effective_cancel = Arc::clone(&cancel);
            let watcher = parent_cancel.map(|pc| {
                let ec = Arc::clone(&effective_cancel);
                tokio::spawn(async move {
                    while !ec.load(Ordering::SeqCst) {
                        if pc.load(Ordering::SeqCst) {
                            ec.store(true, Ordering::SeqCst);
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                    }
                })
            });
            let outcome = rt
                .run_readonly_subagent_loop(
                    &tid,
                    sid.as_deref(),
                    params,
                    effective_cancel,
                    steer_channel,
                )
                .await;
            if let Some(w) = watcher {
                w.abort();
            }
            rt.subagents
                .mark_background_finished(&sub_id_spawn, outcome)
                .await;
        });

        Ok(format!(
            "已后台启动子代理 `{sub_id}`（类型: {kind}，模型: {model}，范围: `{scope}`，当前并发槽位: {active_now}/{MAX_CONCURRENT_BACKGROUND_SUBAGENTS}）。\n\
             可继续并行派发其他子代理或推进当前工作；需要汇总结果时调用 `subagent_wait`，需要中途纠偏时调用 `subagent_send`。"
        ))
    }

    /// 向运行中的后台子代理发送中途纠偏指令，或基于磁盘持久化对话续跑已完成/失败/中断的子代理。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn tool_subagent_send(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        args: &Value,
        cfg: &AgentRuntimeConfig,
        active_provider: Option<&ProviderConfig>,
        cancel_flag: Option<Arc<AtomicBool>>,
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let sub_id = args
            .get("subagent_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "subagent_send 缺少非空 subagent_id".to_string())?;
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "subagent_send 缺少非空 message".to_string())?;
        let background = args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // 1. 若该子代理仍在接受运行中插话，原子入队；
        //    若已进入收尾落盘阶段，先等其落盘完成、结算未计账增量 Token 并清理旧句柄，再无缝转入磁盘续跑。
        if let Some(handle) = self.subagents.get_handle(sub_id).await {
            let delivered_live = if !handle.finished.load(Ordering::SeqCst) {
                if let Ok(mut ch) = handle.steer_channel.lock() {
                    if ch.accepting {
                        ch.queue.push_back(message.to_string());
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if delivered_live {
                let _ = self.audit.lock().await.append(
                    "subagent_steered",
                    task_id,
                    json!({
                        "session_id": session_id.unwrap_or(""),
                        "subagent_id": sub_id,
                        "message": message,
                    }),
                );
                return Ok(format!(
                    "已向运行中的子代理 `{sub_id}` 投递纠偏指令，将在当前步完成后立即生效。"
                ));
            }
            if handle.kind == "worktree" {
                return Err(format!(
                    "隔离工作树子代理 `{sub_id}` 已进入收尾或已完成，无法再投递纠偏指令；请调用 subagent_wait 回收其待审补丁与结果。"
                ));
            }
            // 只读子代理已关闭接收窗口正在落盘，等待其彻底完成落盘再读取最新磁盘状态续跑
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            while !handle.finished.load(Ordering::SeqCst) {
                let notified = handle.done_notify.notified();
                tokio::pin!(notified);
                if handle.finished.load(Ordering::SeqCst) {
                    break;
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break;
                }
                let _ = tokio::time::timeout(deadline - now, notified).await;
            }
            if !handle.tokens_accounted.swap(true, Ordering::SeqCst)
                && let Ok(slot) = handle.outcome.lock()
                && let Some(out) = slot.as_ref()
            {
                fold_subagent_tokens_delta(
                    prov,
                    out,
                    handle.base_in,
                    handle.base_out,
                    handle.base_cache_r,
                    handle.base_cache_w,
                );
            }
            self.subagents.active.lock().await.remove(sub_id);
        }

        // 2. 否则从磁盘加载已完成/失败/中断的子代理记录并原上下文续跑
        let persisted = self.subagents.load_state(sub_id)?;
        let (kind_static, kind_label_zh, tools, forbid_web) = match persisted.kind.as_str() {
            "review" => (
                "review",
                "独立审查子代理",
                review_subagent_tool_specs(),
                true,
            ),
            "explore" => (
                "explore",
                "只读探索子代理",
                readonly_explore_tool_specs(),
                false,
            ),
            other => {
                return Err(format!(
                    "子代理 `{sub_id}` 类型为 `{other}`，暂不支持对话续跑"
                ));
            }
        };

        let sub_cfg = match super::resolve_connection_execution(
            cfg,
            &persisted.provider_id,
            &persisted.model_name,
            persisted.egress_mode,
        ) {
            Ok(c) => c,
            Err(_) => match active_provider {
                Some(p) => p.clone(),
                None => super::resolve_connection_execution(
                    cfg,
                    &prov.model_binding.provider,
                    &prov.model_binding.model,
                    prov.egress_mode,
                )
                .map_err(|e| format!("构造续跑子代理模型配置失败: {e}"))?,
            },
        };
        let mut messages = persisted.messages;
        messages.push(ChatMessage::text(
            ChatRole::User,
            format!("[续跑追问]\n{message}"),
        ));

        let params = ReadonlySubagentParams {
            subagent_id: persisted.subagent_id.clone(),
            kind: kind_static,
            kind_label_zh,
            goal: format!("{}（续跑: {}）", persisted.goal, message),
            scope: persisted.scope.clone(),
            provider_cfg: sub_cfg.clone(),
            reasoning_effort: persisted.reasoning_effort,
            user_config_dir: cfg.user_config_dir.clone(),
            extra_instruction_files: cfg.extra_instruction_files.clone(),
            tools,
            forbid_web_and_git_commit: forbid_web,
            messages,
            compaction: persisted.compaction,
            loaded_instructions: persisted.loaded_instructions,
            prior_steps: persisted.steps,
            prior_tool_calls: persisted.tool_calls,
            prior_in: persisted.input_tokens,
            prior_out: persisted.output_tokens,
            prior_cache_r: persisted.cache_read_tokens,
            prior_cache_w: persisted.cache_write_tokens,
            created_ms: persisted.created_ms,
            max_steps: None,
        };

        if background {
            return self
                .spawn_readonly_subagent_background(task_id, session_id, params, cancel_flag, true)
                .await;
        }

        self.emit_event(
            task_id,
            "subagent_started",
            &format!("续跑{kind_label_zh} `{sub_id}`"),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": kind_static,
                "goal": params.goal,
                "scope": persisted.scope,
                "model": format!("{}/{}", sub_cfg.id, sub_cfg.model),
                "resumed": true,
                "background": false,
            }),
        );

        let prev_in = persisted.input_tokens;
        let prev_out = persisted.output_tokens;
        let prev_cr = persisted.cache_read_tokens;
        let prev_cw = persisted.cache_write_tokens;
        let cancel = cancel_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let steer_ch = Arc::new(StdMutex::new(SteerChannel::new()));
        let outcome = self
            .run_readonly_subagent_loop(task_id, session_id, params, cancel, steer_ch)
            .await;
        // 仅累加本次续跑新增的 Token，避免重复计账
        prov.total_input_tokens = prov
            .total_input_tokens
            .saturating_add(outcome.input_tokens.saturating_sub(prev_in));
        prov.total_output_tokens = prov
            .total_output_tokens
            .saturating_add(outcome.output_tokens.saturating_sub(prev_out));
        prov.total_cache_read_tokens = prov
            .total_cache_read_tokens
            .saturating_add(outcome.cache_read_tokens.saturating_sub(prev_cr));
        prov.total_cache_write_tokens = prov
            .total_cache_write_tokens
            .saturating_add(outcome.cache_write_tokens.saturating_sub(prev_cw));

        if let Some(err) = outcome.error {
            return Err(err);
        }
        Ok(truncate_command_output(
            &format!(
                "[子代理续跑完成 · 编号 {} · 累计 {} 步 / {} 次工具]\n{}",
                outcome.subagent_id, outcome.steps, outcome.tool_calls, outcome.final_output
            ),
            4 * 1024,
            4 * 1024,
        ))
    }

    /// 等待一个或多个后台子代理完成（先注册 Notify 再检查状态，零丢唤醒、零空转轮询）。
    pub(super) async fn tool_subagent_wait(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        args: &Value,
        cancel_flag: Option<Arc<AtomicBool>>,
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let requested_ids: Vec<String> = args
            .get("subagent_ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let wait_all = args
            .get("wait_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(60)
            .clamp(1, 300);

        let target_ids: Vec<String> = if requested_ids.is_empty() {
            self.subagents
                .active
                .lock()
                .await
                .values()
                .filter(|h| h.matches_scope(task_id, session_id))
                .map(|h| h.subagent_id.clone())
                .collect()
        } else {
            requested_ids
        };
        if target_ids.is_empty() {
            return Ok("当前没有正在运行或待回收的后台子代理。".to_string());
        }

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
        loop {
            // 先创建 notified waiter 再加锁检查，杜绝状态检查与 await 之间丢失唤醒信号。
            let notified = self.subagents.any_done_notify.notified();
            tokio::pin!(notified);
            let mut finished_count = 0usize;
            let mut known_count = 0usize;
            {
                let map = self.subagents.active.lock().await;
                for id in &target_ids {
                    if let Some(h) = map.get(id)
                        && h.matches_scope(task_id, session_id)
                    {
                        known_count += 1;
                        if h.finished.load(Ordering::SeqCst) {
                            finished_count += 1;
                        }
                    }
                }
            }
            if known_count == 0
                || (wait_all && finished_count >= known_count)
                || (!wait_all && finished_count > 0)
            {
                break;
            }
            if cancel_flag
                .as_ref()
                .is_some_and(|f| f.load(Ordering::SeqCst))
            {
                return Err("用户已取消等待后台子代理".to_string());
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let wait_for = (deadline - now).min(std::time::Duration::from_millis(250));
            let _ = tokio::time::timeout(wait_for, notified).await;
        }

        let mut finished_reports = Vec::new();
        let mut still_running = Vec::new();
        let mut unknown = Vec::new();
        let mut map = self.subagents.active.lock().await;
        for id in &target_ids {
            if let Some(h) = map.get(id) {
                if !h.matches_scope(task_id, session_id) {
                    unknown.push(format!("{id}（归属其他会话，禁止跨会话回收）"));
                    continue;
                }
                if h.finished.load(Ordering::SeqCst) {
                    if let Ok(slot) = h.outcome.lock()
                        && let Some(out) = slot.clone()
                    {
                        if !h.tokens_accounted.swap(true, Ordering::SeqCst) {
                            fold_subagent_tokens_delta(
                                prov,
                                &out,
                                h.base_in,
                                h.base_out,
                                h.base_cache_r,
                                h.base_cache_w,
                            );
                        }
                        finished_reports.push(out);
                    }
                } else {
                    still_running.push(format!("`{}`（{} · {}）", h.subagent_id, h.kind, h.goal));
                }
            } else if let Ok(st) = self.subagents.load_state(id) {
                let cross_session = match (session_id, st.session_id.as_deref()) {
                    (Some(s1), Some(s2)) if !s1.is_empty() && !s2.is_empty() => s1 != s2,
                    _ => false,
                };
                if cross_session {
                    unknown.push(format!("{id}（归属其他会话，禁止跨会话回收）"));
                    continue;
                }
                finished_reports.push(SubagentRunOutcome {
                    subagent_id: st.subagent_id,
                    parent_task_id: task_id.to_string(),
                    session_id: session_id.map(str::to_string),
                    kind: st.kind,
                    status: st.status,
                    steps: st.steps,
                    tool_calls: st.tool_calls,
                    input_tokens: st.input_tokens,
                    output_tokens: st.output_tokens,
                    cache_read_tokens: st.cache_read_tokens,
                    cache_write_tokens: st.cache_write_tokens,
                    elapsed_ms: st.elapsed_ms,
                    final_output: st.final_output,
                    error: st.error,
                    staged_patches: Vec::new(),
                });
            } else {
                unknown.push(id.clone());
            }
        }
        // 清理已汇报完成的后台句柄，释放记录表，并把 worktree 待审补丁合入父任务 provenance
        let mut file_touchers: HashMap<String, Vec<String>> = HashMap::new();
        for rep in &finished_reports {
            map.remove(&rep.subagent_id);
            for (pid, rel) in &rep.staged_patches {
                if !prov.patch_ids.contains(pid) {
                    prov.patch_ids.push(pid.clone());
                }
                let entry = file_touchers.entry(rel.clone()).or_default();
                let label = format!("{} ({pid})", rep.subagent_id);
                if !entry.contains(&label) {
                    entry.push(label);
                }
            }
        }
        drop(map);

        // 也把同会话近期已完成的 worktree 改动文件纳入跨分支重叠冲突检查
        {
            let recent = self.subagents.completed_recent.lock().await;
            for r in recent.iter() {
                if r.matches_scope(task_id, session_id)
                    && r.kind == "worktree"
                    && !finished_reports
                        .iter()
                        .any(|cur| cur.subagent_id == r.subagent_id)
                {
                    for (pid, rel) in &r.staged_patches {
                        if let Some(entry) = file_touchers.get_mut(rel) {
                            let label = format!("{} ({pid})", r.subagent_id);
                            if !entry.contains(&label) {
                                entry.push(label);
                            }
                        }
                    }
                }
            }
        }
        let mut overlap_conflicts: Vec<String> = file_touchers
            .into_iter()
            .filter(|(_, who)| who.len() > 1)
            .map(|(rel, who)| format!("- `{rel}` 被多个并行工作树同时修改：{}", who.join(" vs ")))
            .collect();
        for rep in &finished_reports {
            if rep.kind == "worktree"
                && let Some(err) = rep.error.as_deref()
                && (err.contains("合并冲突") || err.contains("冲突"))
            {
                overlap_conflicts.push(format!("- `{}` 回收三方合并冲突：{err}", rep.subagent_id));
            }
        }
        overlap_conflicts.sort();

        let mut out = String::new();
        if !finished_reports.is_empty() {
            out.push_str(&format!(
                "已完成的子代理（{} 项）：\n",
                finished_reports.len()
            ));
            for rep in &finished_reports {
                out.push_str(&format!(
                    "\n### {} [{} · {} · {} 步 / {} 次工具 · {}ms · Token {}/{}]\n",
                    rep.subagent_id,
                    rep.kind,
                    rep.status,
                    rep.steps,
                    rep.tool_calls,
                    rep.elapsed_ms,
                    rep.input_tokens,
                    rep.output_tokens
                ));
                if !rep.staged_patches.is_empty() {
                    let plist: Vec<String> = rep
                        .staged_patches
                        .iter()
                        .map(|(pid, rel)| format!("{pid} ({rel})"))
                        .collect();
                    out.push_str(&format!("待审补丁：{}\n", plist.join(", ")));
                }
                if let Some(err) = &rep.error {
                    out.push_str(&format!("错误：{err}\n"));
                } else if rep.final_output.is_empty() {
                    out.push_str("（未输出正文摘要）\n");
                } else {
                    out.push_str(&truncate_command_output(&rep.final_output, 2048, 2048));
                    out.push('\n');
                }
            }
        }
        if !overlap_conflicts.is_empty() {
            out.push_str(&format!(
                "\n[跨分支冲突预警] 以下文件被多个并行 Worktree 子代理同时修改，合并/批准补丁前请先核对冲突：\n{}\n",
                overlap_conflicts.join("\n")
            ));
        }
        if !still_running.is_empty() {
            out.push_str(&format!(
                "\n仍在运行的子代理（{} 项）：{}\n",
                still_running.len(),
                still_running.join("、")
            ));
        }
        if !unknown.is_empty() {
            out.push_str(&format!("\n未找到的子代理编号：{}\n", unknown.join(", ")));
        }
        Ok(truncate_command_output(&out, 6 * 1024, 6 * 1024))
    }

    /// 非阻塞查询当前后台子代理并发槽位、运行状态与近期已完成记录（按当前会话隔离）。
    pub(super) async fn tool_subagent_status(
        &self,
        task_id: &str,
        session_id: Option<&str>,
    ) -> String {
        let map = self.subagents.active.lock().await;
        let global_running = map
            .values()
            .filter(|h| !h.finished.load(Ordering::SeqCst))
            .count();
        let running: Vec<String> = map
            .values()
            .filter(|h| h.matches_scope(task_id, session_id) && !h.finished.load(Ordering::SeqCst))
            .map(|h| {
                format!(
                    "- `{}` [{} · {}] 范围 `{}` · 目标：{}",
                    h.subagent_id, h.kind, h.model, h.scope, h.goal
                )
            })
            .collect();
        let ready_to_collect: Vec<String> = map
            .values()
            .filter(|h| h.matches_scope(task_id, session_id) && h.finished.load(Ordering::SeqCst))
            .map(|h| {
                format!(
                    "- `{}` [{}] 已完成待 subagent_wait 回收",
                    h.subagent_id, h.kind
                )
            })
            .collect();
        drop(map);

        let recent: Vec<String> = self
            .subagents
            .completed_recent
            .lock()
            .await
            .iter()
            .rev()
            .filter(|r| r.matches_scope(task_id, session_id))
            .take(8)
            .map(|r| {
                format!(
                    "- `{}` [{} · {} · {} 步 / {} 工具]",
                    r.subagent_id, r.kind, r.status, r.steps, r.tool_calls
                )
            })
            .collect();

        let mut out = format!(
            "子代理并发槽位：{global_running}/{MAX_CONCURRENT_BACKGROUND_SUBAGENTS} 运行中（当前会话 {} 项）\n",
            running.len()
        );
        if !running.is_empty() {
            out.push_str("\n运行中：\n");
            out.push_str(&running.join("\n"));
            out.push('\n');
        }
        if !ready_to_collect.is_empty() {
            out.push_str("\n待回收：\n");
            out.push_str(&ready_to_collect.join("\n"));
            out.push('\n');
        }
        if !recent.is_empty() {
            out.push_str("\n近期已完成（可用 subagent_send 续跑）：\n");
            out.push_str(&recent.join("\n"));
            out.push('\n');
        }
        out
    }

    /// 按名称派发 `.harnix/agents/*.md` 或用户级 `agents/*.md` 中定义的自定义子代理。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_subagent_custom<'a>(
        &'a self,
        task_id: &'a str,
        session_id: Option<&'a str>,
        mode: ExecutionMode,
        args: &'a Value,
        cfg: &'a AgentRuntimeConfig,
        active_provider: Option<&'a ProviderConfig>,
        cancel_flag: Option<Arc<AtomicBool>>,
        prov: &'a mut TaskProvenance,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let agent_name = args
                .get("agent")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "subagent_run 缺少非空 agent 名称".to_string())?;
            let task_desc = args
                .get("task")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "subagent_run 缺少非空 task 描述".to_string())?;
            let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or(".");
            let scope = if scope_raw.trim().is_empty() {
                "."
            } else {
                scope_raw.trim()
            };
            if scope.starts_with('/')
                || scope.contains("..")
                || scope == ".git"
                || scope.starts_with(".git/")
            {
                return Err(format!("非法子代理范围 scope: `{scope}`"));
            }
            if ensure_inside_workspace(&self.workspace_canon, Path::new(scope)).is_none() {
                return Err(format!("权限拒绝：子代理范围 `{scope}` 越出工作区或不存在"));
            }
            let background = args
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let spec = crate::custom_agents::find_custom_subagent(
                &self.workspace_canon,
                cfg.user_config_dir.as_deref(),
                agent_name,
            )
            .ok_or_else(|| {
                format!(
                    "未找到自定义子代理 `{agent_name}`，请核对 `<available_custom_agents>` 列表"
                )
            })?;

            if spec.is_worktree() && mode == ExecutionMode::Plan {
                return Err(format!(
                    "规划模式（Plan）禁止启动可写隔离自定义子代理 `{}`（isolation: worktree）",
                    spec.name
                ));
            }

            // 解析自定义模型覆盖（格式 `provider/model` 或沿用主代理模型）
            let sub_cfg = if let Some(model_spec) = spec.model.as_deref() {
                if let Some((p_id, m_name)) = model_spec.split_once('/') {
                    super::resolve_connection_execution(
                        cfg,
                        p_id.trim(),
                        m_name.trim(),
                        prov.egress_mode,
                    )
                    .unwrap_or_else(|_| {
                        active_provider.cloned().unwrap_or_else(|| {
                            ProviderConfig::from_preset_or_default(
                                &prov.model_binding.provider,
                                Some(&prov.model_binding.model),
                                None,
                                String::new(),
                                prov.egress_mode,
                            )
                        })
                    })
                } else {
                    super::resolve_connection_execution(
                        cfg,
                        &prov.model_binding.provider,
                        model_spec.trim(),
                        prov.egress_mode,
                    )
                    .unwrap_or_else(|_| {
                        active_provider.cloned().unwrap_or_else(|| {
                            ProviderConfig::from_preset_or_default(
                                &prov.model_binding.provider,
                                Some(&prov.model_binding.model),
                                None,
                                String::new(),
                                prov.egress_mode,
                            )
                        })
                    })
                }
            } else {
                match active_provider {
                    Some(p) => p.clone(),
                    None => super::resolve_connection_execution(
                        cfg,
                        &prov.model_binding.provider,
                        &prov.model_binding.model,
                        prov.egress_mode,
                    )
                    .map_err(|e| format!("构造自定义子代理模型配置失败: {e}"))?,
                }
            };

            let sub_effort = match spec.reasoning_effort.as_deref() {
                Some("low") => ReasoningEffort::Low,
                Some("medium") => ReasoningEffort::Medium,
                Some("high") => ReasoningEffort::High,
                Some("auto") => ReasoningEffort::Auto,
                _ => prov.reasoning_effort,
            };

            if spec.is_worktree() {
                return self
                    .dispatch_subagent_worktree_with_custom(
                        task_id,
                        session_id,
                        task_desc,
                        scope,
                        background,
                        cfg,
                        sub_cfg,
                        sub_effort,
                        Some(&spec),
                        cancel_flag,
                        prov,
                    )
                    .await;
            }

            let mut tools = readonly_explore_tool_specs();
            tools.retain(|t| spec.allows_tool(&t.name));
            let sub_id = next_subagent_id(&format!("sub-{}", spec.name));
            let sub_model = format!("{}/{}", sub_cfg.id, sub_cfg.model);
            let params = ReadonlySubagentParams {
                subagent_id: sub_id.clone(),
                kind: "custom",
                kind_label_zh: "自定义子代理",
                goal: format!("[{}] {}", spec.name, task_desc),
                scope: scope.to_string(),
                provider_cfg: sub_cfg,
                reasoning_effort: sub_effort,
                user_config_dir: cfg.user_config_dir.clone(),
                extra_instruction_files: cfg.extra_instruction_files.clone(),
                tools,
                forbid_web_and_git_commit: !spec.allows_tool("web_fetch"),
                messages: vec![
                    ChatMessage::text(ChatRole::System, spec.system_prompt.clone()),
                    ChatMessage::text(
                        ChatRole::User,
                        format!("作用范围：{scope}\n任务：{task_desc}"),
                    ),
                ],
                compaction: None,
                loaded_instructions: Vec::new(),
                prior_steps: 0,
                prior_tool_calls: 0,
                prior_in: 0,
                prior_out: 0,
                prior_cache_r: 0,
                prior_cache_w: 0,
                created_ms: now_unix_ms(),
                max_steps: spec.max_steps,
            };

            if background {
                return self
                    .spawn_readonly_subagent_background(
                        task_id,
                        session_id,
                        params,
                        cancel_flag,
                        false,
                    )
                    .await;
            }

            self.emit_event(
                task_id,
                "subagent_started",
                &format!("启动自定义子代理 `{}`: {task_desc}", spec.name),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "subagent_id": sub_id,
                    "kind": "custom",
                    "agent": spec.name,
                    "goal": task_desc,
                    "scope": scope,
                    "model": sub_model,
                    "background": false,
                }),
            );
            let cancel = cancel_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
            let steer_ch = Arc::new(StdMutex::new(SteerChannel::new()));
            let outcome = self
                .run_readonly_subagent_loop(task_id, session_id, params, cancel, steer_ch)
                .await;
            fold_subagent_tokens(prov, &outcome);
            if let Some(err) = outcome.error {
                return Err(err);
            }
            Ok(truncate_command_output(
                &format!(
                    "[自定义子代理 `{}` 完成 · 编号 {} · {} 步 / {} 工具]\n{}",
                    spec.name,
                    outcome.subagent_id,
                    outcome.steps,
                    outcome.tool_calls,
                    outcome.final_output
                ),
                4 * 1024,
                4 * 1024,
            ))
        })
    }

    /// 构造并启动隔离 Git Worktree 可写子代理（支持 `background=true` 多分支并行、循环保护、子目录规则与中途纠偏）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_subagent_worktree<'a>(
        &'a self,
        task_id: &'a str,
        session_id: Option<&'a str>,
        args: &'a Value,
        cfg: &'a AgentRuntimeConfig,
        active_provider: Option<&'a ProviderConfig>,
        cancel_flag: Option<Arc<AtomicBool>>,
        prov: &'a mut TaskProvenance,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let task_desc = args
                .get("task")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "subagent_worktree 缺少非空 task".to_string())?
                .to_string();
            let scope = args
                .get("scope")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(".")
                .to_string();
            if scope.starts_with('/')
                || scope.contains("..")
                || scope == ".git"
                || scope.starts_with(".git/")
            {
                return Err(format!("非法工作树范围 scope: `{scope}`"));
            }
            if ensure_inside_workspace(&self.workspace_canon, Path::new(&scope)).is_none() {
                return Err(format!("权限拒绝：工作树范围 `{scope}` 越出工作区或不存在"));
            }
            let background = args
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let sub_cfg = match active_provider {
                Some(p) => p.clone(),
                None => super::resolve_connection_execution(
                    cfg,
                    &prov.model_binding.provider,
                    &prov.model_binding.model,
                    prov.egress_mode,
                )
                .map_err(|e| format!("构造子代理模型配置失败: {e}"))?,
            };
            self.dispatch_subagent_worktree_with_custom(
                task_id,
                session_id,
                &task_desc,
                &scope,
                background,
                cfg,
                sub_cfg,
                prov.reasoning_effort,
                None,
                cancel_flag,
                prov,
            )
            .await
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_subagent_worktree_with_custom(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        task_desc: &str,
        scope: &str,
        background: bool,
        cfg: &AgentRuntimeConfig,
        sub_cfg: ProviderConfig,
        reasoning_effort: ReasoningEffort,
        custom_spec: Option<&crate::custom_agents::CustomSubagentSpec>,
        cancel_flag: Option<Arc<AtomicBool>>,
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let base = self
            .run_readonly_git(&["rev-parse", "--verify", "HEAD"])
            .await
            .map_err(|_| "subagent_worktree 需要当前目录为包含至少一次提交的 Git 仓库".to_string())?
            .trim()
            .to_string();
        let sub_id = next_subagent_id(custom_spec.map(|s| s.name.as_str()).unwrap_or("subwt"));
        let sub_model = format!("{}/{}", sub_cfg.id, sub_cfg.model);
        let wt_params = WorktreeSubagentParams {
            subagent_id: sub_id.clone(),
            base_commit: base,
            task_desc: task_desc.to_string(),
            scope: scope.to_string(),
            cfg: cfg.clone(),
            provider_cfg: sub_cfg,
            model_binding: prov.model_binding.clone(),
            selected_provider: prov.selected_provider.clone(),
            selected_model: prov.selected_model.clone(),
            reasoning_effort,
            egress_mode: prov.egress_mode,
            custom_system_prompt: custom_spec.map(|s| s.system_prompt.clone()),
            allowed_tools: custom_spec.map(|s| s.tools.clone()).unwrap_or_default(),
            disallowed_tools: custom_spec
                .map(|s| s.disallowed_tools.clone())
                .unwrap_or_default(),
            max_steps: custom_spec.and_then(|s| s.max_steps),
        };
        if background {
            let rt = self
                .self_arc()
                .ok_or_else(|| "运行时引用不可用，无法后台启动隔离工作树子代理".to_string())?;
            let cancel = Arc::new(AtomicBool::new(false));
            let detached = Arc::new(AtomicBool::new(false));
            let steer_channel = Arc::new(StdMutex::new(SteerChannel::new()));
            let done_notify = Arc::new(Notify::new());
            let handle = BackgroundSubagentHandle {
                subagent_id: sub_id.clone(),
                parent_task_id: task_id.to_string(),
                session_id: session_id.map(str::to_string),
                kind: "worktree".to_string(),
                goal: task_desc.to_string(),
                scope: scope.to_string(),
                model: sub_model.clone(),
                base_in: 0,
                base_out: 0,
                base_cache_r: 0,
                base_cache_w: 0,
                cancel: Arc::clone(&cancel),
                detached: Arc::clone(&detached),
                steer_channel: Arc::clone(&steer_channel),
                done_notify: Arc::clone(&done_notify),
                finished: Arc::new(AtomicBool::new(false)),
                tokens_accounted: Arc::new(AtomicBool::new(false)),
                outcome: Arc::new(StdMutex::new(None)),
            };
            self.subagents.register_background(handle).await?;
            let active_now = self.subagents.active_count().await;
            let _ = self.audit.lock().await.append(
                "subagent_started",
                task_id,
                json!({
                    "session_id": session_id.unwrap_or(""),
                    "subagent_id": sub_id,
                    "kind": "worktree",
                    "scope": scope,
                    "background": true,
                }),
            );
            self.emit_event(
                task_id,
                "subagent_started",
                &format!("启动隔离工作树子任务（范围 `{scope}`）"),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "subagent_id": sub_id,
                    "kind": "worktree",
                    "goal": task_desc,
                    "scope": scope,
                    "model": sub_model,
                    "background": true,
                }),
            );

            let tid = task_id.to_string();
            let sid = session_id.map(str::to_string);
            let sub_id_spawn = sub_id.clone();
            tokio::spawn(async move {
                let effective_cancel = Arc::clone(&cancel);
                let watcher = cancel_flag.map(|pc| {
                    let ec = Arc::clone(&effective_cancel);
                    tokio::spawn(async move {
                        while !ec.load(Ordering::SeqCst) {
                            if pc.load(Ordering::SeqCst) {
                                ec.store(true, Ordering::SeqCst);
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        }
                    })
                });
                let outcome = rt
                    .run_worktree_subagent_loop(
                        &tid,
                        sid.as_deref(),
                        wt_params,
                        effective_cancel,
                        steer_channel,
                    )
                    .await;
                if let Some(w) = watcher {
                    w.abort();
                }
                rt.subagents
                    .mark_background_finished(&sub_id_spawn, outcome)
                    .await;
            });

            return Ok(format!(
                "已后台启动隔离工作树子代理 `{sub_id}`（模型: {sub_model}，范围: `{scope}`，当前并发槽位: {active_now}/{MAX_CONCURRENT_BACKGROUND_SUBAGENTS}）。\n\
             可继续并行启动其他独立模块的 worktree 子代理；完成后调用 `subagent_wait` 统一回收补丁并自动做跨分支冲突检测，运行中可用 `subagent_send` 纠偏。"
            ));
        }

        let _ = self.audit.lock().await.append(
            "subagent_started",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "worktree",
                "scope": scope,
                "background": false,
            }),
        );
        self.emit_event(
            task_id,
            "subagent_started",
            &format!("启动隔离工作树子任务（范围 `{scope}`）"),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "worktree",
                "goal": task_desc,
                "scope": scope,
                "model": sub_model,
                "background": false,
            }),
        );
        let cancel = cancel_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let steer_ch = Arc::new(StdMutex::new(SteerChannel::new()));
        let outcome = self
            .run_worktree_subagent_loop(task_id, session_id, wt_params, cancel, steer_ch)
            .await;
        fold_subagent_tokens(prov, &outcome);
        for (pid, _) in &outcome.staged_patches {
            if !prov.patch_ids.contains(pid) {
                prov.patch_ids.push(pid.clone());
            }
        }
        if let Some(err) = outcome.error {
            return Err(format!("隔离工作树子任务失败: {err}"));
        }
        let patch_note = if outcome.staged_patches.is_empty() {
            "未产生可提交的待审补丁。".to_string()
        } else {
            let formatted: Vec<String> = outcome
                .staged_patches
                .iter()
                .map(|(pid, rel)| format!("{pid} ({rel})"))
                .collect();
            format!(
                "已将 {} 处改动转为待审补丁（尚未写入主工作区，请人工审阅确认）：{}",
                formatted.len(),
                formatted.join(", ")
            )
        };
        Ok(format!(
            "[隔离工作树子任务 {} | {} 步 / {} 工具 / {}+{} tokens]\n{patch_note}\n{}",
            outcome.subagent_id,
            outcome.steps,
            outcome.tool_calls,
            outcome.input_tokens,
            outcome.output_tokens,
            outcome.final_output
        ))
    }

    async fn run_worktree_subagent_loop(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        params: WorktreeSubagentParams,
        cancel_flag: Arc<AtomicBool>,
        steer_channel: Arc<StdMutex<SteerChannel>>,
    ) -> SubagentRunOutcome {
        let sub_id = params.subagent_id.clone();
        let sub_started_ms = now_unix_ms();
        let wt_path = self.scratch_dir.join(format!("wt-{task_id}-{sub_id}"));
        let state_path = self
            .scratch_dir
            .join(format!("wt-state-{task_id}-{sub_id}"));
        if let Err(e) = fs::create_dir_all(&self.scratch_dir) {
            return self
                .finish_worktree_error(
                    task_id,
                    session_id,
                    &sub_id,
                    sub_started_ms,
                    format!("创建隔离目录失败: {e}"),
                )
                .await;
        }

        let add_out = {
            let _wt_lock = self.subagents.worktree_git_lock.lock().await;
            tokio::process::Command::new("git")
                .current_dir(&self.workspace_canon)
                .env("GIT_OPTIONAL_LOCKS", "0")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args([
                    "worktree",
                    "add",
                    "--detach",
                    &wt_path.to_string_lossy(),
                    &params.base_commit,
                ])
                .output()
                .await
        };
        let add_out = match add_out {
            Ok(out) => out,
            Err(e) => {
                return self
                    .finish_worktree_error(
                        task_id,
                        session_id,
                        &sub_id,
                        sub_started_ms,
                        format!("创建 git worktree 失败: {e}"),
                    )
                    .await;
            }
        };
        if !add_out.status.success() {
            return self
                .finish_worktree_error(
                    task_id,
                    session_id,
                    &sub_id,
                    sub_started_ms,
                    format!(
                        "创建 git worktree 失败: {}",
                        String::from_utf8_lossy(&add_out.stderr).trim()
                    ),
                )
                .await;
        }

        struct WorktreeCleanup {
            retain: bool,
            cleaned: bool,
            repo_root: PathBuf,
            wt_path: PathBuf,
            state_path: PathBuf,
        }
        impl Drop for WorktreeCleanup {
            fn drop(&mut self) {
                if self.retain || self.cleaned {
                    return;
                }
                let _ = std::process::Command::new("git")
                    .current_dir(&self.repo_root)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .args([
                        "worktree",
                        "remove",
                        "--force",
                        &self.wt_path.to_string_lossy(),
                    ])
                    .output();
                let _ = fs::remove_dir_all(&self.wt_path);
                let _ = fs::remove_dir_all(&self.state_path);
            }
        }
        let mut cleanup = WorktreeCleanup {
            retain: false,
            cleaned: false,
            repo_root: self.workspace_canon.clone(),
            wt_path: wt_path.clone(),
            state_path: state_path.clone(),
        };

        let child_provider = params.provider_cfg.clone();
        let mut resilient = ResilientProvider::new(params.provider_cfg.clone());
        let mut child_cfg = params.cfg.clone();
        child_cfg.enable_project_hooks = false;
        let child_rt = match AgentRuntime::open(
            wt_path.clone(),
            state_path.clone(),
            state_path.join("cp.json"),
            child_cfg.clone(),
        ) {
            Ok(rt) => rt,
            Err(e) => {
                return self
                    .finish_worktree_error(
                        task_id,
                        session_id,
                        &sub_id,
                        sub_started_ms,
                        format!("打开隔离子工作树运行时失败: {e}"),
                    )
                    .await;
            }
        };
        let child_rt = if let Some(sb) = &self.sandbox_override {
            match Arc::try_unwrap(child_rt) {
                Ok(inner) => Arc::new(inner.with_sandbox_override(Arc::clone(sb))),
                Err(existing) => existing,
            }
        } else {
            child_rt
        };

        let mut sub_tools = agent_tool_specs(ExecutionMode::Execute);
        sub_tools.retain(|t| {
            let base_ok = matches!(
                t.name.as_str(),
                "fs_read"
                    | "fs_search"
                    | "fs_find"
                    | "fs_list"
                    | "fs_edit"
                    | "fs_write"
                    | "fs_multi_edit"
                    | "apply_patch"
                    | "fs_delete"
                    | "proc_exec"
            );
            if !base_ok {
                return false;
            }
            if params
                .disallowed_tools
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&t.name))
            {
                return false;
            }
            if params.allowed_tools.is_empty() {
                true
            } else {
                params
                    .allowed_tools
                    .iter()
                    .any(|a| a == "*" || a.eq_ignore_ascii_case(&t.name))
            }
        });
        let sys_prompt = params.custom_system_prompt.clone().unwrap_or_else(|| {
            "你在独立的 Git Worktree 临时副本中完成子任务，不会直接改动主工作区。只修改任务需要的文件，完成后简明总结改动与验证结果。".to_string()
        });
        let mut sub_messages = vec![
            ChatMessage::text(ChatRole::System, sys_prompt),
            ChatMessage::text(
                ChatRole::User,
                format!("范围提示：{}\n任务：{}", params.scope, params.task_desc),
            ),
        ];
        let mut child_prov = TaskProvenance {
            task_id: sub_id.clone(),
            workspace_root: wt_path.display().to_string(),
            role: "implementer".to_string(),
            prompt: params.task_desc.clone(),
            model_binding: params.model_binding.clone(),
            selected_provider: params.selected_provider.clone(),
            selected_model: params.selected_model.clone(),
            reasoning_effort: params.reasoning_effort,
            egress_mode: params.egress_mode,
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
            status: "running".to_string(),
            error: None,
            created_ms: now_unix_ms(),
            finished_ms: None,
            task_plan: vec![],
            modified_files: vec![],
            verification_status: "none".to_string(),
            last_verification_command: None,
            session_id: None,
            structured_output: None,
            estimated_cost_usd: 0.0,
        };

        let mut sub_in = 0u64;
        let mut sub_out = 0u64;
        let mut sub_cache_r = 0u64;
        let mut sub_cache_w = 0u64;
        let mut total_tools = 0usize;
        let mut steps_used = 0u32;
        let mut final_text = String::new();
        let mut sub_err: Option<String> = None;

        let mut written = Vec::new();
        let wt_tool_tokens = estimate_tool_specs_tokens(&sub_tools);
        let wt_ctx_window = (child_provider.capabilities.context_window as u64).max(8_192);
        let wt_ctx_chars = (wt_ctx_window as usize).saturating_mul(3);
        let mut wt_compaction: Option<CompactionState> = None;
        let mut wt_last_prompt_tokens: u64 = 0;
        let mut consecutive_same_failure: HashMap<String, u32> = HashMap::new();
        let mut readonly_repeat_counts: HashMap<String, u32> = HashMap::new();
        let mut loaded_inst_set: HashSet<String> = HashSet::new();
        let mut remaining_inst_bytes: usize = 64 * 1024;

        for step in 0u32.. {
            if let Some(limit) = params.max_steps
                && step >= limit
            {
                sub_err = Some(format!(
                    "隔离工作树子任务已达到自定义步数上限（{limit} 步）"
                ));
                break;
            }
            if cancel_flag.load(Ordering::SeqCst) {
                sub_err = Some("用户已取消隔离子任务".to_string());
                break;
            }
            // 接收主代理中途发来的纠偏指令
            {
                let mut drained = Vec::new();
                if let Ok(mut ch) = steer_channel.lock() {
                    while let Some(msg) = ch.queue.pop_front() {
                        if !msg.trim().is_empty() {
                            drained.push(msg);
                        }
                    }
                }
                if !drained.is_empty() {
                    sub_messages.push(ChatMessage::text(
                        ChatRole::User,
                        format!("[主代理补充指令]\n{}", drained.join("\n")),
                    ));
                    consecutive_same_failure.clear();
                    readonly_repeat_counts.clear();
                }
            }
            if self
                .maybe_compact_before_step(
                    task_id,
                    session_id,
                    Some(&sub_id),
                    &sub_messages,
                    &written,
                    &[],
                    "none",
                    wt_ctx_window,
                    wt_ctx_chars,
                    wt_tool_tokens,
                    wt_last_prompt_tokens,
                    &mut wt_compaction,
                    &mut resilient,
                )
                .await
            {
                wt_last_prompt_tokens = 0;
            }
            let wt_dedup = wt_compaction.is_some()
                || wt_last_prompt_tokens.saturating_mul(100) >= wt_ctx_window.saturating_mul(55);
            let mut active_wt_msgs = build_active_context_messages_with_options(
                &sub_messages,
                wt_compaction.as_ref(),
                wt_dedup,
            );
            steps_used = step + 1;
            self.emit_event(
                task_id,
                "subagent_progress",
                &format!("隔离工作树子任务 · 第 {steps_used} 步"),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "subagent_id": sub_id,
                    "kind": "worktree",
                    "step": steps_used,
                    "tool_calls": total_tools,
                    "active_tool": "",
                    "input_tokens": sub_in,
                    "output_tokens": sub_out,
                    "elapsed_ms": now_unix_ms().saturating_sub(sub_started_ms),
                }),
            );
            let mut wt_emergency = false;
            let resp = loop {
                let req = ChatRequest {
                    messages: active_wt_msgs.clone(),
                    tools: sub_tools.clone(),
                    max_tokens: 8192,
                    temperature: Some(0.1),
                    stream: false,
                    reasoning_effort: params.reasoning_effort,
                };
                match resilient.complete(&req, None).await {
                    Ok(r) => break Ok(r),
                    Err(ProviderError::ContextTooLong { .. }) if !wt_emergency => {
                        wt_emergency = true;
                        let compacted = self
                            .force_compact_for_recovery(
                                task_id,
                                session_id,
                                Some(&sub_id),
                                &sub_messages,
                                &written,
                                &[],
                                "none",
                                wt_ctx_chars,
                                &mut wt_compaction,
                                &mut resilient,
                            )
                            .await;
                        if compacted {
                            active_wt_msgs = build_active_context_messages_with_options(
                                &sub_messages,
                                wt_compaction.as_ref(),
                                true,
                            );
                        }
                        let shrunk = if !compacted
                            || estimate_messages_chars(&active_wt_msgs) > wt_ctx_chars
                        {
                            shrink_oversized_tool_results_for_retry(
                                &mut active_wt_msgs,
                                wt_ctx_chars / 2,
                            )
                        } else {
                            false
                        };
                        if compacted || shrunk {
                            wt_last_prompt_tokens = 0;
                            continue;
                        }
                        break Err("隔离工作树子任务上下文超限且无法继续压缩".to_string());
                    }
                    Err(e) => break Err(e.to_string()),
                }
            };
            let resp = match resp {
                Ok(r) => r,
                Err(e) => {
                    sub_err = Some(e);
                    break;
                }
            };
            if resp.usage.input_tokens > 0 {
                wt_last_prompt_tokens = resp.usage.input_tokens;
            }
            sub_in = sub_in.saturating_add(resp.usage.input_tokens);
            sub_out = sub_out.saturating_add(resp.usage.output_tokens);
            sub_cache_r = sub_cache_r.saturating_add(resp.usage.cache_read_tokens);
            sub_cache_w = sub_cache_w.saturating_add(resp.usage.cache_write_tokens);
            let calls: Vec<(String, String, Value)> = resp
                .tool_calls()
                .into_iter()
                .map(|(id, name, a)| (id.to_string(), name.to_string(), a.clone()))
                .collect();
            sub_messages.push(ChatMessage {
                role: ChatRole::Assistant,
                content: resp.content.clone(),
            });
            if calls.is_empty() {
                let should_continue = if let Ok(mut ch) = steer_channel.lock() {
                    if !ch.queue.is_empty() {
                        true
                    } else {
                        ch.accepting = false;
                        false
                    }
                } else {
                    false
                };
                if should_continue {
                    continue;
                }
                final_text = resp.text_concat();
                break;
            }
            let active_names: Vec<&str> = calls.iter().map(|(_, name, _)| name.as_str()).collect();
            let active_summary = summarize_subagent_tools(&active_names);
            self.emit_event(
                task_id,
                "subagent_progress",
                &format!("隔离工作树子任务 · 第 {steps_used} 步 · {active_summary}"),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "subagent_id": sub_id,
                    "kind": "worktree",
                    "step": steps_used,
                    "tool_calls": total_tools,
                    "active_tool": active_summary,
                    "input_tokens": sub_in,
                    "output_tokens": sub_out,
                    "elapsed_ms": now_unix_ms().saturating_sub(sub_started_ms),
                }),
            );
            let mut tool_blocks = Vec::with_capacity(calls.len());
            let known_rule_count = child_prov.loaded_instructions.len();
            for (cid, tname, targs) in calls {
                total_tools += 1;
                let sig = normalized_call_signature(&tname, &targs);
                let prev_fail = consecutive_same_failure.get(&sig).copied().unwrap_or(0);
                let is_ro = is_readonly_agent_tool(&tname);
                let prev_ro = if is_ro {
                    readonly_repeat_counts.get(&sig).copied().unwrap_or(0)
                } else {
                    0
                };
                let prev_written_len = written.len();
                let mut rec = if !sub_tools.iter().any(|t| t.name == tname) {
                    ToolExecutionRecord {
                        call_id: cid,
                        tool_name: tname.clone(),
                        arguments: targs,
                        output: format!("隔离工作树子任务禁止调用工具 `{tname}`"),
                        is_error: true,
                        sandbox_backend: Some("subagent-worktree".to_string()),
                        exit_code: None,
                    }
                } else if prev_fail >= 2 {
                    ToolExecutionRecord {
                        call_id: cid,
                        tool_name: tname.clone(),
                        arguments: targs,
                        output: format!(
                            "循环保护已拦截：工具 `{tname}` 相同参数已连续失败 {prev_fail} 次，请调整方案。"
                        ),
                        is_error: true,
                        sandbox_backend: Some("loop-guard".to_string()),
                        exit_code: None,
                    }
                } else if is_ro && prev_ro >= 2 {
                    ToolExecutionRecord {
                        call_id: cid,
                        tool_name: tname.clone(),
                        arguments: targs,
                        output: "循环保护已拦截：该只读查询已返回过结果，请推进修改或验证。"
                            .to_string(),
                        is_error: true,
                        sandbox_backend: Some("loop-guard".to_string()),
                        exit_code: None,
                    }
                } else {
                    let fut: BoxFuture<'_, ToolExecutionRecord> =
                        Box::pin(child_rt.execute_tool_recording_writes(
                            &sub_id,
                            None,
                            ExecutionMode::Execute,
                            &cid,
                            &tname,
                            &targs,
                            &child_cfg,
                            &[],
                            None,
                            Some(Arc::clone(&cancel_flag)),
                            Some(&child_provider),
                            &mut child_prov,
                            &mut written,
                        ));
                    fut.await
                };
                if rec.is_error {
                    if rec.sandbox_backend.as_deref() != Some("loop-guard") {
                        let c = consecutive_same_failure.entry(sig).or_insert(0);
                        *c = c.saturating_add(1);
                    }
                } else {
                    consecutive_same_failure.remove(&sig);
                    if is_ro {
                        let c = readonly_repeat_counts.entry(sig).or_insert(0);
                        *c = c.saturating_add(1);
                    } else if written.len() > prev_written_len || rec.tool_name == "proc_exec" {
                        readonly_repeat_counts.clear();
                        consecutive_same_failure.clear();
                    }
                    let rel_paths = extract_tool_rel_paths(&rec.tool_name, &rec.arguments);
                    if !rel_paths.is_empty() {
                        let newly_loaded = discover_new_instructions_for_paths(
                            &child_rt.workspace_canon,
                            &rel_paths,
                            &child_cfg.extra_instruction_files,
                            &mut loaded_inst_set,
                            &mut remaining_inst_bytes,
                        );
                        if !newly_loaded.is_empty() {
                            rec.output
                                .push_str(&format_dynamic_instructions_notice(&newly_loaded));
                        }
                    }
                }
                loaded_inst_set.extend(child_prov.loaded_instructions.drain(known_rule_count..));
                let atts = child_rt.take_tool_attachments(&sub_id, &rec.call_id);
                tool_blocks.push(ContentBlock::ToolResult {
                    tool_call_id: rec.call_id,
                    content: truncate_command_output(&rec.output, 3 * 1024, 3 * 1024),
                    is_error: rec.is_error,
                    attachments: atts,
                });
            }
            child_prov.loaded_instructions = loaded_inst_set.iter().cloned().collect();
            sub_messages.push(ChatMessage {
                role: ChatRole::Tool,
                content: tool_blocks,
            });
        }
        if let Ok(mut ch) = steer_channel.lock() {
            ch.accepting = false;
        }
        child_rt.shutdown().await;

        let mut staged_patches: Vec<(String, String)> = Vec::new();
        if sub_err.is_none() {
            let summary = format!(
                "[隔离工作树子任务] {}",
                params.task_desc.chars().take(48).collect::<String>()
            );
            match self
                .collect_worktree(&child_rt, &params.base_commit, task_id, &written, &summary)
                .await
            {
                Ok(patches) => {
                    for patch in patches {
                        staged_patches.push((patch.patch_id, patch.rel_path));
                    }
                }
                Err(err) => sub_err = Some(err),
            }
        }
        if let Some(err) = sub_err.as_mut()
            && !written.is_empty()
        {
            cleanup.retain = true;
            err.push_str(&format!("。未回收的工作树已保留在 {}", wt_path.display()));
        }
        // 在工作树锁保护下异步执行 git worktree remove，避免与并发 git worktree add 竞争 .git 锁
        if !cleanup.retain {
            let _wt_lock = self.subagents.worktree_git_lock.lock().await;
            let _ = tokio::process::Command::new("git")
                .current_dir(&self.workspace_canon)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
                .output()
                .await;
            let _ = fs::remove_dir_all(&wt_path);
            let _ = fs::remove_dir_all(&state_path);
            cleanup.cleaned = true;
        }

        let elapsed_ms = now_unix_ms().saturating_sub(sub_started_ms);
        let status_label = if cancel_flag.load(Ordering::SeqCst) {
            "cancelled"
        } else if sub_err.is_some() {
            "failed"
        } else {
            "completed"
        };
        let _ = self.audit.lock().await.append(
            "subagent_completed",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "worktree",
                "status": status_label,
                "steps": steps_used,
                "tool_calls": total_tools,
                "staged_patches": staged_patches.len(),
                "input_tokens": sub_in,
                "output_tokens": sub_out,
            }),
        );
        let wt_summary = sub_err
            .as_deref()
            .unwrap_or_else(|| final_text.trim())
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(160)
            .collect::<String>();
        self.emit_event(
            task_id,
            "subagent_completed",
            &format!(
                "隔离工作树子任务结束（{} 个待审补丁）",
                staged_patches.len()
            ),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "worktree",
                "status": status_label,
                "steps": steps_used,
                "tool_calls": total_tools,
                "staged_patches": staged_patches.len(),
                "input_tokens": sub_in,
                "output_tokens": sub_out,
                "elapsed_ms": elapsed_ms,
                "summary": wt_summary,
            }),
        );

        let _ = self
            .run_lifecycle_hooks(
                "subagent_stop",
                task_id,
                session_id,
                &[
                    ("${subagent_id}", sub_id.as_str()),
                    ("${kind}", "worktree"),
                    ("${status}", status_label),
                ],
                &params.cfg,
                None,
            )
            .await;

        SubagentRunOutcome {
            subagent_id: sub_id,
            parent_task_id: task_id.to_string(),
            session_id: session_id.map(str::to_string),
            kind: "worktree".to_string(),
            status: status_label.to_string(),
            steps: steps_used,
            tool_calls: total_tools,
            input_tokens: sub_in,
            output_tokens: sub_out,
            cache_read_tokens: sub_cache_r,
            cache_write_tokens: sub_cache_w,
            elapsed_ms,
            final_output: final_text.trim().to_string(),
            error: sub_err,
            staged_patches,
        }
    }

    async fn finish_worktree_error(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        sub_id: &str,
        started_ms: u64,
        err: String,
    ) -> SubagentRunOutcome {
        let elapsed_ms = now_unix_ms().saturating_sub(started_ms);
        self.emit_event(
            task_id,
            "subagent_completed",
            "隔离工作树子任务启动失败",
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "worktree",
                "status": "failed",
                "steps": 0,
                "tool_calls": 0,
                "staged_patches": 0,
                "elapsed_ms": elapsed_ms,
                "summary": err,
            }),
        );
        SubagentRunOutcome {
            subagent_id: sub_id.to_string(),
            parent_task_id: task_id.to_string(),
            session_id: session_id.map(str::to_string),
            kind: "worktree".to_string(),
            status: "failed".to_string(),
            steps: 0,
            tool_calls: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            elapsed_ms,
            final_output: String::new(),
            error: Some(err),
            staged_patches: Vec::new(),
        }
    }
}

struct WorktreeSubagentParams {
    subagent_id: String,
    base_commit: String,
    task_desc: String,
    scope: String,
    cfg: AgentRuntimeConfig,
    provider_cfg: ProviderConfig,
    model_binding: crate::roles::ModelBinding,
    selected_provider: String,
    selected_model: String,
    reasoning_effort: ReasoningEffort,
    egress_mode: DataEgressMode,
    custom_system_prompt: Option<String>,
    allowed_tools: Vec<String>,
    disallowed_tools: Vec<String>,
    max_steps: Option<u32>,
}

fn review_subagent_tool_specs() -> Vec<ToolSpec> {
    let mut sub_tools = agent_tool_specs(super::ExecutionMode::Plan);
    sub_tools.retain(|t| {
        matches!(
            t.name.as_str(),
            "fs_read"
                | "fs_search"
                | "fs_find"
                | "fs_list"
                | "git_status"
                | "git_diff"
                | "git_log"
                | "lsp_diagnostics"
                | "lsp_navigate"
                | "lsp_symbols"
                | "code_index_query"
                | "project_context"
                | "skill_read"
                | "mcp_list_resources"
                | "mcp_read_resource"
                | "mcp_list_prompts"
                | "mcp_get_prompt"
        )
    });
    sub_tools
}

fn fold_subagent_tokens(prov: &mut TaskProvenance, outcome: &SubagentRunOutcome) {
    fold_subagent_tokens_delta(prov, outcome, 0, 0, 0, 0);
}

fn fold_subagent_tokens_delta(
    prov: &mut TaskProvenance,
    outcome: &SubagentRunOutcome,
    base_in: u64,
    base_out: u64,
    base_cache_r: u64,
    base_cache_w: u64,
) {
    prov.total_input_tokens = prov
        .total_input_tokens
        .saturating_add(outcome.input_tokens.saturating_sub(base_in));
    prov.total_output_tokens = prov
        .total_output_tokens
        .saturating_add(outcome.output_tokens.saturating_sub(base_out));
    prov.total_cache_read_tokens = prov
        .total_cache_read_tokens
        .saturating_add(outcome.cache_read_tokens.saturating_sub(base_cache_r));
    prov.total_cache_write_tokens = prov
        .total_cache_write_tokens
        .saturating_add(outcome.cache_write_tokens.saturating_sub(base_cache_w));
}
