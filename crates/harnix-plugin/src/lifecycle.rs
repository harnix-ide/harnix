//! 插件实例身份与生命周期状态机（区分安装与工作区启用，拒绝过期实例事件）。

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::resolve::PackageRef;

/// 工作区内单次启用的不可变实例身份。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct InstanceRef {
    pub workspace: String,
    pub plugin_id: String,
    pub instance_id: String,
    pub generation: u64,
}

/// 插件实例生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum State {
    Installed,
    Loaded,
    Active,
    Suspended,
    Faulted,
}

/// 单个工作区内的插件实例快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    pub reference: InstanceRef,
    pub package: PackageRef,
    pub state: State,
    pub declarative_only: bool,
}

/// 生命周期状态转换事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Enable(InstanceRef),
    Activate(InstanceRef),
    Disable(InstanceRef),
    Suspend(InstanceRef),
    Fault(InstanceRef),
    Recover(InstanceRef),
}

/// 非法状态转换或过期实例事件错误。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionError {
    pub code: String,
    pub message: String,
}

impl TransitionError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for TransitionError {}

/// 按纯状态机规则推进插件实例状态；任何过期代次或非法切换均拒绝。
pub fn transition(current: &Instance, event: Event) -> Result<Instance, TransitionError> {
    let mut next = current.clone();
    match event {
        Event::Enable(new_ref) => {
            if !matches!(
                current.state,
                State::Installed | State::Suspended | State::Faulted
            ) {
                return Err(TransitionError::new(
                    "INVALID_TRANSITION",
                    format!("当前状态 {:?} 不能直接执行 Enable", current.state),
                ));
            }
            if new_ref.workspace != current.reference.workspace
                || new_ref.plugin_id != current.reference.plugin_id
            {
                return Err(TransitionError::new(
                    "INSTANCE_MISMATCH",
                    "启用事件的工作区或插件 ID 与目标实例不一致",
                ));
            }
            if new_ref.generation < current.reference.generation {
                return Err(TransitionError::new(
                    "STALE_INSTANCE",
                    "新实例代次不能回退到旧代次",
                ));
            }
            next.reference = new_ref;
            next.state = State::Loaded;
            Ok(next)
        }
        Event::Activate(target) => {
            ensure_same_instance(&current.reference, &target)?;
            if current.declarative_only {
                return Err(TransitionError::new(
                    "DECLARATIVE_ONLY",
                    "纯声明插件包停留在 Loaded 状态即可，不能激活外部运行时",
                ));
            }
            if current.state != State::Loaded {
                return Err(TransitionError::new(
                    "INVALID_TRANSITION",
                    format!("仅 Loaded 状态可激活运行时，当前为 {:?}", current.state),
                ));
            }
            next.state = State::Active;
            Ok(next)
        }
        Event::Disable(target) => {
            ensure_same_instance(&current.reference, &target)?;
            if current.state == State::Installed {
                return Err(TransitionError::new(
                    "ALREADY_DISABLED",
                    "插件实例已处于停用（Installed）状态",
                ));
            }
            next.state = State::Installed;
            Ok(next)
        }
        Event::Suspend(target) => {
            ensure_same_instance(&current.reference, &target)?;
            if current.state == State::Installed {
                return Err(TransitionError::new(
                    "INVALID_TRANSITION",
                    "未启用的插件不能转入 Suspended",
                ));
            }
            next.state = State::Suspended;
            Ok(next)
        }
        Event::Fault(target) => {
            ensure_same_instance(&current.reference, &target)?;
            if !matches!(current.state, State::Loaded | State::Active) {
                return Err(TransitionError::new(
                    "INVALID_TRANSITION",
                    format!("当前状态 {:?} 不能转入 Faulted", current.state),
                ));
            }
            next.state = State::Faulted;
            Ok(next)
        }
        Event::Recover(new_ref) => {
            if !matches!(current.state, State::Suspended | State::Faulted) {
                return Err(TransitionError::new(
                    "INVALID_TRANSITION",
                    format!("当前状态 {:?} 无需恢复", current.state),
                ));
            }
            if new_ref.workspace != current.reference.workspace
                || new_ref.plugin_id != current.reference.plugin_id
                || new_ref.generation <= current.reference.generation
            {
                return Err(TransitionError::new(
                    "STALE_INSTANCE",
                    "恢复事件必须使用同工作区、同插件且更高代次的新实例身份",
                ));
            }
            next.reference = new_ref;
            next.state = State::Loaded;
            Ok(next)
        }
    }
}

fn ensure_same_instance(
    current: &InstanceRef,
    target: &InstanceRef,
) -> Result<(), TransitionError> {
    if current != target {
        return Err(TransitionError::new(
            "STALE_INSTANCE",
            format!(
                "事件实例 ({}@g{}) 与当前活跃实例 ({}@g{}) 不一致",
                target.instance_id, target.generation, current.instance_id, current.generation
            ),
        ));
    }
    Ok(())
}
