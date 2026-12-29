//! 插件目录同步、本地预览导入、启停应用、服务端命令调用与状态查询协议消息（v2 可选能力 `plugin_catalog_v1`）。

use prost::Message;

use super::{AgentSessionTurnReq, AgentSessionTurnResp};

/// 插件目录与调用协议能力名（在 v2 `Hello` 中按控制流协商）。
pub const FEATURE_PLUGIN_CATALOG_V1: &str = "plugin_catalog_v1";

/// 协商插件协议能力：仅在服务端启用且客户端声明了该能力时返回去重交集。
pub fn negotiate_plugins(offered: &[String], enabled: bool) -> Vec<String> {
    if !enabled {
        return Vec::new();
    }
    let mut out = Vec::new();
    for feat in offered {
        if feat == FEATURE_PLUGIN_CATALOG_V1 && !out.iter().any(|x| x == feat) {
            out.push(feat.clone());
        }
    }
    if !out.is_empty() && offered.iter().any(|f| f == FEATURE_PLUGIN_DISTRIBUTION_V1) {
        out.push(FEATURE_PLUGIN_DISTRIBUTION_V1.into())
    }
    if !out.is_empty() && offered.iter().any(|f| f == FEATURE_PLUGIN_UI_V1) {
        out.push(FEATURE_PLUGIN_UI_V1.into())
    }
    out
}

/// 工作区内单个插件实例的完整身份（与 `harnix_plugin::InstanceRef` 对应）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginInstance {
    #[prost(string, tag = "1")]
    pub workspace: String,
    #[prost(string, tag = "2")]
    pub plugin_id: String,
    #[prost(string, tag = "3")]
    pub instance_id: String,
    #[prost(uint64, tag = "4")]
    pub generation: u64,
}

/// 指向某项具体插件贡献的完整目标身份（全名 + 实例身份）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginTarget {
    #[prost(string, tag = "1")]
    pub full_name: String,
    #[prost(message, optional, tag = "2")]
    pub instance: Option<PluginInstance>,
}

/// 工作区插件目录版本变化通知（随已协商的 `WorkspaceAccess` 推送，不携带模板或路径）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginCatalogChanged {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(uint64, tag = "2")]
    pub revision: u64,
}

/// 工作区声明式插件 UI 视图变更通知（随已协商的 `WorkspaceAccess` 推送，33ms 合并）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginUiChanged {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(uint64, tag = "2")]
    pub revision: u64,
}

/// 插件快捷键建议传输结构。
#[derive(Clone, PartialEq, Message)]
pub struct PluginKeybindingProto {
    #[prost(string, tag = "1")]
    pub command: String,
    #[prost(string, tag = "2")]
    pub chord: String,
    #[prost(message, optional, tag = "3")]
    pub instance: Option<PluginInstance>,
    #[prost(string, tag = "4")]
    pub source_label: String,
}

/// 经服务端校验的语义主题强调色覆盖（仅传 RGBA 数值，不传本机路径）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginThemeOverlayProto {
    #[prost(bool, tag = "1")]
    pub has_accent: bool,
    #[prost(uint32, tag = "2")]
    pub accent_r: u32,
    #[prost(uint32, tag = "3")]
    pub accent_g: u32,
    #[prost(uint32, tag = "4")]
    pub accent_b: u32,
    #[prost(uint32, tag = "5")]
    pub accent_a: u32,
}

/// 经服务端校验的 Tree-sitter 高亮查询声明（仅传声明内容，不传本机路径）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginHighlightQueryProto {
    #[prost(string, tag = "1")]
    pub language: String,
    #[prost(string, tag = "2")]
    pub query_source: String,
}

/// 目录快照中的单条可见贡献项（不含命令/Skill/角色模板正文，也不含用户目录路径）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginCatalogEntryProto {
    #[prost(string, tag = "1")]
    pub full_name: String,
    /// `"command" | "skill" | "role" | "agent" | "theme" | "highlight" | "tool" | "view"`
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(string, tag = "3")]
    pub local_name: String,
    #[prost(string, tag = "4")]
    pub title: String,
    #[prost(string, tag = "5")]
    pub source_label: String,
    #[prost(message, optional, tag = "6")]
    pub instance: Option<PluginInstance>,
    /// `"client" | "server"`
    #[prost(string, tag = "7")]
    pub execution_side: String,
    #[prost(string, tag = "8")]
    pub description: String,
    #[prost(string, tag = "9")]
    pub default_key: String,
    #[prost(message, optional, tag = "10")]
    pub theme_overlay: Option<PluginThemeOverlayProto>,
    #[prost(message, optional, tag = "11")]
    pub highlight_query: Option<PluginHighlightQueryProto>,
}

/// 单个已安装插件在当前工作区中的状态摘要（隐藏宿主用户路径）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginPackageStatusProto {
    #[prost(string, tag = "1")]
    pub plugin_id: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub version: String,
    #[prost(string, tag = "4")]
    pub content_sha256: String,
    #[prost(string, tag = "5")]
    pub source_label: String,
    #[prost(bool, tag = "6")]
    pub installed: bool,
    #[prost(bool, tag = "7")]
    pub enabled: bool,
    /// `"Installed" | "Loaded" | "Active" | "Suspended" | "Faulted"`
    #[prost(string, tag = "8")]
    pub state: String,
    #[prost(string, tag = "9")]
    pub error_message: String,
    #[prost(message, optional, tag = "10")]
    pub instance: Option<PluginInstance>,
}

/// 查询当前工作区插件目录（tag 110）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginCatalogReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(uint64, optional, tag = "2")]
    pub known_revision: Option<u64>,
}

/// 工作区插件目录响应（tag 111）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginCatalogResp {
    #[prost(uint64, tag = "1")]
    pub revision: u64,
    #[prost(bool, tag = "2")]
    pub unchanged: bool,
    #[prost(message, repeated, tag = "3")]
    pub entries: Vec<PluginCatalogEntryProto>,
    #[prost(message, repeated, tag = "4")]
    pub packages: Vec<PluginPackageStatusProto>,
    #[prost(message, repeated, tag = "5")]
    pub keybindings: Vec<PluginKeybindingProto>,
}

/// 预览响应中的单条贡献摘要。
#[derive(Clone, PartialEq, Message)]
pub struct PluginPreviewContributionProto {
    #[prost(string, tag = "1")]
    pub kind: String,
    #[prost(string, tag = "2")]
    pub local_name: String,
    #[prost(string, tag = "3")]
    pub title: String,
}

/// 预览响应中的单条能力声明摘要。
#[derive(Clone, PartialEq, Message)]
pub struct PluginPreviewCapabilityProto {
    #[prost(string, tag = "1")]
    pub resource: String,
    #[prost(string, tag = "2")]
    pub action: String,
    #[prost(string, repeated, tag = "3")]
    pub scope: Vec<String>,
}

/// 预览本地插件目录（tag 112）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginPreviewReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub source_dir: String,
    #[prost(string, tag = "3")]
    pub local_proof: String,
}

/// 预览响应与一次性确认票据（tag 113）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginPreviewResp {
    #[prost(string, tag = "1")]
    pub ticket: String,
    #[prost(string, tag = "2")]
    pub source: String,
    #[prost(string, tag = "3")]
    pub version: String,
    #[prost(string, tag = "4")]
    pub digest: String,
    #[prost(message, repeated, tag = "5")]
    pub contributions: Vec<PluginPreviewContributionProto>,
    #[prost(uint64, tag = "6")]
    pub expires_ms: u64,
    #[prost(string, tag = "7")]
    pub plugin_id: String,
    #[prost(string, tag = "8")]
    pub name: String,
    #[prost(message, repeated, tag = "9")]
    pub capabilities: Vec<PluginPreviewCapabilityProto>,
    #[prost(bool, tag = "10")]
    pub runs_external_code: bool,
}

/// 已安装插件包的引用身份（仅引用，不允许请求方指定服务端信任级别）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginPackageIdentityProto {
    #[prost(string, tag = "1")]
    pub plugin_id: String,
    #[prost(string, tag = "2")]
    pub source: String,
    #[prost(string, tag = "3")]
    pub version: String,
    #[prost(string, tag = "4")]
    pub content_sha256: String,
}

/// 执行插件安装、启用、停用或取消预览（tag 114）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginApplyReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    /// `"install" | "install_enable" | "enable" | "disable" | "cancel"`
    #[prost(string, tag = "2")]
    pub action: String,
    #[prost(string, tag = "3")]
    pub ticket: String,
    #[prost(message, optional, tag = "4")]
    pub package: Option<PluginPackageIdentityProto>,
    #[prost(uint64, optional, tag = "5")]
    pub expected_revision: Option<u64>,
    #[prost(string, tag = "6")]
    pub request_id: String,
    #[prost(string, tag = "7")]
    pub local_proof: String,
}

/// 插件安装/启停应用结果（tag 115）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginApplyResp {
    #[prost(bool, tag = "1")]
    pub installed: bool,
    #[prost(bool, tag = "2")]
    pub enabled: bool,
    #[prost(uint64, tag = "3")]
    pub revision: u64,
    #[prost(string, tag = "4")]
    pub error_message: String,
    #[prost(string, tag = "5")]
    pub plugin_id: String,
}

/// turn 为空时直接调用命令面板处理器，其他请求启动 Agent 会话轮次（tag 116）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginInvokeReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(message, optional, tag = "2")]
    pub command: Option<PluginTarget>,
    #[prost(string, tag = "3")]
    pub args: String,
    #[prost(message, optional, tag = "4")]
    pub role: Option<PluginTarget>,
    #[prost(string, tag = "5")]
    pub request_id: String,
    #[prost(message, optional, boxed, tag = "6")]
    pub turn: Option<Box<AgentSessionTurnReq>>,
}

/// 插件调用响应（tag 117）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginInvokeResp {
    #[prost(message, optional, tag = "1")]
    pub turn: Option<AgentSessionTurnResp>,
    /// 命令面板回调返回的文本，不进入 Agent 会话。
    #[prost(string, optional, tag = "2")]
    pub command_output: Option<String>,
}

/// 查询在途或已完成的插件业务请求状态（tag 118）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginRequestStatusReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub request_id: String,
}

/// 插件业务请求状态响应（tag 119）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginRequestStatusResp {
    /// `"pending" | "completed" | "failed" | "unknown"`
    #[prost(string, tag = "1")]
    pub state: String,
    #[prost(message, optional, tag = "2")]
    pub apply: Option<PluginApplyResp>,
    #[prost(message, optional, tag = "3")]
    pub invoke: Option<PluginInvokeResp>,
    #[prost(string, tag = "4")]
    pub error_code: String,
    #[prost(string, tag = "5")]
    pub error_message: String,
}
#[cfg(test)]
#[test]
fn distribution_needs_catalog() {
    let c = FEATURE_PLUGIN_CATALOG_V1.to_string();
    let d = FEATURE_PLUGIN_DISTRIBUTION_V1.to_string();
    assert!(negotiate_plugins(std::slice::from_ref(&d), true).is_empty());
    assert!(negotiate_plugins(&[c.clone(), d.clone()], false).is_empty());
    assert_eq!(
        negotiate_plugins(&[d.clone(), c.clone(), d.clone()], true),
        [c, d]
    );
}
pub const FEATURE_PLUGIN_DISTRIBUTION_V1: &str = "plugin_distribution_v1";
#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum ManageOp {
    Unknown = 0,
    List = 1,
    Inspect = 2,
    Discover = 3,
    CheckUpdates = 4,
    Preview = 5,
    Confirm = 6,
    Cancel = 7,
    Status = 8,
    ListEdits = 9,
    ApproveEdit = 10,
    RejectEdit = 11,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum ChangeOp {
    None = 0,
    Install = 1,
    Switch = 2,
    Rollback = 3,
    Remove = 4,
    Enable = 5,
    Disable = 6,
    Grant = 7,
    Revoke = 8,
    DevOn = 9,
    DevOff = 10,
    Reload = 11,
    Config = 12,
    Link = 13,
    Update = 14,
}
#[derive(Clone, PartialEq, Message)]
pub struct PluginManageReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub request_id: String,
    #[prost(enumeration = "ManageOp", tag = "3")]
    pub op: i32,
    #[prost(enumeration = "ChangeOp", tag = "4")]
    pub change: i32,
    #[prost(string, tag = "5")]
    pub target: String,
    #[prost(string, tag = "6")]
    pub source: String,
    #[prost(string, tag = "7")]
    pub subdir: String,
    #[prost(string, tag = "8")]
    pub ticket: String,
    #[prost(uint64, optional, tag = "9")]
    pub expected_revision: Option<u64>,
    #[prost(uint32, tag = "10")]
    pub cursor: u32,
    #[prost(string, tag = "11")]
    pub local_proof: String,
    #[prost(string, tag = "12")]
    pub argument: String,
    #[prost(string, tag = "13")]
    pub digest: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct PluginManageResp {
    #[prost(string, tag = "1")]
    pub request_id: String,
    #[prost(uint64, tag = "2")]
    pub revision: u64,
    #[prost(string, tag = "3")]
    pub ticket: String,
    #[prost(string, tag = "4")]
    pub digest: String,
    #[prost(uint32, optional, tag = "5")]
    pub next_cursor: Option<u32>,
    #[prost(string, repeated, tag = "6")]
    pub items: Vec<String>,
    #[prost(string, tag = "7")]
    pub state: String,
    #[prost(enumeration = "ManageOp", tag = "8")]
    pub op: i32,
}

/// 声明式插件 UI 协议能力名（依赖 `plugin_catalog_v1`）。
pub const FEATURE_PLUGIN_UI_V1: &str = "plugin_ui_v1";

/// 查询工作区插件 UI 视图快照（tag 122）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginUiSnapshotReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub plugin_id: String,
    #[prost(string, tag = "3")]
    pub view_id: String,
    #[prost(uint64, optional, tag = "4")]
    pub known_revision: Option<u64>,
}

/// 插件 UI 视图快照响应（tag 123）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginUiSnapshotResp {
    #[prost(uint64, tag = "1")]
    pub revision: u64,
    #[prost(string, repeated, tag = "2")]
    pub snapshots_json: Vec<String>,
}

/// 提交声明式插件 UI 交互动作（tag 124）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginUiActionReq {
    #[prost(string, tag = "1")]
    pub workspace_root: String,
    #[prost(string, tag = "2")]
    pub request_id: String,
    #[prost(string, tag = "3")]
    pub action_json: String,
}

/// 插件 UI 交互动作响应（tag 125）。
#[derive(Clone, PartialEq, Message)]
pub struct PluginUiActionResp {
    #[prost(bool, tag = "1")]
    pub accepted: bool,
    #[prost(string, tag = "2")]
    pub snapshot_json: String,
    #[prost(string, tag = "3")]
    pub patch_json: String,
    #[prost(string, tag = "4")]
    pub private_modal_json: String,
    #[prost(string, tag = "5")]
    pub private_toast_json: String,
    #[prost(string, tag = "6")]
    pub client_effect_json: String,
}

#[cfg(test)]
#[test]
fn ui_needs_catalog() {
    let c = FEATURE_PLUGIN_CATALOG_V1.to_string();
    let u = FEATURE_PLUGIN_UI_V1.to_string();
    assert!(negotiate_plugins(std::slice::from_ref(&u), true).is_empty());
    assert!(negotiate_plugins(&[c.clone(), u.clone()], false).is_empty());
    assert_eq!(
        negotiate_plugins(&[u.clone(), c.clone(), u.clone()], true),
        [c, u]
    );
}
