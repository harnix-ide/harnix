//! 服务端插件核验、导入预览、存储、实例管理与访问控制入口。

use std::fmt;
use std::path::PathBuf;

use self::verify::VerifyError;

pub mod import;
pub mod rpc;
pub mod verify;

/// 服务端构造的插件操作上下文（全部身份由已鉴权连接和工作区控制器提供）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    pub user_id: String,
    pub client_id: u64,
    pub workspace_root: PathBuf,
    pub catalog_revision: u64,
    pub control_generation: u64,
}

/// 服务端插件子系统统一结构化错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginError {
    pub code: String,
    pub message: String,
}

impl PluginError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for PluginError {}

impl From<VerifyError> for PluginError {
    fn from(err: VerifyError) -> Self {
        Self {
            code: err.code,
            message: err.message,
        }
    }
}
