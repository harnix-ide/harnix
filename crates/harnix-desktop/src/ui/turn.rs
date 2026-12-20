use super::*;
use harnix_protocol::{AgentSessionTurnResp, AgentStreamEvent};

#[derive(Default)]
pub(super) struct Turn {
    // 订阅流可能先于启动回执到达。只接收回执里指定的任务。
    pub early: Vec<AgentStreamEvent>,
    pub stop_requested: bool,
    prompt: Option<String>,
    interrupted: Option<String>,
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
            "task_cancelled" => "任务已停止。",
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
            tx.focus("agent-prompt-input", false);
        }
    }
}

pub(super) fn notice(s: &DesktopState, p: &Palette) -> Option<El> {
    let reason = s.turn.interrupted.as_ref()?;
    let mut panel = col().key("turn-interrupted").w_full().gap(6.).child(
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
                    .px(9.)
                    .py(5.)
                    .radius(5.)
                    .fill(p.accent_soft)
                    .disabled(occupied)
                    .on_press(DesktopState::edit_failed_prompt)
                    .child(small(label, if occupied { p.fg_muted } else { p.accent })),
            ),
        );
    }
    Some(panel)
}
