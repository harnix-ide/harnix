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
    fn build_provider_check_req(&self) -> Option<ProviderCheckReq> {
        let editor = self.connection_editor.as_ref()?;
        let editing_conn = editor
            .connection_id
            .as_deref()
            .and_then(|id| self.connection_by_id(id));
        let preset = self.agent_presets.iter().find(|p| p.id == editor.kind);
        let default_url = preset.map(|p| p.default_base_url.as_str()).unwrap_or("");
        let normalize = |url: &str| url.trim().trim_end_matches('/').to_ascii_lowercase();
        let new_effective = if editor.base_url.text.trim().is_empty() {
            default_url
        } else {
            editor.base_url.text.trim()
        };
        let can_test_saved = editing_conn.is_some_and(|conn| {
            let old_effective = if conn.base_url.trim().is_empty() {
                conn.default_base_url.as_str()
            } else {
                conn.base_url.as_str()
            };
            normalize(old_effective) == normalize(new_effective)
                && editor.api_key.text.trim().is_empty()
                && !editor.clear_key_confirm
        });
        let (saved_connection_id, provider_kind, base_url, api_key) = if can_test_saved {
            (
                editor.connection_id.clone().unwrap_or_default(),
                String::new(),
                String::new(),
                String::new(),
            )
        } else {
            (
                String::new(),
                editor.kind.trim().to_string(),
                editor.base_url.text.trim().to_string(),
                editor.api_key.text.trim().to_string(),
            )
        };
        Some(ProviderCheckReq {
            provider: String::new(),
            model: String::new(),
            base_url,
            api_key,
            egress_mode: self.agent_egress_mode.clone(),
            saved_connection_id,
            provider_kind,
        })
    }

    fn check_model(&mut self, tx: &mut Tx) {
        if self.provider_check.pending || !self.snapshot.connected || self.snapshot.sftp_only {
            return;
        }
        if self.connection_editor.is_none() {
            return;
        }
        self.blur_text_inputs(Some(tx));
        self.provider_check.reset();
        let Some(req) = self.build_provider_check_req() else {
            return;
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
        el().key("connection-test-btn").px(12.).py(6.).radius(p.tokens.layout.radius_sm)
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
    use harnix_protocol::AgentProviderConnectionProto;

    fn state_with_editor() -> DesktopState {
        let mut s = DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
        s.agent_presets = vec![AgentProviderPresetProto {
            id: "custom".into(),
            display_name: "兼容接口".into(),
            default_base_url: "https://api.example/v1".into(),
            default_model: "m1".into(),
            ..Default::default()
        }];
        s.agent_connections = vec![AgentProviderConnectionProto {
            id: "custom-1".into(),
            kind: "custom".into(),
            display_name: "主力".into(),
            base_url: "https://api.example/v1".into(),
            default_base_url: "https://api.example/v1".into(),
            has_credential: true,
            credential_source: "credentials".into(),
            ..Default::default()
        }];
        s.connection_editor = Some(ConnectionEditor {
            connection_id: Some("custom-1".into()),
            kind: "custom".into(),
            kind_locked: true,
            name: TextEdit::new("主力"),
            base_url: TextEdit::new("https://api.example/v1"),
            api_key: TextEdit::new("").secure(),
            clear_key_confirm: false,
            delete_confirm: false,
            error: String::new(),
        });
        s
    }

    #[test]
    fn saved_connection_request_ignores_editor_fields_and_uses_saved_id() {
        let s = state_with_editor();
        let req = s.build_provider_check_req().unwrap();
        assert_eq!(req.saved_connection_id, "custom-1");
        assert!(req.provider_kind.is_empty());
        assert!(req.base_url.is_empty());
        assert!(req.api_key.is_empty());
        assert!(req.provider.is_empty());
    }

    #[test]
    fn changed_url_entered_key_cleared_flag_and_new_connection_use_draft_mode() {
        let mut s = state_with_editor();
        s.connection_editor.as_mut().unwrap().base_url = TextEdit::new("https://other.example/v1");
        let req = s.build_provider_check_req().unwrap();
        assert!(req.saved_connection_id.is_empty());
        assert_eq!(req.provider_kind, "custom");
        assert_eq!(req.base_url, "https://other.example/v1");

        let mut s = state_with_editor();
        s.connection_editor.as_mut().unwrap().api_key = TextEdit::new("sk-new").secure();
        let req = s.build_provider_check_req().unwrap();
        assert!(req.saved_connection_id.is_empty());
        assert_eq!(req.api_key, "sk-new");

        let mut s = state_with_editor();
        s.connection_editor.as_mut().unwrap().clear_key_confirm = true;
        let req = s.build_provider_check_req().unwrap();
        assert!(req.saved_connection_id.is_empty());
        assert!(req.api_key.is_empty());

        let mut s = state_with_editor();
        s.connection_editor.as_mut().unwrap().connection_id = None;
        s.connection_editor.as_mut().unwrap().kind_locked = false;
        let req = s.build_provider_check_req().unwrap();
        assert!(req.saved_connection_id.is_empty());
        assert_eq!(req.provider_kind, "custom");
    }

    #[test]
    fn switching_editor_discards_pending_result_for_same_stale_response() {
        let mut s = state_with_editor();
        s.provider_check.pending = true;
        s.provider_check.id = 1;
        s.begin_new_connection();
        assert!(!s.provider_check.pending);
        s.provider_check.receive(
            1,
            ProviderCheckResp {
                ok: true,
                message: "old".into(),
            },
        );
        assert!(s.provider_check.result.is_none());
    }
}
