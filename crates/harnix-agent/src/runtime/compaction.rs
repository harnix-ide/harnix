//! 上下文预算估算、两阶段无损压缩、过期读折叠、IDE 现场去重与历史原文回查（`context_recall`）。

use std::collections::HashMap;

use serde_json::Value;

use super::tools_schema::extract_write_tool_paths;
use super::{CompactionState, PlanStep, truncate_command_output};
use crate::provider::{
    ChatMessage, ChatRequest, ChatRole, ContentBlock, ReasoningEffort, ResilientProvider, ToolSpec,
};

pub(super) fn estimate_text_tokens(text: &str) -> u64 {
    let mut ascii_bytes = 0u64;
    let mut non_ascii_chars = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    // 经验估算：ASCII 约 4 字节/token，中日韩等非 ASCII 字符约 1.6 token/字符。
    ascii_bytes.div_ceil(4) + (non_ascii_chars * 8).div_ceil(5)
}

/// 估算单条消息的中英文混合 Token 消耗。
pub fn estimate_message_tokens(msg: &ChatMessage) -> u64 {
    msg.content
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } | ContentBlock::Reasoning { text, .. } => {
                estimate_text_tokens(text)
            }
            ContentBlock::RedactedReasoning { data } => estimate_text_tokens(data),
            ContentBlock::ToolResult {
                content,
                attachments,
                ..
            } => estimate_text_tokens(content) + 4 + (attachments.len() as u64) * 1024,
            ContentBlock::ToolCall {
                name, arguments, ..
            } => estimate_text_tokens(name) + estimate_text_tokens(&arguments.to_string()) + 8,
            ContentBlock::ImageRef { .. } => 256,
        })
        .sum()
}

/// 估算消息列表的总 Token 消耗。
pub fn estimate_messages_tokens(msgs: &[ChatMessage]) -> u64 {
    msgs.iter().map(estimate_message_tokens).sum::<u64>() + (msgs.len() as u64) * 3
}

/// 估算工具定义 Schema 在每次模型请求中占用的固定上下文 Token 开销。
pub fn estimate_tool_specs_tokens(tools: &[ToolSpec]) -> u64 {
    tools
        .iter()
        .map(|t| {
            estimate_text_tokens(&t.name)
                + estimate_text_tokens(&t.description)
                + estimate_text_tokens(&t.input_schema.to_string())
                + 16
        })
        .sum()
}

pub(super) fn estimate_message_chars(msg: &ChatMessage) -> usize {
    msg.content
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } | ContentBlock::Reasoning { text, .. } => text.len(),
            ContentBlock::RedactedReasoning { data } => data.len(),
            ContentBlock::ToolResult { content, .. } => content.len(),
            ContentBlock::ToolCall {
                name, arguments, ..
            } => name.len() + arguments.to_string().len() + 24,
            ContentBlock::ImageRef { .. } => 64,
        })
        .sum()
}

pub(super) fn estimate_messages_chars(msgs: &[ChatMessage]) -> usize {
    msgs.iter().map(estimate_message_chars).sum()
}

pub(super) fn estimate_prunable_tool_chars(slice: &[ChatMessage]) -> usize {
    slice
        .iter()
        .filter(|m| m.role == ChatRole::Tool)
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolResult { content, .. } if content.len() > 512 => {
                Some(content.len().saturating_sub(48))
            }
            _ => None,
        })
        .sum()
}

/// 当历史消息无可压缩切片但当前请求仍超长（如单轮超大工具输出）时，按 `target_total_chars`
/// 分档临时裁剪本次请求里的超大 ToolResult（不修改持久化会话）。
pub(super) fn shrink_oversized_tool_results_for_retry(
    messages: &mut [ChatMessage],
    target_total_chars: usize,
) -> bool {
    let target = target_total_chars.max(2_048);
    let mut changed = false;
    // 分档从温和到激进逐步收缩，优先保留最后一条工具结果的头尾上下文，直至压进目标预算。
    for (threshold, head_keep, tail_keep) in [
        (4096usize, 1536usize, 1536usize),
        (1536, 512, 512),
        (512, 192, 192),
    ] {
        let mut current_total = estimate_messages_chars(messages);
        if changed && current_total <= target {
            break;
        }
        for msg in messages.iter_mut() {
            for block in &mut msg.content {
                if let ContentBlock::ToolResult { content, .. } = block
                    && content.len() > threshold
                {
                    let prev_len = content.len();
                    let truncated = truncate_command_output(content, head_keep, tail_keep);
                    if truncated.len() < prev_len {
                        current_total = current_total.saturating_sub(prev_len - truncated.len());
                        *content = truncated;
                        changed = true;
                    }
                }
            }
            if changed && current_total <= target {
                break;
            }
        }
        if current_total <= target {
            break;
        }
    }
    changed
}

/// 从后往前对齐到 `ChatRole::User` 消息边界，受限于最多 `max_turns` 轮且总字符不超过 `max_tail_chars`（至少保留最近 1 轮）。
pub fn find_safe_tail_start(
    messages: &[ChatMessage],
    max_turns: usize,
    max_tail_chars: usize,
) -> usize {
    let sys_offset = usize::from(messages.first().is_some_and(|m| m.role == ChatRole::System));
    let user_positions: Vec<usize> = messages
        .iter()
        .enumerate()
        .skip(sys_offset)
        .filter_map(|(idx, m)| (m.role == ChatRole::User).then_some(idx))
        .collect();
    let Some(&last_user) = user_positions.last() else {
        return sys_offset;
    };

    let mut chosen = last_user;
    let mut tail_chars = 0usize;
    for (turns_kept, win_idx) in (0..user_positions.len()).rev().enumerate() {
        let start = user_positions[win_idx];
        let end = if win_idx + 1 < user_positions.len() {
            user_positions[win_idx + 1]
        } else {
            messages.len()
        };
        let turn_chars = estimate_messages_chars(&messages[start..end]);
        if turns_kept > 0 && (turns_kept >= max_turns || tail_chars + turn_chars > max_tail_chars) {
            break;
        }
        chosen = start;
        tail_chars += turn_chars;
    }
    chosen
}

/// 当单轮超长 Agent 任务内部包含多组 `Assistant` 工具调用步骤时，
/// 仅在 `Assistant` 消息边界切分早期步骤，绝不拆散任何 `Assistant`/`Tool` 配对。
pub(super) fn find_safe_mid_turn_tail_start(
    messages: &[ChatMessage],
    prev_anchor: usize,
    keep_recent_assistant_steps: usize,
) -> usize {
    let assistant_positions: Vec<usize> = messages
        .iter()
        .enumerate()
        .skip(prev_anchor.saturating_add(1))
        .filter_map(|(idx, m)| (m.role == ChatRole::Assistant).then_some(idx))
        .collect();
    if assistant_positions.len() > keep_recent_assistant_steps {
        assistant_positions[assistant_positions.len() - keep_recent_assistant_steps]
    } else {
        prev_anchor
    }
}

fn is_internal_runtime_nudge(text: &str) -> bool {
    text.starts_with("<hook_context")
        || text.starts_with("[自动验证提醒]")
        || text.starts_with("[任务计划未收尾提醒]")
}

// 摘要可能漏掉限制，另外保留开头的要求和最近的补充，避免重复带入整段历史。
fn original_requests(messages: &[ChatMessage]) -> String {
    let mut first = None;
    let mut correction = None;
    let mut latest = None;
    for (index, msg) in messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == ChatRole::User)
    {
        let Some(text) = super::extract_raw_user_prompt_text(msg) else {
            continue;
        };
        if is_internal_runtime_nudge(&text) {
            continue;
        }
        first.get_or_insert(index);
        if text.starts_with("[用户运行中补充指令]") {
            correction = Some(index);
        } else {
            latest = Some(index);
        }
    }
    let mut indices: Vec<_> = [first, latest, correction].into_iter().flatten().collect();
    indices.sort_unstable();
    indices.dedup();
    if indices.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\n【早期用户要求摘录，有变更时以最新要求为准】");
    for index in indices {
        if let Some(text) = super::extract_raw_user_prompt_text(&messages[index]) {
            out.push('\n');
            out.push_str(&truncate_command_output(&text, 640, 320));
        }
    }
    out
}

/// 按独立 `CompactionState` 拼装发往模型的活跃上下文，绝不修改磁盘原始 `all_messages`。
pub fn build_active_context_messages(
    all_messages: &[ChatMessage],
    compaction: Option<&CompactionState>,
) -> Vec<ChatMessage> {
    build_active_context_messages_with_options(all_messages, compaction, true)
}

pub(super) fn build_active_context_messages_with_options(
    all_messages: &[ChatMessage],
    compaction: Option<&CompactionState>,
    dedup_superseded_reads: bool,
) -> Vec<ChatMessage> {
    let mut out = Vec::new();
    let mut start = 0usize;
    if all_messages
        .first()
        .is_some_and(|m| m.role == ChatRole::System)
    {
        out.push(all_messages[0].clone());
        start = 1;
    }

    if let Some(comp) = compaction {
        let anchor = comp.anchor_message_index.clamp(start, all_messages.len());
        if !comp.summary.trim().is_empty() && anchor > start {
            out.push(ChatMessage::text(
                ChatRole::User,
                format!(
                    "【历史对话摘要（已压缩前 {} 条消息；原始记录仍完整保存在会话中，如需核对早期原文或被折叠的工具输出可调用 context_recall）】\n{}{}",
                    anchor - start,
                    comp.summary,
                    original_requests(&all_messages[start..anchor])
                ),
            ));
            // 满足 Anthropic 等接口严格要求 User/Assistant 交替的消息序列约束
            if all_messages
                .get(anchor)
                .is_some_and(|m| m.role == ChatRole::User)
            {
                out.push(ChatMessage::text(
                    ChatRole::Assistant,
                    "已了解以上历史摘要，继续当前任务。",
                ));
            }
            start = anchor;
        }
        for (idx, msg) in all_messages.iter().enumerate().skip(start) {
            if idx < comp.pruned_before_index && msg.role == ChatRole::Tool {
                let mut cloned = msg.clone();
                for block in &mut cloned.content {
                    if let ContentBlock::ToolResult {
                        content,
                        attachments,
                        ..
                    } = block
                    {
                        if !attachments.is_empty() {
                            attachments.clear();
                        }
                        if content.len() > 512 {
                            *content = format!("[已折叠旧工具输出: {} 字节]", content.len());
                        }
                    }
                }
                out.push(cloned);
            } else {
                out.push(msg.clone());
            }
        }
    } else {
        out.extend(all_messages[start..].iter().cloned());
    }
    dedup_superseded_fs_reads(&mut out, dedup_superseded_reads);
    strip_stale_ide_live_context(&mut out);
    out
}

/// 剥离单段用户文本里由桌面端注入的完整 `<ide_live_context note="...">...</ide_live_context>` 块，
/// 仅保留用户真实发言；若用户在普通文本里提及未闭合的 `<ide_live_context>` 标签名则不误伤。
pub fn strip_ide_live_context_block(text: &str) -> String {
    const OPEN: &str = "<ide_live_context note=";
    const CLOSE: &str = "</ide_live_context>";
    let Some(mut search_from) = text.find(OPEN) else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    loop {
        if let Some(rel_end) = text[search_from..].find(CLOSE) {
            out.push_str(&text[cursor..search_from]);
            cursor = search_from + rel_end + CLOSE.len();
        } else {
            out.push_str(&text[cursor..]);
            break;
        }
        if let Some(next_rel) = text[cursor..].find(OPEN) {
            search_from = cursor + next_rel;
        } else {
            out.push_str(&text[cursor..]);
            break;
        }
    }
    out.trim().to_string()
}

/// 在活跃上下文中自动剥离较早轮次的过时 `<ide_live_context>`，
/// 仅保留最近一条含 `<ide_live_context>` 的用户消息（不受本轮中途插话或验证提醒影响），
/// 大幅节省多轮对话 Token 且不改写持久化历史。
fn strip_stale_ide_live_context(messages: &mut [ChatMessage]) {
    let keep_idx = messages.iter().rposition(|m| {
        m.role == ChatRole::User
            && m.content.iter().any(|b| {
                matches!(
                    b,
                    ContentBlock::Text { text } if text.contains("<ide_live_context note=")
                )
            })
    });
    let Some(keep_idx) = keep_idx else {
        return;
    };
    for (idx, msg) in messages.iter_mut().enumerate() {
        if idx == keep_idx || msg.role != ChatRole::User {
            continue;
        }
        for blk in &mut msg.content {
            if let ContentBlock::Text { text } = blk
                && text.contains("<ide_live_context note=")
            {
                *text = strip_ide_live_context_block(text);
            }
        }
    }
}

/// 在发给模型的活跃上下文中，折叠已被后续编辑或重读覆盖的旧 `fs_read` 大输出（不改动落盘历史）。
/// - 当 `dedup_text` 为 false（低水位保前缀缓存阶段）时，不折叠纯文本，但仍立即释放被重读覆盖的旧图片附件（Replace-on-Re-Read）。
fn dedup_superseded_fs_reads(messages: &mut [ChatMessage], dedup_text: bool) {
    #[derive(Clone)]
    struct CallMeta {
        tool: String,
        paths: Vec<String>,
        start: usize,
        end: usize,
    }
    let mut call_map: HashMap<String, CallMeta> = HashMap::new();
    let mut reads: Vec<(usize, usize, String, usize, usize)> = Vec::new();
    let mut invalidations: Vec<(usize, String, bool, usize, usize)> = Vec::new();

    for (msg_idx, msg) in messages.iter().enumerate() {
        for (blk_idx, block) in msg.content.iter().enumerate() {
            match block {
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    let paths = extract_write_tool_paths(name, arguments);
                    if !paths.is_empty() {
                        let start = arguments
                            .get("start_line")
                            .or_else(|| arguments.get("start_page"))
                            .and_then(Value::as_u64)
                            .unwrap_or(1) as usize;
                        let end = arguments
                            .get("end_line")
                            .or_else(|| arguments.get("end_page"))
                            .and_then(Value::as_u64)
                            .unwrap_or(usize::MAX as u64)
                            as usize;
                        call_map.insert(
                            id.clone(),
                            CallMeta {
                                tool: name.clone(),
                                paths,
                                start,
                                end,
                            },
                        );
                    } else if name == "fs_read"
                        && let Some(raw_path) = arguments.get("path").and_then(Value::as_str)
                    {
                        let norm = raw_path.trim().replace('\\', "/");
                        // 兼容文本行范围（start_line/end_line）与 PDF 页范围（start_page/end_page），避免分页读 PDF 互相误覆盖
                        let start = arguments
                            .get("start_line")
                            .or_else(|| arguments.get("start_page"))
                            .and_then(Value::as_u64)
                            .unwrap_or(1) as usize;
                        let end = arguments
                            .get("end_line")
                            .or_else(|| arguments.get("end_page"))
                            .and_then(Value::as_u64)
                            .unwrap_or(usize::MAX as u64)
                            as usize;
                        call_map.insert(
                            id.clone(),
                            CallMeta {
                                tool: name.clone(),
                                paths: vec![norm],
                                start,
                                end,
                            },
                        );
                    }
                }
                ContentBlock::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                    attachments,
                } => {
                    if *is_error {
                        continue;
                    }
                    let Some(meta) = call_map.get(tool_call_id) else {
                        continue;
                    };
                    match meta.tool.as_str() {
                        "fs_read" => {
                            if let Some(path) = meta.paths.first() {
                                if content.len() > 512 || !attachments.is_empty() {
                                    reads.push((
                                        msg_idx,
                                        blk_idx,
                                        path.clone(),
                                        meta.start,
                                        meta.end,
                                    ));
                                }
                                invalidations.push((
                                    msg_idx,
                                    path.clone(),
                                    false,
                                    meta.start,
                                    meta.end,
                                ));
                            }
                        }
                        "fs_edit" | "fs_write" | "fs_propose_patch" | "fs_delete"
                        | "fs_multi_edit" | "apply_patch" => {
                            for path in &meta.paths {
                                invalidations.push((msg_idx, path.clone(), true, 0, usize::MAX));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    for (r_msg, r_blk, r_path, r_start, r_end) in reads {
        let superseded = invalidations
            .iter()
            .any(|(i_msg, i_path, is_write, i_s, i_e)| {
                *i_msg > r_msg
                    && *i_path == r_path
                    && (*is_write || (*i_s <= r_start && *i_e >= r_end))
            });
        if superseded
            && let Some(ContentBlock::ToolResult {
                content,
                attachments,
                ..
            }) = messages[r_msg].content.get_mut(r_blk)
        {
            let had_images = !attachments.is_empty();
            if had_images {
                attachments.clear();
            }
            if dedup_text && (had_images || content.len() > 512) {
                *content = format!(
                    "[已由后续操作覆盖: fs_read {r_path}，原 {} 字节{}]",
                    content.len(),
                    if had_images {
                        "，已释放旧图片附件"
                    } else {
                        ""
                    }
                );
            }
        }
    }
}

/// 模型压缩失败或超时时的本地确定性摘要兜底，保留最早目标、最新用户更正、报错根因与待办，避免关键约束丢失。
pub fn build_local_fallback_summary(
    slice: &[ChatMessage],
    touched_files: &[String],
    prev_summary: Option<&str>,
    focus_hint: Option<&str>,
) -> String {
    build_local_fallback_summary_with_state(
        slice,
        touched_files,
        &[],
        None,
        prev_summary,
        focus_hint,
    )
}

pub(super) fn build_local_fallback_summary_with_state(
    slice: &[ChatMessage],
    touched_files: &[String],
    task_plan: &[PlanStep],
    verification_status: Option<&str>,
    prev_summary: Option<&str>,
    focus_hint: Option<&str>,
) -> String {
    let mut all_user_notes = Vec::new();
    let mut assistant_notes = Vec::new();
    let mut error_clues = Vec::new();

    for msg in slice {
        for block in &msg.content {
            match (msg.role, block) {
                (ChatRole::User, ContentBlock::Text { text }) => {
                    let clean = strip_ide_live_context_block(text);
                    let trimmed = clean.trim();
                    if !trimmed.is_empty() && !is_internal_runtime_nudge(trimmed) {
                        let clipped: String =
                            trimmed.replace('\n', " ").chars().take(180).collect();
                        all_user_notes.push(clipped);
                    }
                }
                (ChatRole::Assistant, ContentBlock::Text { text }) => {
                    let first_line = text.lines().next().unwrap_or("").trim();
                    if !first_line.is_empty() {
                        let clipped: String = first_line.chars().take(140).collect();
                        assistant_notes.push(clipped);
                    }
                }
                (
                    ChatRole::Tool,
                    ContentBlock::ToolResult {
                        content, is_error, ..
                    },
                ) if *is_error => {
                    let trimmed = content.trim();
                    if !trimmed.is_empty() {
                        let clipped: String =
                            trimmed.replace('\n', " ").chars().take(180).collect();
                        error_clues.push(clipped);
                    }
                }
                _ => {}
            }
        }
    }

    let mut kept_users = Vec::new();
    if let Some(first) = all_user_notes.first() {
        kept_users.push(first.clone());
    }
    for note in all_user_notes.iter().skip(1).rev().take(4).rev() {
        kept_users.push(note.clone());
    }
    let kept_assistant: Vec<String> = assistant_notes.into_iter().rev().take(5).rev().collect();
    let kept_errors: Vec<String> = error_clues.into_iter().rev().take(6).rev().collect();

    let mut out = String::new();
    if let Some(prev) = prev_summary.filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("【继承前序摘要】\n{}\n\n", prev.trim()));
    }
    if let Some(hint) = focus_hint.filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("【用户指定重点】{}\n\n", hint.trim()));
    }
    out.push_str(&format!(
        "1. 核心目标与用户中途更正：{}\n",
        if kept_users.is_empty() {
            "继续当前会话任务".to_string()
        } else {
            kept_users.join("；")
        }
    ));
    out.push_str(&format!(
        "2. 已改文件与验证状态：文件 [{}]；验证 [{}]；近期结论 [{}]\n",
        if touched_files.is_empty() {
            "无直接写盘".to_string()
        } else {
            touched_files.join(", ")
        },
        verification_status.unwrap_or("unknown"),
        if kept_assistant.is_empty() {
            "见上下文".to_string()
        } else {
            kept_assistant.join("；")
        }
    ));
    out.push_str("3. 已确认约束与决策：遵守用户最新更正、工作区沙箱与审批策略\n");
    out.push_str(&format!(
        "4. 报错根因与已排除方案：{}\n",
        if kept_errors.is_empty() {
            "暂无未解决报错".to_string()
        } else {
            kept_errors.join("；")
        }
    ));
    let pending_steps: Vec<String> = task_plan
        .iter()
        .filter(|s| s.status != "completed")
        .map(|s| format!("[{}] {}", s.status, s.title))
        .collect();
    out.push_str(&format!(
        "5. 活跃计划与下一步待办：{}",
        if pending_steps.is_empty() {
            "依据最近轮次对话继续执行与验证".to_string()
        } else {
            pending_steps.join("；")
        }
    ));
    out
}

/// 构造高保真压缩转录：优先必留全部用户更正与报错结果，再对普通过程按头尾均衡裁剪，避免后期关键修正被硬截断丢弃。
pub(super) fn build_compaction_transcript(
    slice: &[ChatMessage],
    prev_summary: Option<&str>,
    task_plan: &[PlanStep],
    verification_status: Option<&str>,
) -> String {
    const MAX_TRANSCRIPT_BYTES: usize = 44_000;
    let mut header = String::new();
    if let Some(prev) = prev_summary.filter(|s| !s.trim().is_empty()) {
        header.push_str(&format!("【前序摘要】\n{prev}\n\n"));
    }
    if !task_plan.is_empty() {
        header.push_str("【当前任务计划】\n");
        for step in task_plan {
            let note = if step.note.is_empty() {
                String::new()
            } else {
                format!("（{}）", step.note)
            };
            header.push_str(&format!("- [{}] {}{note}\n", step.status, step.title));
        }
        header.push('\n');
    }
    if let Some(vs) = verification_status.filter(|s| !s.is_empty() && *s != "none") {
        header.push_str(&format!("【当前验证状态】{vs}\n\n"));
    }

    let mut must_keep_users = Vec::new();
    let mut must_keep_errors = Vec::new();
    let mut timeline_lines = Vec::new();
    for (idx, msg) in slice.iter().enumerate() {
        let role_name = match msg.role {
            ChatRole::System => "system",
            ChatRole::User => "user",
            ChatRole::Assistant => "assistant",
            ChatRole::Tool => "tool",
        };
        for b in &msg.content {
            match b {
                ContentBlock::Text { text } => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if msg.role == ChatRole::User {
                        let clean_user = strip_ide_live_context_block(trimmed);
                        if clean_user.is_empty() {
                            continue;
                        }
                        let clipped: String = clean_user.chars().take(1_200).collect();
                        if !is_internal_runtime_nudge(&clean_user) {
                            must_keep_users.push(format!("#{idx} user: {clipped}"));
                        }
                        timeline_lines.push(format!("#{idx} user: {clipped}"));
                    } else {
                        let clipped: String = trimmed.chars().take(600).collect();
                        timeline_lines.push(format!("#{idx} {role_name}: {clipped}"));
                    }
                }
                ContentBlock::ToolCall {
                    name, arguments, ..
                } => {
                    let arg_s: String = arguments.to_string().chars().take(200).collect();
                    timeline_lines.push(format!("#{idx} {role_name}: [call {name} {arg_s}]"));
                }
                ContentBlock::ToolResult {
                    content, is_error, ..
                } => {
                    if *is_error {
                        let clipped = truncate_command_output(content, 480, 320);
                        must_keep_errors.push(format!("#{idx} tool_err: {clipped}"));
                        timeline_lines.push(format!("#{idx} tool: [result err=true {clipped}]"));
                    } else {
                        let clipped: String = content.chars().take(280).collect();
                        timeline_lines.push(format!("#{idx} tool: [result err=false {clipped}]"));
                    }
                }
                ContentBlock::Reasoning { .. }
                | ContentBlock::RedactedReasoning { .. }
                | ContentBlock::ImageRef { .. } => {}
            }
        }
    }

    let mut out = header;
    if !must_keep_users.is_empty() {
        out.push_str("【全部用户指令与中途更正（按时间序）】\n");
        let mut user_budget = 10_000usize;
        for line in &must_keep_users {
            if line.len() > user_budget {
                break;
            }
            user_budget = user_budget.saturating_sub(line.len() + 1);
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    if !must_keep_errors.is_empty() {
        out.push_str("【关键工具报错摘录】\n");
        let mut err_budget = 8_000usize;
        for line in must_keep_errors.iter().rev() {
            if line.len() > err_budget {
                break;
            }
            err_budget = err_budget.saturating_sub(line.len() + 1);
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }

    let rem = MAX_TRANSCRIPT_BYTES.saturating_sub(out.len());
    out.push_str("【对话过程片段】\n");
    let full_timeline = timeline_lines.join("\n");
    if full_timeline.len() <= rem {
        out.push_str(&full_timeline);
    } else if rem > 256 {
        let head_b = rem / 2;
        let tail_b = rem - head_b - 48;
        let h_end = full_timeline.floor_char_boundary(head_b);
        let t_start = full_timeline.ceil_char_boundary(full_timeline.len().saturating_sub(tail_b));
        out.push_str(&full_timeline[..h_end]);
        out.push_str("\n...[中间过程已省略]...\n");
        out.push_str(&full_timeline[t_start..]);
    }
    out
}

pub(super) async fn summarize_slice_or_fallback(
    resilient: &mut ResilientProvider,
    slice: &[ChatMessage],
    touched_files: &[String],
    task_plan: &[PlanStep],
    verification_status: Option<&str>,
    prev_summary: Option<&str>,
    focus_hint: Option<&str>,
) -> (String, &'static str) {
    let transcript =
        build_compaction_transcript(slice, prev_summary, task_plan, verification_status);

    let hint_note = focus_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|h| format!("\n重点保留要求：{h}"))
        .unwrap_or_default();

    let prompt = format!(
        "请把以下早期编程对话压缩为高保真结构化中文交接摘要，严格按这 8 项输出（保留精确文件路径、符号名、行号、报错原文、命令退出码、用户中途更正和明确禁止项，绝不臆造）：\n\
        1. 核心目标与用户中途更正\n\
        2. 关键技术发现与代码位置\n\
        3. 已改文件、补丁与验证状态\n\
        4. 已确认约束与设计决策\n\
        5. 报错根因与已排除方案\n\
        6. 活跃任务计划与未完成待办\n\
        7. 当前工作区与工具状态\n\
        8. 下一步最直接动作{hint_note}\n\n\
        已触及文件：{}\n\n对话转录：\n{transcript}",
        if touched_files.is_empty() {
            "暂无".to_string()
        } else {
            touched_files.join(", ")
        }
    );

    let req = ChatRequest {
        messages: vec![
            ChatMessage::text(
                ChatRole::System,
                "你是精准的代码会话交接压缩助手，只输出精炼结构化事实，不能遗漏用户的最新更正或报错根因。",
            ),
            ChatMessage::text(ChatRole::User, prompt),
        ],
        tools: Vec::new(),
        max_tokens: 1536,
        temperature: Some(0.0),
        stream: false,
        reasoning_effort: ReasoningEffort::Auto,
    };

    if let Ok(Ok(resp)) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        resilient.complete(&req, None),
    )
    .await
    {
        let txt = resp.text_concat().trim().to_string();
        if !txt.is_empty() {
            return (txt, "llm");
        }
    }

    (
        build_local_fallback_summary_with_state(
            slice,
            touched_files,
            task_plan,
            verification_status,
            prev_summary,
            focus_hint,
        ),
        "local_fallback",
    )
}

/// 从未压缩的完整会话消息中按关键词、工具名或下标回查原文，供 `context_recall` 工具使用。
pub(super) fn recall_compacted_history(all_messages: &[ChatMessage], args: &Value) -> String {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let tool_filter = args
        .get("tool_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let msg_index = args
        .get("message_index")
        .and_then(Value::as_u64)
        .map(|v| v as usize);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, 12) as usize;

    let mut call_names: HashMap<String, String> = HashMap::new();
    for msg in all_messages {
        for blk in &msg.content {
            if let ContentBlock::ToolCall { id, name, .. } = blk {
                call_names.insert(id.clone(), name.clone());
            }
        }
    }

    if let Some(idx) = msg_index {
        let start = idx.saturating_sub(1);
        let end = (idx + 2).min(all_messages.len());
        if start >= all_messages.len() {
            return format!(
                "消息下标 {idx} 超出范围（当前会话共有 {} 条消息）。",
                all_messages.len()
            );
        }
        let mut out = format!(
            "会话原文回查（下标 {start}..{end} / 共 {} 条）：\n",
            all_messages.len()
        );
        for (i, msg) in all_messages.iter().enumerate().take(end).skip(start) {
            out.push_str(&format_recall_message(i, msg, &call_names, 2_000, None));
            out.push('\n');
        }
        return truncate_command_output(&out, 4_096, 4_096);
    }

    if query.is_empty() && tool_filter.is_none() {
        return format!(
            "请提供 query、tool_name 或 message_index（当前会话完整历史共 {} 条消息）。",
            all_messages.len()
        );
    }

    let mut hits = Vec::new();
    for (idx, msg) in all_messages.iter().enumerate().rev() {
        if msg.role == ChatRole::System {
            continue;
        }
        if let Some(tf) = tool_filter {
            let matches_tool = msg.content.iter().any(|b| match b {
                ContentBlock::ToolCall { name, .. } => name.eq_ignore_ascii_case(tf),
                ContentBlock::ToolResult { tool_call_id, .. } => call_names
                    .get(tool_call_id)
                    .is_some_and(|n| n.eq_ignore_ascii_case(tf)),
                _ => false,
            });
            if !matches_tool {
                continue;
            }
        }
        if !query.is_empty() && !message_contains_query_full(msg, &call_names, &query) {
            continue;
        }
        let rendered = format_recall_message(
            idx,
            msg,
            &call_names,
            1_400,
            (!query.is_empty()).then_some(query.as_str()),
        );
        hits.push(rendered);
        if hits.len() >= limit {
            break;
        }
    }
    if hits.is_empty() {
        return format!(
            "在完整历史（共 {} 条消息）中未找到匹配记录。",
            all_messages.len()
        );
    }
    hits.reverse();
    let out = format!(
        "从完整历史（共 {} 条消息）回查到 {} 条原文：\n\n{}",
        all_messages.len(),
        hits.len(),
        hits.join("\n---\n")
    );
    truncate_command_output(&out, 4_096, 4_096)
}

fn message_contains_query_full(
    msg: &ChatMessage,
    call_names: &HashMap<String, String>,
    query_lower: &str,
) -> bool {
    for blk in &msg.content {
        match blk {
            ContentBlock::Text { text } => {
                if text.to_lowercase().contains(query_lower) {
                    return true;
                }
            }
            ContentBlock::ToolCall {
                name, arguments, ..
            } => {
                if name.to_lowercase().contains(query_lower)
                    || arguments.to_string().to_lowercase().contains(query_lower)
                {
                    return true;
                }
            }
            ContentBlock::ToolResult {
                tool_call_id,
                content,
                ..
            } => {
                if call_names
                    .get(tool_call_id)
                    .is_some_and(|n| n.to_lowercase().contains(query_lower))
                    || content.to_lowercase().contains(query_lower)
                {
                    return true;
                }
            }
            ContentBlock::Reasoning { .. }
            | ContentBlock::RedactedReasoning { .. }
            | ContentBlock::ImageRef { .. } => {}
        }
    }
    false
}

fn excerpt_around_query(text: &str, max_chars: usize, query_lower: Option<&str>) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars && text.len() <= max_chars.saturating_mul(3) {
        return text.to_string();
    }
    if let Some(q) = query_lower.filter(|q| !q.is_empty()) {
        let lower = text.to_lowercase();
        if let Some(low_pos) = lower.find(q) {
            let char_idx = lower[..low_pos].chars().count().min(total_chars);
            let half = (max_chars / 2).max(128);
            let start_c = char_idx.saturating_sub(half);
            let end_c = (char_idx + q.chars().count() + half).min(total_chars);
            let start_b = text
                .char_indices()
                .nth(start_c)
                .map(|(i, _)| i)
                .unwrap_or(0);
            let end_b = text
                .char_indices()
                .nth(end_c)
                .map(|(i, _)| i)
                .unwrap_or(text.len());
            let mut snippet = String::new();
            if start_b > 0 {
                snippet.push_str("...[前文省略]...\n");
            }
            snippet.push_str(&text[start_b..end_b]);
            if end_b < text.len() {
                snippet.push_str("\n...[后文省略]...");
            }
            return truncate_command_output(&snippet, max_chars * 2, max_chars * 2);
        }
    }
    truncate_command_output(text, max_chars / 2, max_chars / 2)
}

fn format_recall_message(
    idx: usize,
    msg: &ChatMessage,
    call_names: &HashMap<String, String>,
    max_block_chars: usize,
    query_lower: Option<&str>,
) -> String {
    let role = match msg.role {
        ChatRole::System => "system",
        ChatRole::User => "user",
        ChatRole::Assistant => "assistant",
        ChatRole::Tool => "tool",
    };
    let mut parts = Vec::new();
    for blk in &msg.content {
        match blk {
            ContentBlock::Text { text } => {
                parts.push(excerpt_around_query(text, max_block_chars, query_lower));
            }
            ContentBlock::ToolCall {
                name, arguments, ..
            } => {
                let s = arguments.to_string();
                parts.push(format!(
                    "[call {name}] {}",
                    excerpt_around_query(&s, max_block_chars, query_lower)
                ));
            }
            ContentBlock::ToolResult {
                tool_call_id,
                content,
                is_error,
                ..
            } => {
                let tname = call_names
                    .get(tool_call_id)
                    .map(String::as_str)
                    .unwrap_or("tool");
                parts.push(format!(
                    "[result {tname} err={is_error}] {}",
                    excerpt_around_query(content, max_block_chars, query_lower)
                ));
            }
            ContentBlock::Reasoning { .. }
            | ContentBlock::RedactedReasoning { .. }
            | ContentBlock::ImageRef { .. } => {}
        }
    }
    format!("#{idx} ({role}): {}", parts.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_summary_and_transcript_exclude_internal_nudges_from_user_goals() {
        let msgs = vec![
            ChatMessage::text(ChatRole::User, "把登录接口改成返回 JSON".to_string()),
            ChatMessage::text(
                ChatRole::User,
                "[任务计划未收尾提醒] 还有 1 项未完成".to_string(),
            ),
            ChatMessage::text(
                ChatRole::User,
                "[自动验证提醒] 请运行测试验证改动".to_string(),
            ),
            ChatMessage::text(
                ChatRole::User,
                "<hook_context event=\"pre_compact\">internal</hook_context>".to_string(),
            ),
        ];
        let summary = build_local_fallback_summary_with_state(&msgs, &[], &[], None, None, None);
        assert!(summary.contains("把登录接口改成返回 JSON"));
        assert!(!summary.contains("[任务计划未收尾提醒]"));
        assert!(!summary.contains("[自动验证提醒]"));
        assert!(!summary.contains("<hook_context"));

        let transcript = build_compaction_transcript(&msgs, None, &[], None);
        let user_sec_end = transcript
            .find("【对话过程片段】")
            .expect("transcript should contain timeline section");
        let user_sec = &transcript[..user_sec_end];
        assert!(user_sec.contains("把登录接口改成返回 JSON"));
        assert!(!user_sec.contains("[任务计划未收尾提醒]"));
        assert!(!user_sec.contains("[自动验证提醒]"));
    }
}
