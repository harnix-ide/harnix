//! Harnix 工作区文件树、中英双语资源表、命令注册表、键位映射与 L1 内部模块宿主。

pub mod commands;
pub mod config;
pub mod i18n;
pub mod keymap;
pub mod modules;
pub mod tree;

pub use commands::{
    CommandExecutionSide, CommandOwner, CommandRegistry, CommandSpec, DynamicCommand,
    DynamicCommands,
};
pub use config::{
    AgentConfig, ConfigDiagnostic, ConfigLayer, EditorConfig, HarnixConfig, LspConfig,
    RemoteConfig, ResolvedConfig, SearchConfig, TerminalConfig, ThemeConfig, WorkspaceTrustConfig,
    load_resolved_config, save_user_agent_config, save_workspace_trust,
};
pub use i18n::{Locale, TextKey, t};
pub use keymap::{KeyChord, KeyCode, KeyConflictInfo, Keymap, Modifiers, parse_key_chord};
pub use modules::{L1Module, ModuleHost, WordStatsModule};
pub use tree::{TreeRow, WorkspaceTree};
