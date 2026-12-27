use super::*;
use harnix_protocol::{AgentSessionTurnResp, AgentStreamEvent};

#[derive(Default)]
pub(super) struct Turn {
    // 订阅流可能先于启动回执到达。只接收回执里指定的任务。
    pub early: Vec<AgentStreamEvent>,
    pub stop_requested: bool,
    prompt: Option<String>,
    interrupted: Option<String>,
    can_resume: bool,
}

impl Turn {
    pub(super) fn submitted(prompt: &str) -> Self {
        Self {
            prompt: Some(prompt.to_owned()),
            ..Self::default()
        }
    }

    pub(super) fn tool_started(&mut self) {
        self.prompt = None;
    }

    pub(super) fn finish(&mut self, kind: &str, detail: &str) {
        self.stop_requested = false;
        self.early.clear();
        let message = match kind {
            "task_completed" => {
                *self = Self::default();
                return;
            }
            "unknown" => {
                self.prompt = None;
                "连接中断，任务结果未知。请先核对会话和文件改动。"
            }
            "interrupted" => {
                self.prompt = None;
                self.can_resume = true;
                if detail.is_empty() {
                    "上次任务意外中断，不会自动重跑命令。"
                } else {
                    detail
                }
            }
            "task_paused" => {
                self.prompt = None;
                self.can_resume = true;
                "任务已安全暂停，已完成的工具结果已保存。"
            }
            "task_cancelled" => {
                self.can_resume = self.prompt.is_none();
                "任务已停止。"
            }
            _ if detail.contains("401") || detail.contains("403") => {
                "模型拒绝了请求，请检查 API Key 和模型权限。"
            }
            _ if detail.contains("429") => "模型服务限制了请求，请检查额度或稍后重试。",
            _ if detail.contains("DATA_EGRESS_BLOCKED") => {
                "出境策略禁止访问此模型，请检查地址和出境设置。"
            }
            _ if detail.contains("超时")
                || detail.contains("连接")
                || detail.contains("Retryable")
                || detail.contains("可重试") =>
            {
                "无法连接模型服务，请检查网络、代理和服务地址。"
            }
            _ => "任务未完成，请检查模型配置和会话状态。",
        };
        let mut notice = message.to_owned();
        if self.prompt.is_none() && kind != "unknown" {
            notice.push_str("请先核对工具执行结果，再输入下一条指令。");
        }
        self.interrupted = Some(notice);
    }
}

impl DesktopState {
    pub(super) fn turn_started(&mut self, generation: u64, resp: AgentSessionTurnResp) {
        if self.session_generation != generation
            || !self.agent_running
            || !self.agent_active_task_id.is_empty()
        {
            return;
        }
        if !resp.ok || resp.task_id.is_empty() {
            self.agent_running = false;
            self.turn.finish(&resp.status, &resp.message);
            self.status_notice = self.turn.interrupted.clone().unwrap_or_default();
            return;
        }
        self.agent_active_session_id = resp.session_id;
        self.agent_active_task_id = resp.task_id;
        for event in std::mem::take(&mut self.turn.early) {
            if event.task_id == self.agent_active_task_id && self.agent_running {
                self.handle_client_event(ClientEvent::AgentStream(event));
            }
        }
        if self.turn.stop_requested && self.agent_running {
            self.trigger_agent_cancel();
        }
    }

    fn edit_failed_prompt(&mut self, tx: &mut Tx) {
        if self.agent_running || !self.agent_prompt_input.text.is_empty() {
            return;
        }
        if let Some(prompt) = self.turn.prompt.take() {
            self.agent_prompt_input = TextEdit::new(&prompt);
            self.turn.interrupted = None;
            self.turn.can_resume = false;
            tx.focus("agent-prompt-input", false);
        }
    }

    fn draft_resume_task(&mut self, tx: &mut Tx) {
        if self.agent_running || !self.agent_prompt_input.text.is_empty() {
            return;
        }
        let pending: Vec<String> = self
            .agent_plan
            .iter()
            .filter(|st| matches!(st.status.as_str(), "pending" | "in_progress"))
            .map(|st| st.title.clone())
            .collect();
        let draft = if pending.is_empty() {
            "请核对当前工作区文件和已完成步骤，继续完成剩余任务并运行相关检查。".to_string()
        } else {
            format!(
                "请基于已有工具结果继续未完成的计划步骤，不要重复执行已完成操作：\n{}",
                pending
                    .iter()
                    .enumerate()
                    .map(|(i, t)| format!("{}. {t}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        self.agent_prompt_input = TextEdit::new(&draft);
        self.turn.interrupted = None;
        self.turn.can_resume = false;
        self.status_notice = self
            .tr(
                "已填入继续草稿，请确认后手动发送",
                "Resume draft prepared. Review before sending.",
            )
            .into();
        tx.focus("agent-prompt-input", false);
    }
}

pub(super) fn notice(s: &DesktopState, p: &Palette) -> Option<El> {
    let reason = s.turn.interrupted.as_ref()?;
    let mut panel = col()
        .key("turn-interrupted")
        .w_full()
        .px(12.)
        .py(10.)
        .gap(8.)
        .radius(12.)
        .fill(p.advisor.alpha(0.10))
        .border(1., p.advisor.alpha(0.32))
        .child(
            text(reason.clone())
                .font(ui_text(12., 400., 18.))
                .wrap_anywhere()
                .color(p.advisor),
        );
    if s.turn.prompt.is_some() {
        let occupied = !s.agent_prompt_input.text.is_empty();
        let label = if occupied {
            s.tr("请先处理当前草稿", "Finish the current draft first")
        } else {
            s.tr("编辑后重试", "Edit and retry")
        };
        panel = panel.child(
            row().child(
                el().key("turn-edit-retry")
                    .px(10.)
                    .py(5.)
                    .radius(999.)
                    .fill(p.accent_soft)
                    .disabled(occupied)
                    .on_press(DesktopState::edit_failed_prompt)
                    .child(small(label, if occupied { p.fg_muted } else { p.accent })),
            ),
        );
    } else if s.turn.can_resume {
        let occupied = !s.agent_prompt_input.text.is_empty();
        let label = if occupied {
            s.tr("请先处理当前草稿", "Finish the current draft first")
        } else {
            s.tr("继续未完成任务", "Resume task")
        };
        panel = panel.child(
            row().child(
                el().key("turn-resume-btn")
                    .px(10.)
                    .py(5.)
                    .radius(999.)
                    .fill(p.accent_soft)
                    .disabled(occupied)
                    .on_press(DesktopState::draft_resume_task)
                    .child(small(label, if occupied { p.fg_muted } else { p.accent })),
            ),
        );
    }
    Some(panel)
}

impl AgentToolCard {
    pub(super) fn from_record(record: &serde_json::Value, fallback: &str, raw: &str) -> Self {
        let output = record["output"].as_str().unwrap_or(raw);
        let Some(tool) = record["tool_name"].as_str() else {
            return Self {
                title: fallback.into(),
                detail: output.into(),
                expanded: false,
            };
        };
        let args = &record["arguments"];
        let label = if tool == "proc_exec" || tool == "proc_start" {
            let program = args["program"].as_str().unwrap_or_default();
            std::iter::once(program)
                .chain(
                    args["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|a| a.as_str()),
                )
                .map(|v| {
                    if v.is_empty() || v.chars().any(char::is_whitespace) {
                        format!("{v:?}")
                    } else {
                        v.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        } else if tool == "proc_poll" {
            "轮询后台命令".to_owned()
        } else if tool == "proc_stop" {
            "停止后台命令".to_owned()
        } else if tool == "fs_multi_edit" {
            let count = args["files"].as_array().map_or(0, Vec::len);
            format!("fs_multi_edit ({count} files)")
        } else if tool == "subagent_explore" {
            let q = args["query"].as_str().unwrap_or_default().trim();
            format!("subagent_explore {q}").trim_end().to_owned()
        } else if tool == "subagent_review" {
            "独立代码审查".to_owned()
        } else if tool == "subagent_worktree" {
            "隔离分支子任务".to_owned()
        } else if tool == "subagent_send" {
            let sid = args["subagent_id"].as_str().unwrap_or_default().trim();
            format!("子代理纠偏/续跑 {sid}").trim_end().to_owned()
        } else if tool == "subagent_wait" {
            "等待后台子代理".to_owned()
        } else if tool == "subagent_status" {
            "查询子代理状态".to_owned()
        } else if tool == "proc_wait" {
            let id = args.get("bg_id").and_then(|v| v.as_str()).unwrap_or("");
            if id.is_empty() {
                "等待后台命令".to_string()
            } else {
                format!("等待后台命令 {id}")
            }
        } else if tool == "proc_input" {
            let id = args.get("bg_id").and_then(|v| v.as_str()).unwrap_or("");
            if id.is_empty() {
                "向后台命令发送输入".to_string()
            } else {
                format!("向 {id} 发送输入")
            }
        } else if tool == "skill_read" {
            let name = args["name"].as_str().unwrap_or_default().trim();
            format!("加载技能 {name}").trim_end().to_owned()
        } else if tool == "context_recall" {
            let q = args["query"].as_str().unwrap_or_default().trim();
            format!("回查历史原文 {q}").trim_end().to_owned()
        } else if tool == "mcp_list_resources" {
            "查看扩展资源".to_owned()
        } else if tool == "mcp_read_resource" {
            let uri = args["uri"].as_str().unwrap_or_default();
            format!("读取扩展资源 {uri}").trim_end().to_owned()
        } else if tool == "mcp_list_prompts" {
            "查看扩展模板".to_owned()
        } else if tool == "mcp_get_prompt" {
            let name = args["name"].as_str().unwrap_or_default();
            format!("获取扩展模板 {name}").trim_end().to_owned()
        } else if tool == "code_index_query" {
            let mode = args["mode"].as_str().unwrap_or("symbols");
            let q = args["query"].as_str().unwrap_or_default().trim();
            if q.is_empty() {
                format!("代码符号索引 ({mode})")
            } else {
                format!("代码符号索引 ({mode}): {q}")
            }
        } else if tool == "ask_user" {
            let q = args["question"].as_str().unwrap_or_default().trim();
            format!("ask_user {q}").trim_end().to_owned()
        } else if tool == "lsp_rename" {
            let path = args["path"].as_str().unwrap_or_default();
            let new_name = args["new_name"].as_str().unwrap_or_default();
            format!("lsp_rename {path} -> {new_name}")
                .trim_end()
                .to_owned()
        } else if tool == "lsp_code_actions" {
            let path = args["path"].as_str().unwrap_or_default();
            format!("lsp_code_actions {path}").trim_end().to_owned()
        } else if tool == "web_fetch" {
            let url = args["url"].as_str().unwrap_or_default();
            format!("读取网页 {url}").trim_end().to_owned()
        } else if tool == "web_search" {
            let q = args["query"].as_str().unwrap_or_default();
            format!("搜索网络 {q}").trim_end().to_owned()
        } else if tool == "git_prepare_commit" {
            "生成提交草案".to_owned()
        } else {
            let path = args["path"].as_str().unwrap_or_default();
            let action = if tool == "lsp_navigate" {
                args["kind"].as_str().unwrap_or(tool)
            } else {
                tool
            };
            format!("{action} {path}").trim_end().to_owned()
        };
        let is_awaiting_grant = output.contains("命令暂停等待授权");
        let status = if is_awaiting_grant {
            "等待允许".into()
        } else if let Some(code) = record["exit_code"].as_i64() {
            format!("exit {code}")
        } else if record["is_error"].as_bool() == Some(true) {
            if output == "用户已取消，未执行此工具。" {
                "未执行"
            } else {
                "失败"
            }
            .into()
        } else if matches!(
            tool,
            "fs_edit" | "fs_multi_edit" | "fs_write" | "fs_propose_patch" | "fs_delete"
        ) && output.contains("尚未写入磁盘")
        {
            "待审批".into()
        } else {
            "完成".into()
        };
        let short = if label.chars().count() > 54 {
            format!("{}…", label.chars().take(53).collect::<String>())
        } else {
            label.clone()
        };
        let backend = record["sandbox_backend"].as_str().unwrap_or_default();
        let params = match tool {
            "lsp_navigate" => format!("{label}:{}:{}", args["line"], args["column"]),
            "fs_read" => match (args["start_line"].as_u64(), args["end_line"].as_u64()) {
                (Some(a), Some(b)) => format!("{label} · {a}–{b}"),
                _ => label,
            },
            _ => label,
        };
        let clean_output = if is_awaiting_grant {
            "该命令需要你的允许后才能运行，可在下方点击「允许运行」或「拒绝」。".to_string()
        } else if output.len() > 16_384 {
            let first = output.floor_char_boundary(8192);
            let last = output.ceil_char_boundary(output.len() - 8192);
            format!(
                "{}\n… 中间已省略 {} 字节 …\n{}",
                &output[..first],
                last - first,
                &output[last..]
            )
        } else {
            output.to_string()
        };
        Self {
            title: format!("{short} · {status}"),
            detail: format!("{params}\n{backend} {status}\n\n{clean_output}"),
            expanded: false,
        }
    }

    pub(super) fn preview(&self) -> String {
        if self.detail.len() <= 8192 {
            return self.detail.clone();
        }
        let first = self.detail.floor_char_boundary(4096);
        let last = self.detail.ceil_char_boundary(self.detail.len() - 4096);
        format!(
            "{}\n… 中间已省略 {} 字节 …\n{}",
            &self.detail[..first],
            last - first,
            &self.detail[last..]
        )
    }

    pub(super) fn kind(&self) -> ToolCardKind {
        let head = self.title.split(" · ").next().unwrap_or(&self.title).trim();
        let first_word = head.split_whitespace().next().unwrap_or("");
        if head.starts_with("subagent_")
            || head.starts_with("独立代码审查")
            || head.starts_with("隔离分支子任务")
        {
            ToolCardKind::Subagent
        } else if matches!(
            first_word,
            "fs_read"
                | "fs_find"
                | "fs_search"
                | "fs_list"
                | "project_context"
                | "memory_read"
                | "lsp_navigate"
                | "lsp_symbols"
                | "lsp_diagnostics"
                | "lsp_hover"
                | "lsp_code_actions"
                | "definition"
                | "references"
                | "implementation"
                | "incoming_calls"
                | "outgoing_calls"
                | "git_status"
                | "git_diff"
                | "git_log"
        ) || head.starts_with("代码符号索引")
        {
            ToolCardKind::ReadOnly
        } else if matches!(
            first_word,
            "fs_edit"
                | "fs_multi_edit"
                | "fs_write"
                | "fs_propose_patch"
                | "fs_delete"
                | "lsp_rename"
        ) {
            ToolCardKind::Edit
        } else if matches!(
            first_word,
            "web_fetch" | "web_search" | "mcp_list_resources" | "mcp_read_resource"
        ) || head.starts_with("读取网页")
            || head.starts_with("搜索网络")
            || head.starts_with("查看扩展")
            || head.starts_with("读取扩展")
            || head.starts_with("获取扩展")
        {
            ToolCardKind::External
        } else if matches!(first_word, "proc_start" | "proc_poll" | "proc_stop")
            || self.title.contains(" · exit ")
            || self.title.ends_with(" · 等待允许")
        {
            ToolCardKind::Command
        } else {
            ToolCardKind::Other
        }
    }

    pub(super) fn status_kind(&self) -> ToolStatusKind {
        let tail = self.title.rsplit(" · ").next().unwrap_or("").trim();
        if let Some(code_str) = tail.strip_prefix("exit ") {
            if code_str.trim() == "0" {
                ToolStatusKind::Ok
            } else {
                ToolStatusKind::Error
            }
        } else if tail == "失败" || tail.eq_ignore_ascii_case("failed") {
            ToolStatusKind::Error
        } else if tail == "待审批" || tail == "等待允许" || tail.eq_ignore_ascii_case("pending")
        {
            ToolStatusKind::Pending
        } else if tail == "未执行" || tail.eq_ignore_ascii_case("cancelled") {
            ToolStatusKind::Cancelled
        } else {
            ToolStatusKind::Ok
        }
    }

    pub(super) fn subagent_role_badge<'a>(&self, s: &'a DesktopState) -> Option<&'a str> {
        let head = self.title.split(" · ").next().unwrap_or(&self.title).trim();
        if head.starts_with("subagent_explore") {
            Some(s.tr("探索", "Explore"))
        } else if head.starts_with("subagent_review") || head.starts_with("独立代码审查") {
            Some(s.tr("审查", "Review"))
        } else if head.starts_with("subagent_worktree") || head.starts_with("隔离分支子任务")
        {
            Some(s.tr("隔离分支", "Worktree"))
        } else {
            None
        }
    }

    pub(super) fn target_path(&self) -> Option<String> {
        let first_line = self.detail.lines().next().unwrap_or("").trim();
        let source = if first_line.is_empty() {
            self.title.split(" · ").next().unwrap_or("").trim()
        } else {
            first_line
        };
        let mut parts = source.split_whitespace();
        let tool = parts.next()?;
        if matches!(
            tool,
            "fs_read"
                | "fs_edit"
                | "fs_write"
                | "fs_propose_patch"
                | "fs_delete"
                | "lsp_symbols"
                | "lsp_diagnostics"
                | "lsp_code_actions"
                | "lsp_rename"
        ) {
            let raw = parts.next()?.trim_end_matches("…");
            let clean = raw.split(':').next().unwrap_or(raw).trim();
            if !clean.is_empty() && !clean.starts_with('(') {
                return Some(clean.to_string());
            }
        }
        None
    }

    pub(super) fn command_line(&self) -> Option<String> {
        if self.kind() != ToolCardKind::Command {
            return None;
        }
        let first_line = self.detail.lines().next().unwrap_or("").trim();
        let raw = if first_line.is_empty() {
            self.title.split(" · ").next().unwrap_or("").trim()
        } else {
            first_line
        };
        let cmd = raw.strip_prefix("proc_start ").unwrap_or(raw).trim();
        if cmd.is_empty() || cmd.starts_with("proc_poll ") || cmd.starts_with("proc_stop ") {
            None
        } else {
            Some(cmd.to_string())
        }
    }

    pub(super) fn output_body(&self) -> &str {
        if let Some((_, body)) = self.detail.split_once("\n\n") {
            body
        } else {
            self.detail.as_str()
        }
    }

    pub(super) fn tail_lines(&self, max_lines: usize) -> String {
        let lines: Vec<&str> = self
            .output_body()
            .lines()
            .rev()
            .skip_while(|l| l.trim().is_empty())
            .take(max_lines)
            .collect();
        let mut ordered = lines;
        ordered.reverse();
        ordered.join("\n")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolCardKind {
    ReadOnly,
    Edit,
    Command,
    Subagent,
    External,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolStatusKind {
    Ok,
    Pending,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ActivityItem {
    ExploreGroup(Vec<usize>),
    PollGroup { label: String, indices: Vec<usize> },
    Single(usize),
}

fn poll_group_label(card: &AgentToolCard) -> Option<String> {
    if card.status_kind() != ToolStatusKind::Ok {
        return None;
    }
    let head = card.title.split(" · ").next()?.trim();
    if head.starts_with("proc_poll") || head.starts_with("轮询后台命令") {
        Some("轮询后台命令".to_string())
    } else {
        None
    }
}

pub(super) fn group_tool_cards(cards: &[AgentToolCard]) -> Vec<ActivityItem> {
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < cards.len() {
        if let Some(poll_label) = poll_group_label(&cards[idx]) {
            let start = idx;
            let mut indices = vec![idx];
            idx += 1;
            while idx < cards.len() && poll_group_label(&cards[idx]).as_deref() == Some(&poll_label)
            {
                indices.push(idx);
                idx += 1;
            }
            if indices.len() >= 2 {
                out.push(ActivityItem::PollGroup {
                    label: poll_label,
                    indices,
                });
            } else {
                out.push(ActivityItem::Single(start));
            }
        } else if cards[idx].kind() == ToolCardKind::ReadOnly
            && cards[idx].status_kind() == ToolStatusKind::Ok
        {
            let start = idx;
            let mut indices = vec![idx];
            idx += 1;
            while idx < cards.len()
                && cards[idx].kind() == ToolCardKind::ReadOnly
                && cards[idx].status_kind() == ToolStatusKind::Ok
            {
                indices.push(idx);
                idx += 1;
            }
            if indices.len() >= 2 {
                out.push(ActivityItem::ExploreGroup(indices));
            } else {
                out.push(ActivityItem::Single(start));
            }
        } else {
            out.push(ActivityItem::Single(idx));
            idx += 1;
        }
    }
    out
}

fn tool_kind_icon(kind: ToolCardKind) -> &'static rune::Icon {
    match kind {
        ToolCardKind::ReadOnly => &icons::SEARCH,
        ToolCardKind::Edit => &icons::DIFF,
        ToolCardKind::Command => &icons::TERMINAL,
        ToolCardKind::Subagent => &icons::BRANCH,
        ToolCardKind::External => &icons::GLOBE,
        ToolCardKind::Other => &icons::CUBE,
    }
}

fn tool_status_color(status: ToolStatusKind, p: &Palette) -> Color {
    match status {
        ToolStatusKind::Ok => p.fg_secondary,
        ToolStatusKind::Pending => p.advisor,
        ToolStatusKind::Error => p.danger,
        ToolStatusKind::Cancelled => p.fg_muted,
    }
}

fn activity_summary_from_cards(
    s: &DesktopState,
    cards: &[AgentToolCard],
    has_reasoning: bool,
) -> String {
    let mut read_cnt = 0usize;
    let mut edit_cnt = 0usize;
    let mut cmd_cnt = 0usize;
    let mut sub_cnt = 0usize;
    let mut other_cnt = 0usize;
    let mut err_cnt = 0usize;
    let mut pending_cnt = 0usize;
    for tc in cards {
        match tc.kind() {
            ToolCardKind::ReadOnly => read_cnt += 1,
            ToolCardKind::Edit => edit_cnt += 1,
            ToolCardKind::Command => cmd_cnt += 1,
            ToolCardKind::Subagent => sub_cnt += 1,
            ToolCardKind::External | ToolCardKind::Other => other_cnt += 1,
        }
        match tc.status_kind() {
            ToolStatusKind::Error => err_cnt += 1,
            ToolStatusKind::Pending => pending_cnt += 1,
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if read_cnt > 0 {
        parts.push(if s.locale == Locale::ZhCn {
            format!("已探索 {read_cnt} 项")
        } else {
            format!("Explored {read_cnt}")
        });
    }
    if sub_cnt > 0 {
        parts.push(if s.locale == Locale::ZhCn {
            format!("{sub_cnt} 个子任务")
        } else {
            format!("{sub_cnt} subagent")
        });
    }
    if edit_cnt > 0 {
        parts.push(if s.locale == Locale::ZhCn {
            format!("修改 {edit_cnt} 处")
        } else {
            format!("Edited {edit_cnt}")
        });
    }
    if cmd_cnt > 0 {
        parts.push(if s.locale == Locale::ZhCn {
            format!("执行 {cmd_cnt} 条命令")
        } else {
            format!("Ran {cmd_cnt} cmd")
        });
    }
    if other_cnt > 0 {
        parts.push(if s.locale == Locale::ZhCn {
            format!("{other_cnt} 项工具")
        } else {
            format!("{other_cnt} tools")
        });
    }
    if parts.is_empty() {
        return if has_reasoning {
            s.tr("思考过程", "Reasoning").to_string()
        } else {
            s.tr("执行过程", "Activity").to_string()
        };
    }
    if err_cnt > 0 {
        parts.push(if s.locale == Locale::ZhCn {
            format!("{err_cnt} 项失败")
        } else {
            format!("{err_cnt} failed")
        });
    }
    if pending_cnt > 0 {
        parts.push(if s.locale == Locale::ZhCn {
            format!("{pending_cnt} 项待审批")
        } else {
            format!("{pending_cnt} pending")
        });
    }
    parts.join(" · ")
}

fn activity_summary_label(s: &DesktopState, item: &AgentTimelineEntry) -> String {
    activity_summary_from_cards(s, &item.tool_cards, !item.reasoning.is_empty())
}

fn render_inline_diff_body(
    s: &DesktopState,
    p: &Palette,
    raw: &str,
    code_style: TextStyle,
) -> Option<El> {
    let lines: Vec<&str> = raw.lines().collect();
    let looks_like_diff = lines.iter().any(|l| l.starts_with("@@ "))
        || (lines.iter().any(|l| l.starts_with("--- "))
            && lines.iter().any(|l| l.starts_with("+++ ")));
    if !looks_like_diff {
        return None;
    }
    const MAX_DIFF_LINES: usize = 160;
    let mut list = col().w_full().gap(1.0);
    for line in lines.iter().take(MAX_DIFF_LINES) {
        let row_el = if line.starts_with("@@ ") {
            el().w_full()
                .px(6.0)
                .py(1.0)
                .radius(3.0)
                .fill(p.accent.alpha(0.10))
                .child(text((*line).to_string()).font(code_style).color(p.accent))
        } else if line.starts_with('+') && !line.starts_with("+++ ") {
            row()
                .w_full()
                .fill(p.safe.alpha(0.10))
                .child(el().w(3.0).h_full().fill(p.safe))
                .child(
                    text((*line).to_string())
                        .px(6.0)
                        .font(code_style)
                        .color(p.fg_primary)
                        .wrap_anywhere()
                        .grow(1.0)
                        .shrink(),
                )
        } else if line.starts_with('-') && !line.starts_with("--- ") {
            row()
                .w_full()
                .fill(p.danger.alpha(0.10))
                .child(el().w(3.0).h_full().fill(p.danger))
                .child(
                    text((*line).to_string())
                        .px(6.0)
                        .font(code_style)
                        .color(p.fg_primary)
                        .wrap_anywhere()
                        .grow(1.0)
                        .shrink(),
                )
        } else {
            text((*line).to_string())
                .px(9.0)
                .font(code_style)
                .color(p.fg_secondary)
                .wrap_anywhere()
        };
        list = list.child(row_el);
    }
    if lines.len() > MAX_DIFF_LINES {
        list = list.child(
            hint(
                if s.locale == Locale::ZhCn {
                    format!(
                        "… 其余 {} 行已省略，可在右侧审阅面板查看完整 Diff",
                        lines.len() - MAX_DIFF_LINES
                    )
                } else {
                    format!(
                        "… {} more lines omitted; open Review drawer for full diff",
                        lines.len() - MAX_DIFF_LINES
                    )
                },
                p.fg_muted,
            )
            .px(6.0)
            .py(3.0),
        );
    }
    Some(list)
}

fn render_tool_action_bar(
    s: &DesktopState,
    p: &Palette,
    entry_idx: Option<usize>,
    card_idx: usize,
    tc: &AgentToolCard,
) -> El {
    let kind = tc.kind();
    let status = tc.status_kind();
    let copy_text = tc.output_body().to_string();
    let prefix = match entry_idx {
        Some(idx) => format!("agent-tool-{idx}-{card_idx}"),
        None => format!("stream-tool-{card_idx}"),
    };
    let meta = match kind {
        ToolCardKind::Edit => s.tr("文件改动预览", "Edit preview"),
        ToolCardKind::Command => s.tr("命令输出", "Command output"),
        ToolCardKind::Subagent => s.tr("子任务详情", "Subagent detail"),
        ToolCardKind::ReadOnly => s.tr("只读查询结果", "Read-only output"),
        ToolCardKind::External => s.tr("外部工具结果", "External tool output"),
        ToolCardKind::Other => s.tr("工具详情", "Tool detail"),
    };
    let mut bar = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(hint(meta, p.fg_muted).grow(1.0).shrink().truncate());
    if kind == ToolCardKind::Command
        && let Some(cmd) = tc.command_line()
    {
        bar = bar.child(
            el().key(format!("{prefix}-rerun"))
                .px(7.0)
                .py(2.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .border(1.0, p.border_subtle)
                .hover_fill(p.hover)
                .on_press(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.terminal.input = TextEdit::new(&cmd);
                    s.show_tab(DrawerTab::Terminal);
                    s.status_notice = s
                        .tr(
                            "已将命令填入终端输入框，请确认后按回车执行",
                            "Command filled into terminal input; press Enter to run",
                        )
                        .to_string();
                    tx.focus("pty-input", false);
                })
                .child(hint(s.tr("填入终端", "Fill terminal"), p.accent)),
        );
    }
    if kind == ToolCardKind::Edit && status == ToolStatusKind::Pending {
        bar = bar.child(
            el().key(format!("{prefix}-review"))
                .px(7.0)
                .py(2.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.elevated)
                .border(1.0, p.border_subtle)
                .hover_fill(p.hover)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.execute_command("agent.review_drawer", None);
                })
                .child(hint(s.tr("去审阅", "Review"), p.advisor)),
        );
    }
    bar.child(
        el().key(format!("{prefix}-copy"))
            .px(7.0)
            .py(2.0)
            .radius(p.tokens.layout.radius_sm)
            .fill(p.elevated)
            .border(1.0, p.border_subtle)
            .hover_fill(p.hover)
            .on_press(move |_: &mut DesktopState, tx: &mut Tx| {
                tx.copy(copy_text.clone());
            })
            .child(hint(s.tr("复制", "Copy"), p.fg_secondary)),
    )
}

fn render_tool_card_row(
    s: &DesktopState,
    p: &Palette,
    entry_idx: Option<usize>,
    card_idx: usize,
    tc: &AgentToolCard,
    style_xs: TextStyle,
    code_style: TextStyle,
) -> El {
    let kind = tc.kind();
    let status = tc.status_kind();
    let status_color = tool_status_color(status, p);
    let is_subagent = kind == ToolCardKind::Subagent;
    let is_alert = matches!(status, ToolStatusKind::Error | ToolStatusKind::Pending);
    let key = match entry_idx {
        Some(idx) => format!("agent-tool-{idx}-{card_idx}"),
        None => format!("stream-tool-{card_idx}"),
    };
    let detail_key = match entry_idx {
        Some(idx) => format!("agent-tool-detail-{idx}-{card_idx}"),
        None => format!("stream-tool-detail-{card_idx}"),
    };

    let mut head_btn = row()
        .key(key)
        .grow(1.0)
        .min_w(0.0)
        .px(6.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if tc.expanded {
            p.elevated
        } else if status == ToolStatusKind::Error {
            p.danger.alpha(0.06)
        } else if status == ToolStatusKind::Pending {
            p.advisor.alpha(0.06)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(p.hover)
        .press_fill(p.press)
        .on_press(move |s: &mut DesktopState, _tx: &mut Tx| match entry_idx {
            Some(idx) => s.toggle_tool_card(idx, card_idx),
            None => s.toggle_pending_tool_card(card_idx),
        })
        .child(glyph(
            tool_kind_icon(kind),
            if is_alert {
                status_color
            } else if is_subagent {
                p.accent
            } else {
                p.fg_muted
            },
        ));

    if let Some(role_label) = tc.subagent_role_badge(s) {
        head_btn = head_btn.child(hint(role_label, p.accent));
    }

    head_btn = head_btn
        .child(
            text(tc.title.clone())
                .font(style_xs)
                .color(if is_alert {
                    status_color
                } else {
                    p.fg_secondary
                })
                .truncate()
                .grow(1.0)
                .shrink(),
        )
        .child(glyph(
            if tc.expanded {
                &icons::CHEVRON_DOWN
            } else {
                &icons::CHEVRON_RIGHT
            },
            p.fg_muted,
        ));

    let head = if let Some(rel_path) = tc.target_path() {
        row().w_full().gap(4.0).center_y().child(head_btn).child(
            el().px(6.0)
                .py(2.0)
                .radius(p.tokens.layout.radius_sm)
                .fill(p.panel)
                .hover_fill(p.overlay)
                .on_press(move |s: &mut DesktopState| s.open_workspace_rel(&rel_path))
                .child(hint(s.tr("打开", "Open"), p.accent)),
        )
    } else {
        head_btn.w_full()
    };

    let mut block = col().w_full().gap(4.0).child(head);
    if tc.expanded && !tc.detail.is_empty() {
        let preview = tc.preview();
        let diff_view = if kind == ToolCardKind::Edit {
            render_inline_diff_body(s, p, &preview, code_style)
        } else {
            None
        };
        let is_diff = diff_view.is_some();
        let mut detail_box = col()
            .key(detail_key)
            .w_full()
            .px(10.0)
            .py(7.0)
            .gap(6.0)
            .radius(p.tokens.layout.radius_md)
            .fill(p.panel)
            .border(1.0, p.border_subtle)
            .child(render_tool_action_bar(s, p, entry_idx, card_idx, tc));
        let body_scroll = col()
            .w_full()
            .max_h(if is_diff { 240.0 } else { 220.0 })
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(diff_view.unwrap_or_else(|| {
                text(preview)
                    .wrap_anywhere()
                    .font(code_style)
                    .color(p.fg_secondary)
            }));
        detail_box = detail_box.child(body_scroll);
        block = block.child(detail_box);
    } else if kind == ToolCardKind::Command
        && status == ToolStatusKind::Error
        && !tc.output_body().trim().is_empty()
    {
        let tail = tc.tail_lines(15);
        let tail_key = match entry_idx {
            Some(idx) => format!("agent-tool-tail-{idx}-{card_idx}"),
            None => format!("stream-tool-tail-{card_idx}"),
        };
        block = block.child(
            col()
                .key(tail_key)
                .w_full()
                .px(10.0)
                .py(7.0)
                .gap(5.0)
                .radius(p.tokens.layout.radius_md)
                .fill(p.danger.alpha(0.05))
                .border(1.0, p.danger.alpha(0.28))
                .child(render_tool_action_bar(s, p, entry_idx, card_idx, tc))
                .child(
                    col()
                        .w_full()
                        .max_h(160.0)
                        .scroll(ScrollSpec { stick_bottom: true })
                        .child(
                            text(tail)
                                .wrap_anywhere()
                                .font(code_style)
                                .color(p.fg_secondary),
                        ),
                ),
        );
    }

    block
}

fn render_explore_group(
    s: &DesktopState,
    p: &Palette,
    entry_idx: Option<usize>,
    indices: &[usize],
    cards: &[AgentToolCard],
    style_xs: TextStyle,
    code_style: TextStyle,
) -> El {
    let start_idx = indices.first().copied().unwrap_or(0);
    let group_key = (entry_idx, start_idx);
    let has_expanded_child = indices
        .iter()
        .any(|&i| cards.get(i).is_some_and(|c| c.expanded));
    let open = has_expanded_child || s.expanded_explore_groups.contains(&group_key);
    let label = if s.locale == Locale::ZhCn {
        format!("探索了 {} 项只读查询", indices.len())
    } else {
        format!("Explored {} read-only calls", indices.len())
    };
    let key_str = match entry_idx {
        Some(idx) => format!("agent-explore-{idx}-{start_idx}"),
        None => format!("stream-explore-{start_idx}"),
    };
    let mut wrap = col().w_full().gap(4.0).child(
        row()
            .key(key_str)
            .w_full()
            .px(6.0)
            .py(4.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .hover_fill(p.hover)
            .press_fill(p.press)
            .on_press(move |s: &mut DesktopState| {
                if !s.expanded_explore_groups.remove(&group_key) {
                    s.expanded_explore_groups.insert(group_key);
                }
            })
            .child(glyph(&icons::SEARCH, p.fg_muted))
            .child(
                text(label)
                    .font(style_xs)
                    .color(p.fg_secondary)
                    .truncate()
                    .grow(1.0)
                    .shrink(),
            )
            .child(glyph(
                if open {
                    &icons::CHEVRON_DOWN
                } else {
                    &icons::CHEVRON_RIGHT
                },
                p.fg_muted,
            )),
    );
    if open {
        let mut inner = col().w_full().pl(16.0).gap(4.0);
        for &c_idx in indices {
            if let Some(tc) = cards.get(c_idx) {
                inner = inner.child(render_tool_card_row(
                    s, p, entry_idx, c_idx, tc, style_xs, code_style,
                ));
            }
        }
        wrap = wrap.child(inner);
    }
    wrap
}

fn render_poll_group(
    s: &DesktopState,
    p: &Palette,
    entry_idx: Option<usize>,
    indices: &[usize],
    cards: &[AgentToolCard],
    style_xs: TextStyle,
    code_style: TextStyle,
) -> El {
    let start_idx = indices.first().copied().unwrap_or(0);
    let label = cards
        .get(start_idx)
        .and_then(poll_group_label)
        .unwrap_or_else(|| "proc_poll".to_string());
    let group_key = (entry_idx, start_idx);
    let has_expanded_child = indices
        .iter()
        .any(|&i| cards.get(i).is_some_and(|c| c.expanded));
    let open = has_expanded_child || s.expanded_explore_groups.contains(&group_key);
    let text_label = format!("{label} × {}", indices.len());
    let key_str = match entry_idx {
        Some(idx) => format!("agent-poll-{idx}-{start_idx}"),
        None => format!("stream-poll-{start_idx}"),
    };
    let mut wrap = col().w_full().gap(3.0).child(
        row()
            .key(key_str)
            .w_full()
            .px(6.0)
            .py(4.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .hover_fill(p.hover)
            .on_press(move |s: &mut DesktopState| {
                if !s.expanded_explore_groups.remove(&group_key) {
                    s.expanded_explore_groups.insert(group_key);
                }
            })
            .child(glyph(&icons::TERMINAL, p.fg_muted))
            .child(
                text(text_label)
                    .font(style_xs)
                    .color(p.fg_muted)
                    .truncate()
                    .grow(1.0)
                    .shrink(),
            )
            .child(glyph(
                if open {
                    &icons::CHEVRON_DOWN
                } else {
                    &icons::CHEVRON_RIGHT
                },
                p.fg_muted,
            )),
    );
    if open {
        let mut inner = col().w_full().pl(16.0).gap(3.0);
        for &c_idx in indices {
            if let Some(tc) = cards.get(c_idx) {
                inner = inner.child(render_tool_card_row(
                    s, p, entry_idx, c_idx, tc, style_xs, code_style,
                ));
            }
        }
        wrap = wrap.child(inner);
    }
    wrap
}

pub(super) fn activity_block(
    s: &DesktopState,
    p: &Palette,
    idx: usize,
    item: &AgentTimelineEntry,
    style_xs: TextStyle,
    code_style: TextStyle,
) -> Option<El> {
    if item.reasoning.is_empty() && item.tool_cards.is_empty() {
        return None;
    }
    let has_expanded_card = item.tool_cards.iter().any(|c| c.expanded);
    let open = has_expanded_card || s.expanded_steps.contains(&idx);
    let summary = activity_summary_label(s, item);
    let has_alert = item.tool_cards.iter().any(|c| {
        matches!(
            c.status_kind(),
            ToolStatusKind::Error | ToolStatusKind::Pending
        )
    });
    let header_key = if item.tool_cards.is_empty() {
        format!("steps-{idx}")
    } else {
        format!("turn-activity-{idx}")
    };

    // 对齐极简无框风格：平时仅一行浅灰摘要 + 轻箭头，hover 微亮。
    let mut container = col()
        .key(format!("turn-activity-wrap-{idx}"))
        .w_full()
        .gap(6.0)
        .child(
            row()
                .key(header_key)
                .px(2.0)
                .py(2.0)
                .gap(5.0)
                .center_y()
                .radius(6.0)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .on_press(move |s: &mut DesktopState| {
                    if !s.expanded_steps.remove(&idx) {
                        s.expanded_steps.insert(idx);
                    }
                })
                .child(
                    text(summary)
                        .font(ui_text(12.5, 400., 18.))
                        .color(if has_alert { p.advisor } else { p.fg_muted })
                        .truncate()
                        .shrink(),
                )
                .child(glyph(
                    if open {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    p.fg_muted,
                )),
        );

    if open {
        let mut body = col().w_full().gap(5.0);
        for group in group_tool_cards(&item.tool_cards) {
            match group {
                ActivityItem::ExploreGroup(indices) => {
                    body = body.child(render_explore_group(
                        s,
                        p,
                        Some(idx),
                        &indices,
                        &item.tool_cards,
                        style_xs,
                        code_style,
                    ));
                }
                ActivityItem::PollGroup { indices, .. } => {
                    body = body.child(render_poll_group(
                        s,
                        p,
                        Some(idx),
                        &indices,
                        &item.tool_cards,
                        style_xs,
                        code_style,
                    ));
                }
                ActivityItem::Single(c_idx) => {
                    if let Some(tc) = item.tool_cards.get(c_idx) {
                        body = body.child(render_tool_card_row(
                            s,
                            p,
                            Some(idx),
                            c_idx,
                            tc,
                            style_xs,
                            code_style,
                        ));
                    }
                }
            }
        }
        if !item.reasoning.is_empty() {
            body = body.child(
                text(item.reasoning.clone())
                    .font(ui_text(12.5, 400., 19.))
                    .color(p.fg_muted)
                    .wrap_anywhere(),
            );
        }
        container = container.child(
            row()
                .key(format!("turn-activity-body-{idx}"))
                .w_full()
                .pl(4.0)
                .gap(10.0)
                .child(
                    el().key(format!("turn-activity-line-{idx}"))
                        .w(1.0)
                        .h_full()
                        .fill(p.border_subtle.alpha(0.7)),
                )
                .child(
                    body.key(format!("turn-activity-inner-{idx}"))
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    } else if has_alert {
        // 即使过程块折叠，失败或待审批项仍默认露出一行，避免静默漏看风险。
        let mut alerts = col()
            .key(format!("turn-activity-alerts-{idx}"))
            .w_full()
            .gap(4.0);
        for (c_idx, tc) in item.tool_cards.iter().enumerate() {
            if matches!(
                tc.status_kind(),
                ToolStatusKind::Error | ToolStatusKind::Pending
            ) {
                alerts = alerts.child(render_tool_card_row(
                    s,
                    p,
                    Some(idx),
                    c_idx,
                    tc,
                    style_xs,
                    code_style,
                ));
            }
        }
        container = container.child(alerts);
    }

    Some(container)
}

fn format_elapsed(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{}m{}s", ms / 60_000, (ms % 60_000) / 1000)
    } else if ms >= 1000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{ms}ms")
    }
}

fn format_compact_tokens(total: u64) -> String {
    if total >= 1000 {
        format!("{:.1}k tok", total as f64 / 1000.0)
    } else {
        format!("{total} tok")
    }
}

/// 顶栏右侧的悬浮任务窗开关胶囊（展示子任务状态或「任务面板」，点击显示/隐藏右上角独立悬浮窗）。
pub(super) fn subagent_header_pill(s: &DesktopState, p: &Palette) -> Option<El> {
    let usable_w = p.layout.titlebar_usable_width();
    if usable_w <= 480. {
        return None;
    }
    let total = s.agent_active_subagents.len();
    let running = s
        .agent_active_subagents
        .iter()
        .filter(|x| x.status == "running")
        .count();
    let failed = s
        .agent_active_subagents
        .iter()
        .filter(|x| x.status == "failed")
        .count();
    let status_color = if running > 0 {
        p.accent
    } else if failed > 0 {
        p.danger
    } else {
        p.safe
    };
    let open = p.layout.corner_float;
    let label = if total > 0 {
        if usable_w <= 720. {
            total.to_string()
        } else if running > 0 {
            format!("{} {running}/{total}", s.tr("子任务", "Subagents"))
        } else {
            format!("{} ({total})", s.tr("子任务", "Subagents"))
        }
    } else {
        s.tr("任务面板", "Task panel").to_string()
    };
    Some(
        rune::row()
            .key("subagent-dock-toggle")
            .label(s.tr("显示或隐藏右上角悬浮状态窗", "Toggle floating task panel"))
            .help(s.tr("显示或隐藏右上角悬浮状态窗", "Toggle floating task panel"))
            .h(26.)
            .px(10.)
            .gap(6.)
            .center_y()
            .radius(999.)
            .border(
                1.,
                if open {
                    p.border_strong
                } else {
                    p.border_subtle
                },
            )
            .fill(if open { p.overlay } else { p.panel })
            .hover_fill(p.hover)
            .press_fill(p.press)
            .on_press(|s: &mut DesktopState| {
                s.toggle_corner_task_dock();
            })
            .child(dot(status_color))
            .child(
                text(label)
                    .font(ui_text(11.5, 500., 16.))
                    .color(p.fg_primary),
            )
            .child(glyph(
                if open {
                    &icons::CHEVRON_UP
                } else {
                    &icons::CHEVRON_DOWN
                },
                p.fg_muted,
            )),
    )
}

fn corner_section_header(
    key: &'static str,
    sec_id: &'static str,
    title: impl Into<String>,
    title_dot: Option<Color>,
    subtitle: impl Into<String>,
    open: bool,
    p: &Palette,
) -> El {
    let mut title_row = row().gap(6.0).center_y().child(
        text(title.into())
            .font(ui_text(12.5, 500., 18.))
            .color(p.fg_primary),
    );
    if let Some(dc) = title_dot {
        title_row = title_row.child(dot(dc));
    }
    row()
        .key(key)
        .w_full()
        .px(13.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .hover_fill(p.hover)
        .press_fill(p.press)
        .on_press(move |s: &mut DesktopState| {
            if !s.corner_float_sections.remove(sec_id) {
                s.corner_float_sections.insert(sec_id);
            }
        })
        .child(
            col().grow(1.0).min_w(0.0).gap(2.0).child(title_row).child(
                text(subtitle.into())
                    .font(ui_text(11., 400., 15.).mono())
                    .color(p.fg_muted)
                    .truncate(),
            ),
        )
        .child(glyph(
            if open {
                &icons::CHEVRON_DOWN
            } else {
                &icons::CHEVRON_RIGHT
            },
            p.fg_muted,
        ))
}

/// 右上角贴边常驻独立悬浮窗口（环境信息 / 进度 / 子任务 / 改动文件）；不遮挡点击，右侧抽屉打开时自动避让。
pub(super) fn subagent_corner_dock(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
) -> Option<El> {
    if !p.layout.corner_float {
        return None;
    }
    let panel_w = 272.0_f32.min((p.layout.stage - 28.0).max(220.0));
    let left = (p.layout.stage - panel_w - 14.0).max(12.0);
    let avail_body = (p.layout.height - 280.0).max(180.0);
    let sub_list_max_h = (avail_body * 0.42).clamp(110.0, 190.0);
    let files_list_max_h = (avail_body * 0.30).clamp(90.0, 150.0);
    let plan_list_max_h = (avail_body * 0.30).clamp(100.0, 160.0);

    let env_open = s.corner_float_sections.contains("env");
    let prog_open = s.corner_float_sections.contains("progress");
    let sub_open = s.corner_float_sections.contains("subagents");
    let files_open = s.corner_float_sections.contains("files");

    // 1. 环境信息
    let branch = s
        .git_status
        .as_ref()
        .map(|g| g.branch.as_str())
        .filter(|b| !b.is_empty())
        .unwrap_or("main");
    let host_label = s.host();
    let env_sub = format!("{branch} · {host_label} · {}", s.tr("沙箱", "Sandbox"));
    let mut env_sec = col()
        .key("corner-env-sec")
        .w_full()
        .clip_y()
        .child(corner_section_header(
            "corner-sec-env",
            "env",
            s.tr("环境信息", "Environment"),
            None,
            env_sub,
            env_open,
            p,
        ));
    if env_open {
        let mut env_body = col()
            .key("corner-env-body")
            .w_full()
            .px(13.0)
            .pb(11.0)
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(hint(s.tr("分支", "Branch"), p.fg_muted).grow(1.0))
                    .child(
                        text(branch.to_string())
                            .font(ui_text(11.5, 400., 16.).mono())
                            .color(p.fg_secondary)
                            .truncate(),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(hint(s.tr("连接", "Connection"), p.fg_muted).grow(1.0))
                    .child(
                        hint(
                            if s.snapshot.is_remote {
                                format!("SSH · {}", s.remote_name())
                            } else {
                                s.tr("本机 harnixd", "Local harnixd").to_string()
                            },
                            p.fg_secondary,
                        )
                        .truncate(),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(hint(s.tr("隔离", "Isolation"), p.fg_muted).grow(1.0))
                    .child(
                        hint(
                            format!(
                                "{} · {}",
                                s.tr("沙箱开启", "Sandbox on"),
                                match s.agent_egress_mode.as_str() {
                                    "cloud_direct" => s.tr("云端直连", "Cloud direct"),
                                    "client_proxy" => s.tr("经客户端代理", "Client proxy"),
                                    "local_only" => s.tr("仅限本机", "Local only"),
                                    _ => s.tr("未知策略", "Unknown"),
                                }
                            ),
                            p.safe,
                        )
                        .key("corner-egress-label"),
                    ),
            );
        if s.snapshot.connected && !s.snapshot.sftp_only {
            let writer = s.writer();
            let managed = s.access.managed && s.access.state.is_some();
            let pending_req = !writer
                && s.access
                    .state
                    .as_ref()
                    .is_some_and(|st| st.requester_id == st.client_id);
            let failed = s.access.failed;
            let toggle_txt = if failed {
                s.tr("重试同步", "Retry sync")
            } else if writer {
                s.tr("让出为只读", "Switch to read-only")
            } else if pending_req {
                s.tr("取消申请", "Cancel request")
            } else {
                s.tr("申请接管", "Request control")
            };
            env_body = env_body.child(
                row()
                    .w_full()
                    .center_y()
                    .child(hint(s.tr("多端控制权", "Multi-client control"), p.fg_muted).grow(1.0))
                    .child(
                        el().key("corner-env-toggle-access")
                            .px(6.0)
                            .py(2.0)
                            .radius(5.0)
                            .hover_fill(p.hover)
                            .press_fill(p.press)
                            .on_press(move |s: &mut DesktopState| {
                                if failed {
                                    s.reset_plugin_catalog(); s.access.reset();
                                    s.subscribe_access();
                                } else if managed {
                                    if s.writer() {
                                        s.access_action("release", 0);
                                    } else if pending_req {
                                        s.access_action("cancel", 0);
                                    } else {
                                        s.access_action("request", 0);
                                    }
                                } else {
                                    s.status_notice = s
                                        .tr(
                                            "当前为单窗口本地会话，无需切换多端控制权",
                                            "Single-window local session; no multi-client lease active",
                                        )
                                        .to_string();
                                }
                            })
                            .child(hint(toggle_txt, p.accent)),
                    ),
            );
        }
        env_sec = env_sec.child(env_body);
    }

    // 2. 进度（任务计划：有进行中步骤时默认展开，点击可收起，兼容 agent-plan-card / agent-plan-toggle）
    let total_steps = s.agent_plan.len();
    let done_steps = s
        .agent_plan
        .iter()
        .filter(|st| st.status == "completed")
        .count();
    let needs_plan_approval = !s.agent_running && s.agent_exec_mode == "plan";
    let prog_open = if total_steps > 0 {
        let default_collapsed = done_steps == total_steps && !needs_plan_approval;
        !s.agent_plan_collapsed.unwrap_or(default_collapsed)
    } else {
        prog_open
    };
    let prog_sub = if total_steps > 0 {
        if s.locale == Locale::ZhCn {
            format!("{done_steps} / {total_steps} 步骤已完成")
        } else {
            format!("{done_steps} / {total_steps} steps done")
        }
    } else {
        s.tr("暂无计划步骤", "No plan steps").to_string()
    };
    let prog_header = row()
        .key("agent-plan-toggle")
        .w_full()
        .px(13.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .hover_fill(p.hover)
        .press_fill(p.press)
        .on_press(move |s: &mut DesktopState| {
            if total_steps > 0 {
                s.agent_plan_collapsed = Some(prog_open);
            } else if !s.corner_float_sections.remove("progress") {
                s.corner_float_sections.insert("progress");
            }
        })
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(s.tr("进度", "Progress"))
                        .font(ui_text(12.5, 500., 18.))
                        .color(p.fg_primary),
                )
                .child(
                    text(prog_sub)
                        .font(ui_text(11., 400., 15.).mono())
                        .color(p.fg_muted)
                        .truncate(),
                ),
        )
        .child(glyph(
            if prog_open {
                &icons::CHEVRON_DOWN
            } else {
                &icons::CHEVRON_RIGHT
            },
            p.fg_muted,
        ));
    let mut prog_sec = col()
        .key("agent-plan-card")
        .w_full()
        .clip_y()
        .child(prog_header);
    if prog_open {
        let mut prog_body = col()
            .key("corner-progress-body")
            .w_full()
            .px(13.0)
            .pb(11.0)
            .gap(6.0);
        if s.agent_plan.len() > 5 {
            prog_body = prog_body.max_h(plan_list_max_h).scroll(ScrollSpec {
                stick_bottom: false,
            });
        }
        if s.agent_plan.is_empty() {
            prog_body = prog_body.child(hint(
                s.tr("当前任务暂无拆解步骤", "No planned steps for this task"),
                p.fg_muted,
            ));
        } else {
            for (idx, step) in s.agent_plan.iter().enumerate() {
                let dc = match step.status.as_str() {
                    "completed" => p.safe,
                    "in_progress" => p.accent,
                    "failed" => p.danger,
                    _ => p.fg_muted,
                };
                let label = if step.note.is_empty() {
                    step.title.clone()
                } else {
                    format!("{} · {}", step.title, step.note)
                };
                prog_body = prog_body.child(
                    row()
                        .key(format!("agent-plan-step-{idx}"))
                        .w_full()
                        .gap(7.0)
                        .center_y()
                        .child(dot(dc))
                        .child(
                            hint(
                                label,
                                if step.status == "completed" {
                                    p.fg_muted
                                } else {
                                    p.fg_primary
                                },
                            )
                            .wrap_anywhere()
                            .grow(1.0),
                        ),
                );
            }
            if needs_plan_approval {
                prog_body = prog_body.child(
                    row()
                        .w_full()
                        .pt(2.0)
                        .gap(6.0)
                        .child(
                            el().key("plan-approve-execute-btn")
                                .px(9.0)
                                .py(4.0)
                                .radius(7.0)
                                .fill(p.blue)
                                .hover_fill(c(p.tokens.colors.action.primary_hover))
                                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                    s.approve_plan_and_run("execute");
                                })
                                .child(hint(s.tr("按方案执行", "Approve & run"), Color::WHITE)),
                        )
                        .child(
                            el().key("plan-approve-advisor-btn")
                                .px(9.0)
                                .py(4.0)
                                .radius(7.0)
                                .fill(p.elevated)
                                .border(1.0, p.border_subtle)
                                .hover_fill(p.hover)
                                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                                    s.approve_plan_and_run("advisor");
                                })
                                .child(hint(s.tr("待审补丁", "Patches"), p.fg_primary)),
                        ),
                );
            }
        }
        prog_sec = prog_sec.child(prog_body);
    }

    // 3. 子任务
    let sub_total = s.agent_active_subagents.len();
    let sub_running = s
        .agent_active_subagents
        .iter()
        .filter(|x| x.status == "running")
        .count();
    let sub_failed = s
        .agent_active_subagents
        .iter()
        .filter(|x| x.status == "failed")
        .count();
    let sub_dot = if sub_running > 0 {
        Some(p.accent)
    } else if sub_failed > 0 {
        Some(p.danger)
    } else {
        None
    };
    let sub_summary = if sub_total == 0 {
        s.tr("暂无子任务", "No subagents").to_string()
    } else if sub_running > 0 {
        if s.locale == Locale::ZhCn {
            format!("{sub_running} 运行中 · 共 {sub_total} 项")
        } else {
            format!("{sub_running} running · {sub_total} total")
        }
    } else if sub_failed > 0 {
        if s.locale == Locale::ZhCn {
            format!("{sub_failed} 项失败 · 共 {sub_total} 项")
        } else {
            format!("{sub_failed} failed · {sub_total} total")
        }
    } else if s.locale == Locale::ZhCn {
        format!("共 {sub_total} 项已完成")
    } else {
        format!("{sub_total} completed")
    };
    let mut sub_sec =
        col()
            .key("corner-subagents-sec")
            .w_full()
            .clip_y()
            .child(corner_section_header(
                "corner-sec-subagents",
                "subagents",
                s.tr("子任务", "Subagents"),
                sub_dot,
                sub_summary,
                sub_open,
                p,
            ));
    if sub_open {
        let mut list = col()
            .key("subagent-dock-list")
            .w_full()
            .px(11.0)
            .pb(11.0)
            .gap(6.0)
            .max_h(sub_list_max_h)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        if s.agent_active_subagents.is_empty() {
            list = list.child(el().px(2.0).child(hint(
                s.tr("暂无运行中的子任务", "No active subagents"),
                p.fg_muted,
            )));
        }
        for sub in &s.agent_active_subagents {
            let role_label = match sub.kind.as_str() {
                "review" => s.tr("审查", "Review"),
                "worktree" => s.tr("隔离分支", "Worktree"),
                _ => s.tr("探索", "Explore"),
            };
            let item_color = match sub.status.as_str() {
                "running" => p.accent,
                "failed" => p.danger,
                _ => p.safe,
            };
            let status_txt = match sub.status.as_str() {
                "running" => s.tr("运行中", "Running"),
                "failed" => s.tr("失败", "Failed"),
                _ => s.tr("完成", "Done"),
            };
            let goal_text = if !sub.goal.trim().is_empty() {
                sub.goal.clone()
            } else if !sub.scope.trim().is_empty() {
                sub.scope.clone()
            } else {
                role_label.to_string()
            };
            let step_tool = if s.locale == Locale::ZhCn {
                format!("{} 步 / {} 工具", sub.step, sub.tool_calls)
            } else {
                format!("{} steps / {} tools", sub.step, sub.tool_calls)
            };
            let elapsed = if sub.elapsed_ms > 0 {
                format_elapsed(sub.elapsed_ms)
            } else {
                String::new()
            };
            let target_id = sub.subagent_id.clone();
            let mut meta_row = row().w_full().gap(5.0).center_y().child(
                text(format!("{status_txt} · {step_tool}"))
                    .font(ui_text(11., 400., 15.).mono())
                    .color(p.fg_muted)
                    .truncate()
                    .grow(1.0)
                    .shrink(),
            );
            if !elapsed.is_empty() {
                meta_row = meta_row.child(
                    text(elapsed)
                        .font(ui_text(11., 400., 15.).mono())
                        .color(p.fg_muted),
                );
            }
            list = list.child(
                col()
                    .key(format!("subagent-dock-item-{}", sub.subagent_id))
                    .w_full()
                    .px(9.0)
                    .py(8.0)
                    .gap(4.0)
                    .radius(9.0)
                    .fill(p.canvas)
                    .border(1.0, p.border_subtle)
                    .hover_fill(p.hover)
                    .hover_border(p.border_strong)
                    .press_fill(p.press)
                    .on_press(move |s: &mut DesktopState| {
                        s.selected_subagent_id = Some(target_id.clone());
                        s.show_tab(DrawerTab::Subagents);
                    })
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(dot(item_color))
                            .child(
                                el().px(5.0)
                                    .h(17.0)
                                    .radius(4.0)
                                    .center()
                                    .fill(p.elevated)
                                    .child(hint(role_label, p.fg_secondary)),
                            )
                            .child(
                                text(goal_text)
                                    .font(style_xs)
                                    .color(p.fg_primary)
                                    .truncate()
                                    .grow(1.0)
                                    .shrink(),
                            ),
                    )
                    .child(meta_row),
            );
        }
        sub_sec = sub_sec.child(list);
    }

    // 4. 改动文件（合并待审补丁与本会话已改文件）
    let patches = review::session_patches(s);
    let mut changed_files: Vec<(String, usize, usize)> = Vec::new();
    let mut seen_paths = HashSet::new();
    for patch in &patches {
        if seen_paths.insert(patch.rel_path.clone()) {
            let mut add = 0usize;
            let mut del = 0usize;
            for line_txt in patch.unified_diff.lines() {
                if line_txt.starts_with('+') && !line_txt.starts_with("+++") {
                    add += 1;
                } else if line_txt.starts_with('-') && !line_txt.starts_with("---") {
                    del += 1;
                }
            }
            changed_files.push((patch.rel_path.clone(), add, del));
        }
    }
    for entry in s.agent_timeline.iter().rev() {
        for rel in &entry.modified_files {
            if seen_paths.insert(rel.clone()) {
                changed_files.push((rel.clone(), 0, 0));
            }
        }
    }
    let total_add: usize = changed_files.iter().map(|x| x.1).sum();
    let total_del: usize = changed_files.iter().map(|x| x.2).sum();
    let files_sub = if changed_files.is_empty() {
        s.tr("暂无改动", "No changes").to_string()
    } else if total_add > 0 || total_del > 0 {
        if s.locale == Locale::ZhCn {
            format!("{} 个文件 · +{total_add} -{total_del}", changed_files.len())
        } else {
            format!("{} files · +{total_add} -{total_del}", changed_files.len())
        }
    } else if s.locale == Locale::ZhCn {
        format!("{} 个文件", changed_files.len())
    } else {
        format!("{} files", changed_files.len())
    };
    let mut files_sec =
        col()
            .key("corner-files-sec")
            .w_full()
            .clip_y()
            .child(corner_section_header(
                "corner-sec-files",
                "files",
                s.tr("改动文件", "Changed files"),
                None,
                files_sub,
                files_open,
                p,
            ));
    if files_open {
        let mut f_body = col()
            .key("corner-files-body")
            .w_full()
            .px(11.0)
            .pb(11.0)
            .gap(4.0)
            .max_h(files_list_max_h)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        if changed_files.is_empty() {
            f_body = f_body.child(el().px(2.0).child(hint(
                s.tr("当前会话暂无改动文件", "No changed files yet"),
                p.fg_muted,
            )));
        } else {
            for (idx, (rel, add, del)) in changed_files.into_iter().enumerate() {
                let rel_click = rel.clone();
                let open_review = !patches.is_empty();
                let mut f_row = row()
                    .key(format!("corner-file-{idx}"))
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(6.0)
                    .center_y()
                    .radius(7.0)
                    .fill(p.canvas)
                    .border(1.0, p.border_subtle)
                    .hover_fill(p.hover)
                    .hover_border(p.border_strong)
                    .on_press(move |s: &mut DesktopState| {
                        if open_review {
                            s.activate_tab(DrawerTab::Review);
                        } else {
                            s.open_workspace_rel(&rel_click);
                        }
                    })
                    .child(
                        text(rel)
                            .font(ui_text(11.5, 400., 16.).mono())
                            .color(p.fg_secondary)
                            .truncate()
                            .grow(1.0)
                            .shrink(),
                    );
                if add > 0 || del > 0 {
                    f_row = f_row
                        .child(
                            text(format!("+{add}"))
                                .font(ui_text(11., 500., 15.).mono())
                                .color(p.safe),
                        )
                        .child(
                            text(format!("-{del}"))
                                .font(ui_text(11., 500., 15.).mono())
                                .color(p.danger),
                        );
                }
                f_body = f_body.child(f_row);
            }
        }
        files_sec = files_sec.child(f_body);
    }

    let card = col()
        .key("subagent-corner-dock")
        .absolute(left, 14.0)
        .w(panel_w)
        .radius(14.0)
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .shadow(
            14.0,
            34.0,
            if p.tokens.kind == ThemeKind::Dark {
                Color::BLACK.alpha(0.42)
            } else {
                p.fg_primary.alpha(0.10)
            },
        )
        .child(env_sec)
        .child(line(p).key("corner-sep-1"))
        .child(prog_sec)
        .child(line(p).key("corner-sep-2"))
        .child(sub_sec)
        .child(line(p).key("corner-sep-3"))
        .child(files_sec);

    Some(card)
}

/// 右侧工作抽屉中的子任务独立详情视图。
pub(super) fn subagent_drawer_view(
    s: &DesktopState,
    p: &Palette,
    style_xs: TextStyle,
    style_sm: TextStyle,
    code_style: TextStyle,
) -> El {
    let mut root = col()
        .key("subagent-drawer-view")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(16.0)
        .py(14.0)
        .gap(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if s.agent_active_subagents.is_empty() {
        return root.child(
            text(s.tr(
                "当前会话暂无子任务记录。",
                "No subagent runs in this session yet.",
            ))
            .font(style_sm)
            .color(p.fg_muted),
        );
    }

    let selected = s
        .selected_subagent_id
        .as_deref()
        .and_then(|id| {
            s.agent_active_subagents
                .iter()
                .find(|x| x.subagent_id == id)
        })
        .or_else(|| s.agent_active_subagents.last())
        .expect("non-empty subagents");

    if s.agent_active_subagents.len() > 1 {
        let mut switcher = row().w_full().gap(6.0).center_y().scroll_x();
        for sub in &s.agent_active_subagents {
            let active = sub.subagent_id == selected.subagent_id;
            let role_label = match sub.kind.as_str() {
                "review" => s.tr("审查", "Review"),
                "worktree" => s.tr("隔离分支", "Worktree"),
                _ => s.tr("探索", "Explore"),
            };
            let dot_c = match sub.status.as_str() {
                "running" => p.accent,
                "failed" => p.danger,
                _ => p.safe,
            };
            let id_clone = sub.subagent_id.clone();
            switcher = switcher.child(
                row()
                    .key(format!("subagent-switch-{}", sub.subagent_id))
                    .px(9.0)
                    .py(4.0)
                    .gap(5.0)
                    .center_y()
                    .radius(8.0)
                    .fill(if active { p.overlay } else { p.panel })
                    .border(
                        1.0,
                        if active {
                            p.border_strong
                        } else {
                            p.border_subtle
                        },
                    )
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.selected_subagent_id = Some(id_clone.clone());
                    })
                    .child(dot(dot_c))
                    .child(hint(role_label, p.fg_primary)),
            );
        }
        root = root.child(switcher);
    }

    let role_label = match selected.kind.as_str() {
        "review" => s.tr("独立代码审查", "Code review"),
        "worktree" => s.tr("隔离分支子任务", "Worktree task"),
        _ => s.tr("只读探索子代理", "Explore subagent"),
    };
    let is_running = selected.status == "running";
    let is_failed = selected.status == "failed";
    let status_color = if is_failed {
        p.danger
    } else if is_running {
        p.accent
    } else {
        p.safe
    };
    let status_label = if is_failed {
        s.tr("执行失败", "Failed")
    } else if is_running {
        s.tr("正在运行", "Running")
    } else {
        s.tr("已完成", "Completed")
    };

    let mut stats = Vec::new();
    if selected.step > 0 {
        stats.push(format!("{} {}", s.tr("步骤", "Steps"), selected.step));
    }
    if selected.tool_calls > 0 {
        stats.push(format!(
            "{} {}",
            selected.tool_calls,
            s.tr("次工具", "tools")
        ));
    }
    let tok_sum = selected.input_tokens.saturating_add(selected.output_tokens);
    if tok_sum > 0 {
        stats.push(format_compact_tokens(tok_sum));
    }
    if selected.elapsed_ms > 0 {
        stats.push(format_elapsed(selected.elapsed_ms));
    }
    if !selected.model.is_empty() {
        stats.push(selected.model.clone());
    }
    if !selected.scope.is_empty() {
        stats.push(format!("{} {}", s.tr("范围", "Scope"), selected.scope));
    }

    let mut detail = col()
        .key(format!("subagent-drawer-detail-{}", selected.subagent_id))
        .w_full()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(glyph(&icons::BRANCH, status_color))
                .child(
                    text(role_label)
                        .font(ui_text(14., 600., 20.))
                        .color(p.fg_primary)
                        .grow(1.0)
                        .shrink(),
                )
                .child(dot(status_color))
                .child(small(status_label, status_color)),
        );

    if !selected.goal.trim().is_empty() {
        detail = detail.child(
            text(selected.goal.clone())
                .font(ui_text(13.5, 400., 21.))
                .color(p.fg_primary)
                .wrap_anywhere(),
        );
    }

    if !stats.is_empty() {
        let stat_cell = |label: &str, value: String| {
            col()
                .grow(1.0)
                .min_w(0.0)
                .px(11.0)
                .py(9.0)
                .gap(2.0)
                .child(hint(label, p.fg_muted))
                .child(
                    text(value)
                        .font(ui_text(12.5, 600., 18.).mono())
                        .color(p.fg_primary)
                        .truncate(),
                )
        };
        let step_val = format!("{}", selected.step);
        let tool_val = format!("{}", selected.tool_calls);
        let time_tok = if selected.elapsed_ms > 0 && tok_sum > 0 {
            format!(
                "{} · {}",
                format_elapsed(selected.elapsed_ms),
                format_compact_tokens(tok_sum)
            )
        } else if selected.elapsed_ms > 0 {
            format_elapsed(selected.elapsed_ms)
        } else if tok_sum > 0 {
            format_compact_tokens(tok_sum)
        } else {
            "—".to_string()
        };
        detail = detail.child(
            row()
                .key(format!("subagent-meta-{}", selected.subagent_id))
                .w_full()
                .radius(10.0)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(stat_cell(s.tr("步骤", "Steps"), step_val))
                .child(divider(p))
                .child(stat_cell(s.tr("工具调用", "Tools"), tool_val))
                .child(divider(p))
                .child(stat_cell(s.tr("耗时 / Token", "Time / Tok"), time_tok)),
        );
    }

    detail = detail.child(line(p));

    // 执行步骤记录
    let mut step_lines = selected.recent_steps.clone();
    if is_running {
        if !selected.active_tool.is_empty() {
            let cur = format!("{} {}", s.tr("正在调用", "Calling"), selected.active_tool);
            if step_lines.last().map(String::as_str) != Some(cur.as_str()) {
                step_lines.push(cur);
            }
        } else if step_lines.is_empty() {
            step_lines.push(s.tr("正在分析上下文…", "Analyzing context…").to_string());
        }
    }
    if !step_lines.is_empty() {
        let mut steps_box = col()
            .key(format!("subagent-live-{}", selected.subagent_id))
            .w_full()
            .gap(6.0)
            .child(hint(s.tr("执行过程", "Activity"), p.fg_muted));
        for line_txt in step_lines {
            steps_box = steps_box.child(
                text(line_txt)
                    .font(code_style)
                    .color(p.fg_secondary)
                    .wrap_anywhere(),
            );
        }
        detail = detail.child(steps_box);
    }

    if !selected.summary.is_empty() {
        let copy_summary = selected.summary.clone();
        detail = detail.child(
            col()
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(8.0)
                .radius(10.0)
                .fill(p.panel)
                .border(
                    1.0,
                    if is_failed {
                        p.danger.alpha(0.35)
                    } else {
                        p.border_subtle
                    },
                )
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .child(
                            hint(
                                if is_failed {
                                    s.tr("失败原因", "Failure reason")
                                } else {
                                    s.tr("子任务结论", "Summary")
                                },
                                if is_failed { p.danger } else { p.fg_muted },
                            )
                            .grow(1.0),
                        )
                        .child(
                            el().px(7.0)
                                .py(2.0)
                                .radius(6.0)
                                .fill(p.elevated)
                                .hover_fill(p.hover)
                                .on_press(move |_: &mut DesktopState, tx: &mut Tx| {
                                    tx.copy(copy_summary.clone());
                                })
                                .child(hint(s.tr("复制", "Copy"), p.fg_secondary)),
                        ),
                )
                .child(
                    text(selected.summary.clone())
                        .key(format!("subagent-summary-{}", selected.subagent_id))
                        .font(style_sm)
                        .color(if is_failed { p.danger } else { p.fg_primary })
                        .wrap_anywhere(),
                ),
        );
    }

    if selected.staged_patches > 0 {
        detail = detail.child(
            row()
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(8.0)
                .center_y()
                .radius(10.0)
                .fill(p.panel)
                .border(1.0, p.border_subtle)
                .child(
                    small(
                        if s.locale == Locale::ZhCn {
                            format!("产出 {} 个待审补丁", selected.staged_patches)
                        } else {
                            format!("{} pending patches", selected.staged_patches)
                        },
                        p.fg_primary,
                    )
                    .grow(1.0),
                )
                .child(
                    el().key(format!("subagent-review-{}", selected.subagent_id))
                        .px(10.0)
                        .py(4.0)
                        .radius(8.0)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .hover_fill(p.hover)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.execute_command("agent.review_drawer", None);
                        })
                        .child(small(s.tr("审阅", "Review"), p.fg_primary)),
                ),
        );
    }

    let _ = style_xs;
    root.child(detail)
}

pub(super) fn streaming_block(
    s: &DesktopState,
    p: &Palette,
    rendered_markdown: Option<El>,
    style_xs: TextStyle,
    code_style: TextStyle,
) -> El {
    // 对齐原型 v4：无重复 Harnix 头像头；顺着时间线渲染：
    // 1. 工具步骤与内联命令块
    // 2. 流式 Markdown 正文
    // 3. 始终沉底的 5 行自动滚底思考区 + 最新执行状态行
    let mut streaming_card = col().key("agent-streaming-card").w_full().gap(10.0);

    let running_bg_procs: Vec<_> = s
        .agent_status
        .as_ref()
        .map(|st| {
            st.background_procs
                .iter()
                .filter(|proc_info| proc_info.running)
                .take(4)
                .collect()
        })
        .unwrap_or_default();
    let has_activity = !s.agent_pending_tool_cards.is_empty()
        || (s.agent_running && !s.agent_active_tool_output.is_empty())
        || !running_bg_procs.is_empty();

    if has_activity {
        let open = !s.streaming_activity_collapsed;
        let summary = activity_summary_from_cards(
            s,
            &s.agent_pending_tool_cards,
            !s.agent_streaming_reasoning.is_empty(),
        );
        let has_alert = s.agent_pending_tool_cards.iter().any(|c| {
            matches!(
                c.status_kind(),
                ToolStatusKind::Error | ToolStatusKind::Pending
            )
        });
        let mut activity = col().key("stream-activity-wrap").w_full().gap(6.0).child(
            row()
                .key("stream-activity-toggle")
                .px(2.0)
                .py(2.0)
                .gap(5.0)
                .center_y()
                .radius(6.0)
                .hover_fill(p.hover)
                .press_fill(p.press)
                .on_press(|s: &mut DesktopState| {
                    s.streaming_activity_collapsed = !s.streaming_activity_collapsed;
                })
                .child(
                    text(summary)
                        .font(ui_text(12.5, 400., 18.))
                        .color(if has_alert { p.advisor } else { p.fg_muted })
                        .truncate()
                        .shrink(),
                )
                .child(glyph(
                    if open {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    p.fg_muted,
                )),
        );

        if open {
            let mut body = col().w_full().gap(8.0);
            if !s.agent_pending_tool_cards.is_empty() {
                let groups = group_tool_cards(&s.agent_pending_tool_cards);
                let visible_tail = 3usize;
                let hidden_count = if s.streaming_early_tools_expanded {
                    0
                } else {
                    groups.len().saturating_sub(visible_tail)
                };
                let mut tools_col = col().key("agent-streaming-tools").w_full().gap(4.0);
                if hidden_count > 0 {
                    tools_col = tools_col.child(
                        row()
                            .key("stream-tools-expand-early")
                            .px(2.0)
                            .py(2.0)
                            .gap(5.0)
                            .center_y()
                            .radius(6.0)
                            .hover_fill(p.hover)
                            .on_press(|s: &mut DesktopState| {
                                s.streaming_early_tools_expanded = true;
                            })
                            .child(hint(
                                if s.locale == Locale::ZhCn {
                                    format!("已折叠 {hidden_count} 项早期步骤")
                                } else {
                                    format!("{hidden_count} earlier steps")
                                },
                                p.fg_muted,
                            ))
                            .child(glyph(&icons::CHEVRON_RIGHT, p.fg_muted)),
                    );
                }
                for group in groups.into_iter().skip(hidden_count) {
                    match group {
                        ActivityItem::ExploreGroup(indices) => {
                            tools_col = tools_col.child(render_explore_group(
                                s,
                                p,
                                None,
                                &indices,
                                &s.agent_pending_tool_cards,
                                style_xs,
                                code_style,
                            ));
                        }
                        ActivityItem::PollGroup { indices, .. } => {
                            tools_col = tools_col.child(render_poll_group(
                                s,
                                p,
                                None,
                                &indices,
                                &s.agent_pending_tool_cards,
                                style_xs,
                                code_style,
                            ));
                        }
                        ActivityItem::Single(c_idx) => {
                            if let Some(tc) = s.agent_pending_tool_cards.get(c_idx) {
                                tools_col = tools_col.child(render_tool_card_row(
                                    s, p, None, c_idx, tc, style_xs, code_style,
                                ));
                            }
                        }
                    }
                }
                body = body.child(tools_col);
            }
            if !running_bg_procs.is_empty() {
                let mut bg_col = col().key("agent-bg-procs-bar").w_full().gap(6.0);
                for proc_info in &running_bg_procs {
                    let bg_id = proc_info.bg_id.clone();
                    let elapsed_secs = proc_info.elapsed_ms / 1000;
                    let cmd_text = format!("$ {}", proc_info.command_preview);
                    let copy_cmd = proc_info.command_preview.clone();
                    let mut cmd_row = row()
                        .key(format!("agent-bg-proc-{bg_id}"))
                        .w_full()
                        .px(12.0)
                        .py(9.0)
                        .gap(8.0)
                        .center_y()
                        .radius(10.0)
                        .fill(p.panel)
                        .border(1.0, p.accent.alpha(0.45))
                        .child(glyph(&icons::TERMINAL, p.fg_muted))
                        .child(
                            text(cmd_text)
                                .font(ui_text(12., 400., 18.).mono())
                                .color(p.fg_primary)
                                .truncate()
                                .grow(1.0)
                                .shrink(),
                        )
                        .child(
                            el().px(7.0)
                                .py(2.0)
                                .radius(999.0)
                                .fill(p.accent_soft)
                                .child(
                                    text(if s.locale == Locale::ZhCn {
                                        format!("运行中 · {elapsed_secs}s")
                                    } else {
                                        format!("Running · {elapsed_secs}s")
                                    })
                                    .font(ui_text(11., 400., 15.).mono())
                                    .color(p.accent),
                                ),
                        )
                        .child(
                            el().px(6.0)
                                .py(2.0)
                                .radius(6.0)
                                .hover_fill(p.hover)
                                .on_press(move |_: &mut DesktopState, tx: &mut Tx| {
                                    tx.copy(copy_cmd.clone());
                                })
                                .child(hint(s.tr("复制", "Copy"), p.fg_muted)),
                        );
                    if s.whole_workspace() {
                        let stop_id = bg_id.clone();
                        cmd_row = cmd_row.child(
                            el().key(format!("agent-bg-proc-stop-{bg_id}"))
                                .px(8.0)
                                .py(2.0)
                                .radius(6.0)
                                .fill(p.elevated)
                                .hover_fill(p.danger.alpha(0.16))
                                .on_press(move |s: &mut DesktopState| {
                                    s.trigger_stop_bg_proc(stop_id.clone());
                                })
                                .child(hint(s.tr("停止", "Stop"), p.danger)),
                        );
                    }
                    bg_col = bg_col.child(cmd_row);
                }
                body = body.child(bg_col);
            }
            if s.agent_running && !s.agent_active_tool_output.is_empty() {
                body = body.child(
                    col()
                        .key("agent-live-tool-output")
                        .w_full()
                        .px(12.0)
                        .py(9.0)
                        .gap(4.0)
                        .radius(10.0)
                        .fill(p.panel)
                        .border(1.0, p.border_subtle)
                        .max_h(160.0)
                        .scroll(ScrollSpec { stick_bottom: true })
                        .child(
                            text(s.agent_active_tool_output.clone())
                                .font(ui_text(12., 400., 18.).mono())
                                .color(p.fg_secondary)
                                .wrap_anywhere(),
                        ),
                );
            }
            activity = activity.child(
                row()
                    .w_full()
                    .pl(4.0)
                    .gap(10.0)
                    .child(el().w(1.0).h_full().fill(p.border_subtle.alpha(0.7)))
                    .child(body.grow(1.0).min_w(0.0)),
            );
        }
        streaming_card = streaming_card.child(activity);
    }

    // 流式正文直接复用 render_agent_markdown，结束瞬间零样式跳变
    if let Some(md_el) = rendered_markdown {
        streaming_card = streaming_card.child(md_el);
    }

    // 实时思考过程 + 底部状态行：严格沉底（对齐 Codex 与原型 v4）
    if !s.agent_streaming_reasoning.is_empty() {
        streaming_card = streaming_card.child(
            row()
                .key("agent-streaming-thinking")
                .w_full()
                .gap(10.0)
                .child(el().w(2.0).h_full().fill(p.border_subtle))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .max_h(95.0)
                        .scroll(ScrollSpec { stick_bottom: true })
                        .child(
                            text(s.agent_streaming_reasoning.clone())
                                .font(ui_text(12.5, 400., 19.))
                                .color(p.fg_muted)
                                .wrap_anywhere(),
                        ),
                ),
        );
    }

    if s.agent_running {
        let step_prefix = if s.agent_current_step > 0 {
            format!("{} {} · ", s.tr("步骤", "Step"), s.agent_current_step)
        } else {
            String::new()
        };
        let status_label = if !s.agent_active_tool_label.is_empty() {
            format!("{step_prefix}{}", s.agent_active_tool_label)
        } else if s.agent_pending_tool_cards.is_empty() {
            format!("{step_prefix}{}", s.tr("正在思考…", "Thinking…"))
        } else {
            format!(
                "{step_prefix}{} · {} {}",
                s.tr("执行中", "Working"),
                s.agent_pending_tool_cards.len(),
                s.tr("步已完成", "steps done")
            )
        };
        streaming_card = streaming_card.child(
            row()
                .key("agent-live-status-row")
                .w_full()
                .pt(2.0)
                .gap(7.0)
                .center_y()
                .child(dot(p.accent))
                .child(
                    text(status_label)
                        .font(ui_text(12.5, 400., 18.))
                        .color(p.fg_secondary)
                        .truncate()
                        .grow(1.0)
                        .shrink(),
                ),
        );
    }

    streaming_card
}

pub(super) fn plan_dock(s: &DesktopState, p: &Palette, style_xs: TextStyle) -> Option<El> {
    if s.agent_plan.is_empty() {
        return None;
    }
    let done = s
        .agent_plan
        .iter()
        .filter(|step| step.status == "completed")
        .count();
    let total = s.agent_plan.len();
    let active_step = s
        .agent_plan
        .iter()
        .find(|step| step.status == "in_progress")
        .or_else(|| s.agent_plan.iter().find(|step| step.status == "failed"));
    let needs_plan_approval = !s.agent_running && s.agent_exec_mode == "plan";
    let default_collapsed = done == total && !needs_plan_approval;
    let collapsed = s.agent_plan_collapsed.unwrap_or(default_collapsed);

    let mut header = row()
        .key("agent-plan-toggle")
        .w_full()
        .center_y()
        .gap(6.0)
        .radius(p.tokens.layout.radius_sm)
        .hover_fill(p.hover)
        .on_press(move |s: &mut DesktopState| {
            s.agent_plan_collapsed = Some(!collapsed);
        })
        .child(glyph(
            if collapsed {
                &icons::CHEVRON_RIGHT
            } else {
                &icons::CHEVRON_DOWN
            },
            p.fg_muted,
        ))
        .child(
            text(format!(
                "{} ({done}/{total})",
                s.tr("任务计划", "Task plan")
            ))
            .font(style_xs)
            .color(p.fg_primary),
        );
    if collapsed && let Some(cur) = active_step {
        header = header.child(
            hint(format!("· {}", cur.title), p.fg_secondary)
                .truncate()
                .grow(1.0)
                .shrink(),
        );
    } else {
        header = header.child(el().grow(1.0));
    }
    header = header.child(
        el().w(74.).h(4.).radius(2.).fill(p.elevated).child(
            el().h(4.)
                .w(if total > 0 {
                    74. * (done as f32 / total as f32)
                } else {
                    0.
                })
                .radius(2.)
                .fill(if done == total { p.safe } else { p.accent }),
        ),
    );

    let mut plan_card = col()
        .key("agent-plan-card")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .radius(p.tokens.layout.radius_md)
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .child(header);

    if !collapsed {
        let mut steps_col = col().w_full().gap(4.0);
        for (idx, step) in s.agent_plan.iter().enumerate() {
            let (mark, col_ref) = match step.status.as_str() {
                "completed" => ("✓", p.safe),
                "in_progress" => ("●", p.accent),
                "failed" => ("!", p.danger),
                _ => ("○", p.fg_muted),
            };
            let label = if step.note.is_empty() {
                step.title.clone()
            } else {
                format!("{} · {}", step.title, step.note)
            };
            steps_col = steps_col.child(
                row()
                    .key(format!("agent-plan-step-{idx}"))
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(text(mark).font(style_xs).color(col_ref))
                    .child(
                        text(label)
                            .font(style_xs)
                            .color(if step.status == "in_progress" {
                                p.fg_primary
                            } else {
                                p.fg_secondary
                            })
                            .wrap_anywhere(),
                    ),
            );
        }
        plan_card = plan_card.child(steps_col);
    }

    if needs_plan_approval {
        plan_card = plan_card.child(
            row()
                .key("agent-plan-approve-bar")
                .w_full()
                .pt(2.0)
                .gap(8.0)
                .center_y()
                .child(
                    el().key("plan-approve-execute-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.blue)
                        .hover_fill(c(p.tokens.colors.action.primary_hover))
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.approve_plan_and_run("execute");
                        })
                        .child(
                            text(s.tr("按方案执行", "Approve & execute"))
                                .font(style_xs)
                                .color(Color::WHITE),
                        ),
                )
                .child(
                    el().key("plan-approve-advisor-btn")
                        .px(10.0)
                        .py(5.0)
                        .radius(p.tokens.layout.radius_sm)
                        .fill(p.elevated)
                        .border(1.0, p.border_subtle)
                        .hover_fill(p.hover)
                        .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                            s.approve_plan_and_run("advisor");
                        })
                        .child(
                            text(s.tr("生成待审补丁", "Propose patches"))
                                .font(style_xs)
                                .color(p.fg_primary),
                        ),
                ),
        );
    }

    Some(plan_card)
}

pub(super) fn verify_summary(
    s: &DesktopState,
    p: &Palette,
    idx: usize,
    item: &AgentTimelineEntry,
) -> Option<El> {
    if item.modified_files.is_empty()
        && (item.verification_status.is_empty() || item.verification_status == "none")
    {
        return None;
    }
    let (status_label, status_color) = match item.verification_status.as_str() {
        "verified" => (s.tr("已通过检查", "Checks passed"), p.safe),
        "failed" => (s.tr("检查失败", "Checks failed"), p.danger),
        "unverified" => (
            s.tr("仍有改动未验证", "Changes not fully verified"),
            p.advisor,
        ),
        _ => ("", p.fg_muted),
    };
    let expanded_all = s.expanded_modified_files.contains(&idx);
    let mut header = row().w_full().gap(8.0).center_y();
    if !item.modified_files.is_empty() {
        header = header.child(
            text(if s.locale == Locale::ZhCn {
                format!("已改 {} 个文件", item.modified_files.len())
            } else {
                format!(
                    "{} file{} changed",
                    item.modified_files.len(),
                    if item.modified_files.len() == 1 {
                        ""
                    } else {
                        "s"
                    }
                )
            })
            .font(ui_text(13., 500., 18.))
            .color(p.fg_primary),
        );
    }
    if !status_label.is_empty() {
        header = header.child(small(status_label, status_color));
    }
    if !item.last_verification_command.is_empty() {
        header = header.child(
            hint(item.last_verification_command.clone(), p.fg_muted)
                .truncate()
                .shrink(),
        );
    }
    header = header.child(el().grow(1.0));
    if !item.modified_files.is_empty() {
        header = header.child(
            row()
                .key(format!("turn-review-btn-{idx}"))
                .px(9.0)
                .py(4.0)
                .gap(5.0)
                .center_y()
                .radius(8.0)
                .fill(p.elevated)
                .border(1.0, p.border_subtle)
                .hover_fill(p.hover)
                .on_press(|s: &mut DesktopState, _tx: &mut Tx| {
                    s.execute_command("agent.review_drawer", None);
                })
                .child(glyph(&icons::DIFF, p.fg_secondary))
                .child(small(s.tr("审阅", "Review"), p.fg_primary)),
        );
    }

    let mut card = col()
        .key(format!("turn-verify-summary-{idx}"))
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .radius(12.0)
        .fill(p.panel)
        .border(1.0, p.border_subtle)
        .child(header);

    if !item.modified_files.is_empty() {
        let mut files_row = row().w_full().gap(6.0).center_y().flex_wrap();
        let limit = if expanded_all {
            item.modified_files.len()
        } else {
            3
        };
        for (f_idx, rel) in item.modified_files.iter().take(limit).enumerate() {
            let rel_click = rel.clone();
            let display_name = Path::new(rel)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            files_row = files_row.child(
                row()
                    .key(format!("turn-file-{idx}-{f_idx}"))
                    .px(7.0)
                    .py(3.0)
                    .gap(5.0)
                    .center_y()
                    .radius(6.0)
                    .hover_fill(p.hover)
                    .help(rel.clone())
                    .on_press(move |s: &mut DesktopState| s.open_workspace_rel(&rel_click))
                    .child(glyph(&icons::FILE_CODE, p.fg_muted))
                    .child(small(display_name, p.accent)),
            );
        }
        if item.modified_files.len() > 3 {
            let extra = item.modified_files.len() - 3;
            let toggle_text = if expanded_all {
                s.tr("收起", "Collapse").to_string()
            } else {
                format!("+{extra} ▾")
            };
            files_row = files_row.child(
                el().key(format!("turn-files-more-{idx}"))
                    .px(7.0)
                    .py(3.0)
                    .radius(6.0)
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut DesktopState| {
                        if !s.expanded_modified_files.remove(&idx) {
                            s.expanded_modified_files.insert(idx);
                        }
                    })
                    .child(hint(toggle_text, p.fg_muted)),
            );
        }
        card = card.child(files_row);
    }

    Some(card)
}
