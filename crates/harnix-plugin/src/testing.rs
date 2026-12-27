//! 无界面测试宿主 `MockPluginHost`：可注入时间、写许可覆盖并只记录实际放行的宿主调用。

use crate::capability::{Action, CallContext, Decision, decide_with_reason};
use crate::lifecycle::InstanceRef;

/// 已放行并被记录的一次模拟宿主调用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCall {
    pub timestamp_ms: u64,
    pub instance: InstanceRef,
    pub resource: String,
    pub action: String,
    pub target: String,
}

/// 用于无头验收与单元测试的纯内存模拟宿主。
#[derive(Debug, Default, Clone)]
pub struct MockPluginHost {
    pub now_ms: u64,
    /// 可选覆盖上下文中的 `has_write_control`（用于演练许可变化）。
    pub write_permit_override: Option<bool>,
    pub calls: Vec<RecordedCall>,
    pub denied_reasons: Vec<String>,
}

impl MockPluginHost {
    pub fn new(now_ms: u64) -> Self {
        Self {
            now_ms,
            write_permit_override: None,
            calls: Vec::new(),
            denied_reasons: Vec::new(),
        }
    }

    /// 演练一次宿主动作调用：严格经 `decide_with_reason` 裁决，仅 `Allow` 时计入 `calls`。
    pub fn call(&mut self, ctx: &CallContext, action: &Action) -> Decision {
        let effective = if let Some(permit) = self.write_permit_override {
            let mut cloned = ctx.clone();
            cloned.has_write_control = permit;
            cloned
        } else {
            ctx.clone()
        };
        let (decision, reason) = decide_with_reason(&effective, action);
        match decision {
            Decision::Allow => {
                self.calls.push(RecordedCall {
                    timestamp_ms: self.now_ms,
                    instance: effective.target_instance,
                    resource: action.resource.clone(),
                    action: action.action.clone(),
                    target: action.target.clone(),
                });
            }
            Decision::Deny => {
                self.denied_reasons.push(reason.to_string());
            }
            Decision::Ask => {}
        }
        decision
    }
}
