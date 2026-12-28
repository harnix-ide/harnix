//! Harnix 桌面客户端核心库模块导出，供二进制入口与端到端集成测试复用。

pub mod client;
pub mod ime;
pub mod launch;
pub mod plugin_cli;
pub mod remote;
pub mod sftp;
pub mod ui;

#[cfg(all(test, unix))]
#[path = "../tests/support/ssh.rs"]
mod test_ssh;
