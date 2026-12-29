//! Harnix L2 插件内部 Rust SDK（仅用于工作区内部构建，`publish = false`）。
//!
//! 定义与 `harnix:plugin@1.0.0` WIT 契约完全对应的纯 Rust 数据结构与 `HarnixPlugin` trait。
//! 本 crate 不依赖 `wasmtime`、网络或 UI 框架，保持 `unsafe_code = "forbid"`。

use harnix_plugin::ui::{UiValidationError, parse_snapshot_json};
use serde::{Deserialize, Serialize};

/// 与 `harnix:plugin@1.0.0` 对应的原始 WIT 契约文本。
pub const WIT_CONTRACT: &str = include_str!("../../harnix-plugin/wit/plugin.wit");

/// WIT `types.kv`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kv {
    pub key: String,
    pub value: String,
}

/// WIT `types.file-slice`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSlice {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub content: String,
}

/// WIT `types.tool-call`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
    pub arguments_json: String,
    pub call_id: String,
}

/// WIT `types.tool-output`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    pub ui_card_json: Option<String>,
}

impl ToolOutput {
    /// 构造成功的纯文本工具输出。
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            ui_card_json: None,
        }
    }

    /// 构造失败的工具输出。
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: message.into(),
            is_error: true,
            ui_card_json: None,
        }
    }

    /// 附带经过 `harnix_plugin::ui::parse_snapshot_json` 校验的声明式结果卡片。
    pub fn with_ui_card(mut self, card_json: impl Into<String>) -> Result<Self, UiValidationError> {
        let raw = card_json.into();
        let _ = parse_snapshot_json(&raw)?;
        self.ui_card_json = Some(raw);
        Ok(self)
    }
}

/// WIT `types.hook-event`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEvent {
    pub kind: String,
    pub payload_json: String,
}

/// WIT `types.hook-decision`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDecision {
    pub decision: String,
    pub reason: Option<String>,
    pub updated_input_json: Option<String>,
    pub additional_context: Option<String>,
}

impl HookDecision {
    pub fn allow() -> Self {
        Self {
            decision: "allow".into(),
            reason: None,
            updated_input_json: None,
            additional_context: None,
        }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            decision: "deny".into(),
            reason: Some(reason.into()),
            updated_input_json: None,
            additional_context: None,
        }
    }

    pub fn ask(reason: impl Into<String>) -> Self {
        Self {
            decision: "ask".into(),
            reason: Some(reason.into()),
            updated_input_json: None,
            additional_context: None,
        }
    }
}

/// WIT `types.host-event`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEvent {
    pub kind: String,
    pub timestamp_ms: u64,
    pub payload_json: String,
}

/// WIT `types.ui-action`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiActionPayload {
    pub view_id: String,
    pub revision: u64,
    pub request_id: String,
    pub action_id: String,
    pub form_values: Vec<Kv>,
    pub selected_ids: Vec<String>,
}

/// 内部 Rust 插件实现的统一接口（对应 `full-plugin` world）。
pub trait HarnixPlugin {
    fn activate(&mut self) -> Result<(), String>;
    fn deactivate(&mut self);

    fn invoke_tool(&mut self, _req: ToolCall) -> Result<ToolOutput, String> {
        Err("plugin does not implement tools".into())
    }

    fn run_command(&mut self, _cmd_id: String, _args_json: String) -> Result<String, String> {
        Err("plugin does not implement commands".into())
    }

    fn resolve_context(&mut self, _query: String) -> Result<String, String> {
        Err("plugin does not implement context".into())
    }

    fn on_hook(&mut self, _ev: HookEvent) -> Result<HookDecision, String> {
        Ok(HookDecision::allow())
    }

    fn on_events_batch(&mut self, _batch: Vec<HostEvent>) {}

    fn on_ui_action(&mut self, _act: UiActionPayload) -> Result<(), String> {
        Err("plugin does not implement views".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SamplePlugin;

    impl HarnixPlugin for SamplePlugin {
        fn activate(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn deactivate(&mut self) {}
        fn invoke_tool(&mut self, req: ToolCall) -> Result<ToolOutput, String> {
            Ok(ToolOutput::ok(format!("ran {}", req.name)))
        }
    }

    #[test]
    fn sdk_contract_and_helpers_work() {
        assert!(WIT_CONTRACT.contains("package harnix:plugin@1.0.0;"));
        let mut p = SamplePlugin;
        p.activate().unwrap();
        let out = p
            .invoke_tool(ToolCall {
                name: "echo".into(),
                arguments_json: "{}".into(),
                call_id: "c1".into(),
            })
            .unwrap();
        assert_eq!(out.content, "ran echo");
        assert!(!out.is_error);
        assert!(ToolOutput::ok("x").with_ui_card("not-json").is_err());
        assert_eq!(HookDecision::deny("no").decision, "deny");
    }
}
