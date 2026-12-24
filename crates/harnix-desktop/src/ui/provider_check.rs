use super::*;
use harnix_protocol::{ProviderCheckReq, ProviderCheckResp};

#[derive(Default)]
pub(super) struct Check {
    id: u64,
    pending: bool,
    result: Option<ProviderCheckResp>,
}

impl Check {
    pub(super) fn reset(&mut self) {
        self.id += 1;
        self.pending = false;
        self.result = None;
    }

    pub(super) fn receive(&mut self, id: u64, response: ProviderCheckResp) {
        if self.id == id && self.pending {
            self.pending = false;
            self.result = Some(response);
        }
    }
}

impl DesktopState {
    fn check_model(&mut self, tx: &mut Tx) {
        if self.provider_check.pending || !self.snapshot.connected || self.snapshot.sftp_only {
            return;
        }
        self.blur_text_inputs(Some(tx));
        self.provider_check.reset();
        let target_provider = if self.settings_open
            && !self.settings_editing_provider.trim().is_empty()
            && self.settings_editing_provider != "auto"
        {
            self.settings_editing_provider.clone()
        } else {
            self.agent_provider.clone()
        };
        let req = ProviderCheckReq {
            provider: target_provider.clone(),
            model: self.agent_model_input.text.trim().into(),
            base_url: self.agent_base_url_input.text.trim().into(),
            api_key: self.agent_api_key_input.text.trim().into(),
            egress_mode: self.agent_egress_mode.clone(),
            saved_connection_id: String::new(),
            provider_kind: target_provider.clone(),
        };
        if let Some(client) = &self.client
            && client.check_provider(self.provider_check.id, req)
        {
            self.provider_check.pending = true;
        } else {
            self.provider_check.result = Some(ProviderCheckResp {
                ok: false,
                message: self
                    .tr("服务端已断开，请重新连接", "Reconnect to the server")
                    .into(),
            });
        }
    }
}

pub(super) fn view(s: &DesktopState, p: &Palette, xs: TextStyle, med: TextStyle) -> El {
    let check = &s.provider_check;
    let title = if check.pending {
        s.tr("正在等待模型回复…", "Waiting for response…")
    } else {
        s.tr("测试连接", "Test connection")
    };
    let label = if check.pending {
        s.tr("测试中…", "Testing…")
    } else {
        s.tr("发送测试消息", "Send test")
    };
    let mut panel = col().w_full().gap(4.).child(setting_row(
        "provider-check", title,
        s.tr("发送一条固定短消息，可能产生少量费用。不发送项目内容或保存配置。",
            "Sends one short message. Charges may apply. No project data is sent and settings stay unchanged."),
        el().key("provider-check-btn").px(12.).py(6.).radius(p.tokens.layout.radius_sm)
            .fill(p.elevated).border(1., p.border_subtle)
            .disabled(check.pending || !s.snapshot.connected || s.snapshot.sftp_only)
            .on_press(DesktopState::check_model)
            .child(small(label, p.fg_primary)),
        true, p, xs, med,
    ));
    if let Some(resp) = &check.result {
        panel = panel.child(
            el().w_full().px(16.).pb(12.).child(
                text(resp.message.clone())
                    .key("provider-check-result")
                    .w_full()
                    .wrap_anywhere()
                    .font(med)
                    .color(if resp.ok { p.safe } else { p.danger }),
            ),
        );
    }
    panel
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_provider_response_cannot_mark_new_settings_as_verified() {
        let mut s = DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
        s.agent_provider = "openai".into();
        s.provider_check.pending = true;
        s.agent_api_key_input = TextEdit::new("old-credential").secure();
        s.select_cloud_preset("deepseek");
        assert!(s.agent_api_key_input.text.is_empty());
        assert!(s.agent_api_key_input.is_secure());
        assert!(!s.provider_check.pending);
        s.handle_client_event(ClientEvent::ProviderChecked(
            0,
            ProviderCheckResp {
                ok: true,
                message: "old".into(),
            },
        ));
        assert!(s.provider_check.result.is_none());
    }
}
