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
            let joined = std::iter::once(program)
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
                .join(" ");
            if tool == "proc_start" {
                format!("proc_start {joined}").trim_end().to_owned()
            } else {
                joined
            }
        } else if tool == "proc_poll" || tool == "proc_stop" {
            let bg_id = args["bg_id"].as_str().unwrap_or_default();
            format!("{tool} {bg_id}").trim_end().to_owned()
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
        let status = if let Some(code) = record["exit_code"].as_i64() {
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
        Self {
            title: format!("{short} · {status}"),
            detail: format!("{params}\n{backend} {status}\n\n{output}"),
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
}
