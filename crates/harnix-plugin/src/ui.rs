//! 声明式插件 UI 的纯数据契约、限额校验、安全消毒与增量补丁应用。
//!
//! 本模块不读写磁盘、不依赖网络和渲染引擎，供服务端宿主、桌面壳和单元测试共用。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::manifest::check_json_duplicate_keys;

/// 单个视图允许的最大可见节点数。
pub const MAX_UI_VISIBLE_NODES: usize = 1000;
/// 单帧快照或补丁序列化 JSON 的最大字节数（256 KiB）。
pub const MAX_UI_FRAME_BYTES: usize = 256 * 1024;
/// 侧边栏分区顶层容器允许的最大条目数。
pub const MAX_SIDEBAR_ITEMS: usize = 15;
/// 状态栏槽位允许的最大展示字符数。
pub const MAX_STATUSBAR_CHARS: usize = 16;
/// 模态表单槽位允许的最大输入控件数。
pub const MAX_MODAL_FORM_FIELDS: usize = 6;
/// 服务端视图刷新合并窗口（毫秒）。
pub const UI_UPDATE_COALESCE_MS: u64 = 33;
/// 客户端搜索输入框默认防抖时间（毫秒）。
pub const UI_SEARCH_DEBOUNCE_MS: u64 = 300;

/// 禁止插件按钮直接触发的宿主特权命令前缀。
const FORBIDDEN_RUN_COMMAND_PREFIXES: &[&str] = &[
    "plugin.install",
    "plugin.uninstall",
    "plugin.remove",
    "plugin.grant",
    "plugin.revoke",
    "plugin.trust",
    "host.exec",
    "sandbox.",
];

/// 插件 UI 允许挂载的槽位（`ModalForm` 和 `Toast` 为客户端私有槽位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiSlot {
    DrawerTab,
    SidebarSection,
    StatusbarItem,
    AgentToolCard,
    ModalForm,
    Toast,
}

impl UiSlot {
    /// 是否属于单个客户端私有的临时交互视图（绝不广播给其他窗口）。
    pub const fn is_private(self) -> bool {
        matches!(self, Self::ModalForm | Self::Toast)
    }
}

/// 声明式 UI 仅允许使用的 7 种语义色令牌，禁止传入裸 hex/RGB 色值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticTone {
    #[default]
    Primary,
    Muted,
    Accent,
    Success,
    Warning,
    Danger,
    Mono,
}

/// `Stack` 布局方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackDirection {
    Horizontal,
    #[default]
    Vertical,
}

/// 按钮的受控语义动作（由客户端按权限与工作区边界执行）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiButtonAction {
    #[default]
    Emit,
    OpenFile {
        path: String,
        #[serde(default)]
        line: Option<u32>,
    },
    CopyText {
        text: String,
    },
    SendToAgent {
        prompt: String,
    },
    RunCommand {
        command: String,
    },
}

/// 代码差异行类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// 代码差异单行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiDiffLine {
    pub kind: DiffLineKind,
    #[serde(default)]
    pub old_line: Option<u32>,
    #[serde(default)]
    pub new_line: Option<u32>,
    pub text: String,
}

/// 树形列表节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTreeItem {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub tone: SemanticTone,
    #[serde(default)]
    pub expanded: bool,
    #[serde(default)]
    pub children: Vec<UiTreeItem>,
}

/// 表格列定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTableColumn {
    pub id: String,
    pub title: String,
}

/// 表格行数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTableRow {
    pub id: String,
    pub cells: Vec<String>,
    #[serde(default)]
    pub tone: SemanticTone,
}

/// 下拉选择项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSelectOption {
    pub value: String,
    pub label: String,
}

/// 14 种声明式 UI 原语。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiPrimitive {
    Stack {
        #[serde(default)]
        direction: StackDirection,
        #[serde(default)]
        gap: u16,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Scroll {
        #[serde(default)]
        max_height: Option<u16>,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Card {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        tone: SemanticTone,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Section {
        title: String,
        #[serde(default)]
        collapsible: bool,
        #[serde(default)]
        collapsed: bool,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Text {
        value: String,
        #[serde(default)]
        tone: SemanticTone,
        #[serde(default)]
        bold: bool,
    },
    Badge {
        label: String,
        #[serde(default)]
        tone: SemanticTone,
    },
    Markdown {
        source: String,
    },
    CodeDiff {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        lines: Vec<UiDiffLine>,
    },
    Tree {
        #[serde(default)]
        items: Vec<UiTreeItem>,
        #[serde(default)]
        selected_id: Option<String>,
    },
    Table {
        #[serde(default)]
        columns: Vec<UiTableColumn>,
        #[serde(default)]
        rows: Vec<UiTableRow>,
        #[serde(default)]
        selected_id: Option<String>,
    },
    Button {
        label: String,
        action_id: String,
        #[serde(default)]
        tone: SemanticTone,
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        semantics: UiButtonAction,
    },
    Input {
        name: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: String,
        #[serde(default)]
        search_debounce: bool,
        #[serde(default)]
        disabled: bool,
    },
    Toggle {
        name: String,
        label: String,
        #[serde(default)]
        checked: bool,
        #[serde(default)]
        disabled: bool,
    },
    Select {
        name: String,
        label: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        options: Vec<UiSelectOption>,
        #[serde(default)]
        disabled: bool,
    },
}

/// 节点包装结构（每个节点携带稳定且唯一的 `key`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiNode {
    pub key: String,
    #[serde(default = "default_true")]
    pub visible: bool,
    pub primitive: UiPrimitive,
}

fn default_true() -> bool {
    true
}

/// 视图完整身份，用于拦截跨工作区、跨实例、旧代次和跨客户端的串扰。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UiViewIdentity {
    pub workspace_id: String,
    pub plugin_id: String,
    pub instance_id: String,
    pub generation: u64,
    pub view_id: String,
    pub revision: u64,
    #[serde(default)]
    pub client_id: Option<u64>,
}

impl UiViewIdentity {
    /// 比较除 `revision` 外的全部归属身份是否一致。
    pub fn matches_target(&self, other: &Self) -> bool {
        self.workspace_id == other.workspace_id
            && self.plugin_id == other.plugin_id
            && self.instance_id == other.instance_id
            && self.generation == other.generation
            && self.view_id == other.view_id
            && self.client_id == other.client_id
    }
}

/// 单槽位降级故障卡片信息（不拖垮其他插件或编辑器）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFaultInfo {
    pub code: String,
    pub summary: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default = "default_true")]
    pub can_reload: bool,
}

/// 视图全量快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiViewSnapshot {
    pub identity: UiViewIdentity,
    pub slot: UiSlot,
    pub title: String,
    pub root: UiNode,
    #[serde(default)]
    pub degraded: Option<UiFaultInfo>,
}

/// 增量补丁操作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UiPatchOp {
    ReplaceNode {
        key: String,
        node: UiNode,
    },
    UpdateText {
        key: String,
        value: String,
    },
    SetVisible {
        key: String,
        visible: bool,
    },
    InsertChild {
        parent_key: String,
        index: usize,
        node: UiNode,
    },
    RemoveNode {
        key: String,
    },
}

/// 视图增量补丁。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiViewPatch {
    pub identity: UiViewIdentity,
    pub base_revision: u64,
    pub ops: Vec<UiPatchOp>,
}

/// 客户端向服务端上报的 UI 交互动作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiAction {
    pub request_id: String,
    pub identity: UiViewIdentity,
    pub action_id: String,
    #[serde(default)]
    pub form_values: BTreeMap<String, String>,
    #[serde(default)]
    pub selected_ids: Vec<String>,
    #[serde(default)]
    pub readonly_query: bool,
}

/// UI 快照、补丁或动作校验错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiValidationError {
    FrameTooLarge { bytes: usize, limit: usize },
    TooManyVisibleNodes { count: usize, limit: usize },
    TooManySidebarItems { count: usize, limit: usize },
    TooManyStatusbarChars { count: usize, limit: usize },
    TooManyModalFormFields { count: usize, limit: usize },
    PrivateSlotMissingClientId(UiSlot),
    EmptyKey,
    DuplicateKey(String),
    DisallowedStatusbarPrimitive(&'static str),
    UnsafeMarkdown(String),
    ForbiddenAction(String),
    InvalidJson(String),
}

impl fmt::Display for UiValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge { bytes, limit } => {
                write!(f, "UI 载荷过大：{bytes} 字节，上限 {limit} 字节")
            }
            Self::TooManyVisibleNodes { count, limit } => {
                write!(f, "可见节点过多：{count} 个，上限 {limit} 个")
            }
            Self::TooManySidebarItems { count, limit } => {
                write!(f, "侧边栏条目过多：{count} 个，上限 {limit} 个")
            }
            Self::TooManyStatusbarChars { count, limit } => {
                write!(f, "状态栏文字过长：{count} 字，上限 {limit} 字")
            }
            Self::TooManyModalFormFields { count, limit } => {
                write!(f, "模态表单项过多：{count} 个，上限 {limit} 个")
            }
            Self::PrivateSlotMissingClientId(slot) => {
                write!(f, "私有槽位 {slot:?} 必须指定 client_id")
            }
            Self::EmptyKey => write!(f, "UI 节点 key 不能为空"),
            Self::DuplicateKey(key) => write!(f, "UI 节点 key 重复：{key}"),
            Self::DisallowedStatusbarPrimitive(kind) => {
                write!(f, "状态栏槽位不允许使用原语 {kind}")
            }
            Self::UnsafeMarkdown(reason) => write!(f, "Markdown 内容不安全：{reason}"),
            Self::ForbiddenAction(reason) => write!(f, "禁止的按钮动作：{reason}"),
            Self::InvalidJson(reason) => write!(f, "UI JSON 解析失败：{reason}"),
        }
    }
}

impl std::error::Error for UiValidationError {}

/// 应用增量补丁时的错误（提示客户端重新拉取全量快照）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiPatchError {
    StaleIdentity,
    RevisionGap { expected: u64, got: u64 },
    OutOfOrder { current: u64, got: u64 },
    MissingKey(String),
    CannotRemoveRoot,
    NotAContainer(String),
    InvalidResult(UiValidationError),
}

impl fmt::Display for UiPatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleIdentity => write!(f, "补丁与当前视图实例身份不匹配"),
            Self::RevisionGap { expected, got } => {
                write!(f, "补丁版本缺口：期望 base={expected}，收到 {got}")
            }
            Self::OutOfOrder { current, got } => {
                write!(f, "补丁版本过期：当前 {current}，收到 base={got}")
            }
            Self::MissingKey(key) => write!(f, "补丁目标节点不存在：{key}"),
            Self::CannotRemoveRoot => write!(f, "不能删除根节点"),
            Self::NotAContainer(key) => write!(f, "目标节点不是容器，无法插入子节点：{key}"),
            Self::InvalidResult(err) => write!(f, "补丁应用后校验失败：{err}"),
        }
    }
}

impl std::error::Error for UiPatchError {}

/// 校验全量快照是否满足字节上限、节点数、槽位限制、唯一 key 和安全规则。
pub fn validate_snapshot(snapshot: &UiViewSnapshot) -> Result<(), UiValidationError> {
    let encoded =
        serde_json::to_vec(snapshot).map_err(|e| UiValidationError::InvalidJson(e.to_string()))?;
    if encoded.len() > MAX_UI_FRAME_BYTES {
        return Err(UiValidationError::FrameTooLarge {
            bytes: encoded.len(),
            limit: MAX_UI_FRAME_BYTES,
        });
    }

    if snapshot.slot.is_private() && snapshot.identity.client_id.is_none() {
        return Err(UiValidationError::PrivateSlotMissingClientId(snapshot.slot));
    }

    let mut keys = BTreeSet::new();
    let mut visible_nodes = 0usize;
    let mut statusbar_chars = 0usize;
    let mut form_fields = 0usize;

    validate_node(
        &snapshot.root,
        snapshot.slot,
        true,
        &mut keys,
        &mut visible_nodes,
        &mut statusbar_chars,
        &mut form_fields,
    )?;

    if visible_nodes > MAX_UI_VISIBLE_NODES {
        return Err(UiValidationError::TooManyVisibleNodes {
            count: visible_nodes,
            limit: MAX_UI_VISIBLE_NODES,
        });
    }

    match snapshot.slot {
        UiSlot::SidebarSection => {
            if let Some(children) = children_of(&snapshot.root.primitive)
                && children.len() > MAX_SIDEBAR_ITEMS
            {
                return Err(UiValidationError::TooManySidebarItems {
                    count: children.len(),
                    limit: MAX_SIDEBAR_ITEMS,
                });
            }
        }
        UiSlot::StatusbarItem => {
            if statusbar_chars > MAX_STATUSBAR_CHARS {
                return Err(UiValidationError::TooManyStatusbarChars {
                    count: statusbar_chars,
                    limit: MAX_STATUSBAR_CHARS,
                });
            }
        }
        UiSlot::ModalForm => {
            if form_fields > MAX_MODAL_FORM_FIELDS {
                return Err(UiValidationError::TooManyModalFormFields {
                    count: form_fields,
                    limit: MAX_MODAL_FORM_FIELDS,
                });
            }
        }
        UiSlot::DrawerTab | UiSlot::AgentToolCard | UiSlot::Toast => {}
    }

    Ok(())
}

/// 校验增量补丁序列化大小不超过 256 KiB。
pub fn validate_patch_size(patch: &UiViewPatch) -> Result<(), UiValidationError> {
    let encoded =
        serde_json::to_vec(patch).map_err(|e| UiValidationError::InvalidJson(e.to_string()))?;
    if encoded.len() > MAX_UI_FRAME_BYTES {
        return Err(UiValidationError::FrameTooLarge {
            bytes: encoded.len(),
            limit: MAX_UI_FRAME_BYTES,
        });
    }
    Ok(())
}

/// 校验单条按钮语义动作是否安全。
pub fn validate_button_action(action: &UiButtonAction) -> Result<(), UiValidationError> {
    match action {
        UiButtonAction::Emit | UiButtonAction::CopyText { .. } => Ok(()),
        UiButtonAction::SendToAgent { prompt } => {
            if prompt.trim().is_empty() {
                return Err(UiValidationError::ForbiddenAction(
                    "send_to_agent 的 prompt 不能为空".into(),
                ));
            }
            Ok(())
        }
        UiButtonAction::OpenFile { path, .. } => {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                return Err(UiValidationError::ForbiddenAction(
                    "open_file 的路径不能为空".into(),
                ));
            }
            if trimmed.starts_with('/') || trimmed.starts_with('\\') {
                return Err(UiValidationError::ForbiddenAction(
                    "open_file 只允许工作区相对路径".into(),
                ));
            }
            if trimmed.contains(':') && trimmed.as_bytes().get(1) == Some(&b':') {
                return Err(UiValidationError::ForbiddenAction(
                    "open_file 不允许盘符绝对路径".into(),
                ));
            }
            for seg in trimmed.split(['/', '\\']) {
                if seg == ".." {
                    return Err(UiValidationError::ForbiddenAction(
                        "open_file 不允许包含 .. 路径穿越".into(),
                    ));
                }
            }
            Ok(())
        }
        UiButtonAction::RunCommand { command } => {
            let trimmed = command.trim();
            if trimmed.is_empty() {
                return Err(UiValidationError::ForbiddenAction(
                    "run_command 不能为空".into(),
                ));
            }
            let lower = trimmed.to_ascii_lowercase();
            for prefix in FORBIDDEN_RUN_COMMAND_PREFIXES {
                if lower.starts_with(prefix) {
                    return Err(UiValidationError::ForbiddenAction(format!(
                        "不允许插件按钮调用宿主特权命令：{trimmed}"
                    )));
                }
            }
            Ok(())
        }
    }
}

/// 检查 Markdown 文本是否包含脚本、危险链接协议、内联事件或外链图片。
pub fn validate_markdown_safe(source: &str) -> Result<(), UiValidationError> {
    let lower = source.to_ascii_lowercase();
    for forbidden in [
        "<script",
        "<iframe",
        "javascript:",
        "vbscript:",
        "data:text/html",
    ] {
        if lower.contains(forbidden) {
            return Err(UiValidationError::UnsafeMarkdown(format!(
                "包含被禁止的片段：{forbidden}"
            )));
        }
    }

    if contains_inline_event_attr(&lower) {
        return Err(UiValidationError::UnsafeMarkdown(
            "包含被禁止的内联事件属性".into(),
        ));
    }

    if contains_external_markdown_image(&lower) {
        return Err(UiValidationError::UnsafeMarkdown(
            "禁止加载外链图片资源".into(),
        ));
    }

    if let Some(pos) = lower.find("<img") {
        let rest = &lower[pos..];
        let tag_end = rest.find('>').unwrap_or(rest.len());
        let tag = &rest[..tag_end];
        if tag.contains("http://") || tag.contains("https://") {
            return Err(UiValidationError::UnsafeMarkdown(
                "禁止在 <img> 中加载外链图片".into(),
            ));
        }
    }

    Ok(())
}

/// 将补丁应用到基准快照，严格检查身份、乱序与版本缺口，并在返回前复核结果合法性。
pub fn apply_patch(
    snapshot: &UiViewSnapshot,
    patch: &UiViewPatch,
) -> Result<UiViewSnapshot, UiPatchError> {
    if !snapshot.identity.matches_target(&patch.identity) {
        return Err(UiPatchError::StaleIdentity);
    }

    let current = snapshot.identity.revision;
    if patch.base_revision < current {
        return Err(UiPatchError::OutOfOrder {
            current,
            got: patch.base_revision,
        });
    }
    if patch.base_revision > current {
        return Err(UiPatchError::RevisionGap {
            expected: current,
            got: patch.base_revision,
        });
    }
    let expected_next = current.saturating_add(1);
    if patch.identity.revision != expected_next {
        return Err(UiPatchError::RevisionGap {
            expected: expected_next,
            got: patch.identity.revision,
        });
    }

    validate_patch_size(patch).map_err(UiPatchError::InvalidResult)?;

    let mut next = snapshot.clone();
    next.identity.revision = patch.identity.revision;

    for op in &patch.ops {
        apply_patch_op(&mut next.root, op)?;
    }

    validate_snapshot(&next).map_err(UiPatchError::InvalidResult)?;
    Ok(next)
}

/// 解析并校验全量快照 JSON（拒绝重复键与超限载荷）。
pub fn parse_snapshot_json(raw: &str) -> Result<UiViewSnapshot, UiValidationError> {
    check_raw_json(raw, "ui_snapshot.json")?;
    let snap: UiViewSnapshot =
        serde_json::from_str(raw).map_err(|e| UiValidationError::InvalidJson(e.to_string()))?;
    validate_snapshot(&snap)?;
    Ok(snap)
}

/// 解析并校验补丁 JSON（拒绝重复键与超限载荷）。
pub fn parse_patch_json(raw: &str) -> Result<UiViewPatch, UiValidationError> {
    check_raw_json(raw, "ui_patch.json")?;
    let patch: UiViewPatch =
        serde_json::from_str(raw).map_err(|e| UiValidationError::InvalidJson(e.to_string()))?;
    validate_patch_size(&patch)?;
    Ok(patch)
}

/// 解析并校验动作 JSON（拒绝重复键与超限载荷）。
pub fn parse_action_json(raw: &str) -> Result<UiAction, UiValidationError> {
    check_raw_json(raw, "ui_action.json")?;
    let action: UiAction =
        serde_json::from_str(raw).map_err(|e| UiValidationError::InvalidJson(e.to_string()))?;
    Ok(action)
}

fn check_raw_json(raw: &str, file: &str) -> Result<(), UiValidationError> {
    if raw.len() > MAX_UI_FRAME_BYTES {
        return Err(UiValidationError::FrameTooLarge {
            bytes: raw.len(),
            limit: MAX_UI_FRAME_BYTES,
        });
    }
    check_json_duplicate_keys(raw.as_bytes(), file).map_err(|diags| {
        let msg = diags
            .first()
            .map(|d| d.message.clone())
            .unwrap_or_else(|| "JSON 包含重复键".into());
        UiValidationError::InvalidJson(msg)
    })
}

fn validate_node(
    node: &UiNode,
    slot: UiSlot,
    parent_visible: bool,
    keys: &mut BTreeSet<String>,
    visible_nodes: &mut usize,
    statusbar_chars: &mut usize,
    form_fields: &mut usize,
) -> Result<(), UiValidationError> {
    if node.key.trim().is_empty() {
        return Err(UiValidationError::EmptyKey);
    }
    if !keys.insert(node.key.clone()) {
        return Err(UiValidationError::DuplicateKey(node.key.clone()));
    }

    let is_visible = parent_visible && node.visible;
    if is_visible {
        *visible_nodes += 1;
    }

    if slot == UiSlot::StatusbarItem {
        match &node.primitive {
            UiPrimitive::Stack { .. }
            | UiPrimitive::Text { .. }
            | UiPrimitive::Badge { .. }
            | UiPrimitive::Button { .. } => {}
            other => {
                return Err(UiValidationError::DisallowedStatusbarPrimitive(
                    primitive_kind_name(other),
                ));
            }
        }
    }

    match &node.primitive {
        UiPrimitive::Stack { children, .. }
        | UiPrimitive::Scroll { children, .. }
        | UiPrimitive::Card { children, .. }
        | UiPrimitive::Section { children, .. } => {
            for child in children {
                validate_node(
                    child,
                    slot,
                    is_visible,
                    keys,
                    visible_nodes,
                    statusbar_chars,
                    form_fields,
                )?;
            }
        }
        UiPrimitive::Text { value, .. } => {
            if is_visible && slot == UiSlot::StatusbarItem {
                *statusbar_chars += value.chars().count();
            }
        }
        UiPrimitive::Badge { label, .. } => {
            if is_visible && slot == UiSlot::StatusbarItem {
                *statusbar_chars += label.chars().count();
            }
        }
        UiPrimitive::Markdown { source } => {
            validate_markdown_safe(source)?;
        }
        UiPrimitive::CodeDiff { .. } | UiPrimitive::Tree { .. } | UiPrimitive::Table { .. } => {}
        UiPrimitive::Button {
            label, semantics, ..
        } => {
            if is_visible && slot == UiSlot::StatusbarItem {
                *statusbar_chars += label.chars().count();
            }
            validate_button_action(semantics)?;
        }
        UiPrimitive::Input { .. } | UiPrimitive::Toggle { .. } | UiPrimitive::Select { .. } => {
            *form_fields += 1;
        }
    }

    Ok(())
}

fn primitive_kind_name(p: &UiPrimitive) -> &'static str {
    match p {
        UiPrimitive::Stack { .. } => "stack",
        UiPrimitive::Scroll { .. } => "scroll",
        UiPrimitive::Card { .. } => "card",
        UiPrimitive::Section { .. } => "section",
        UiPrimitive::Text { .. } => "text",
        UiPrimitive::Badge { .. } => "badge",
        UiPrimitive::Markdown { .. } => "markdown",
        UiPrimitive::CodeDiff { .. } => "code_diff",
        UiPrimitive::Tree { .. } => "tree",
        UiPrimitive::Table { .. } => "table",
        UiPrimitive::Button { .. } => "button",
        UiPrimitive::Input { .. } => "input",
        UiPrimitive::Toggle { .. } => "toggle",
        UiPrimitive::Select { .. } => "select",
    }
}

fn children_of(p: &UiPrimitive) -> Option<&[UiNode]> {
    match p {
        UiPrimitive::Stack { children, .. }
        | UiPrimitive::Scroll { children, .. }
        | UiPrimitive::Card { children, .. }
        | UiPrimitive::Section { children, .. } => Some(children),
        _ => None,
    }
}

fn children_of_mut(p: &mut UiPrimitive) -> Option<&mut Vec<UiNode>> {
    match p {
        UiPrimitive::Stack { children, .. }
        | UiPrimitive::Scroll { children, .. }
        | UiPrimitive::Card { children, .. }
        | UiPrimitive::Section { children, .. } => Some(children),
        _ => None,
    }
}

fn find_node_mut<'a>(root: &'a mut UiNode, key: &str) -> Option<&'a mut UiNode> {
    if root.key == key {
        return Some(root);
    }
    if let Some(children) = children_of_mut(&mut root.primitive) {
        for child in children {
            if let Some(found) = find_node_mut(child, key) {
                return Some(found);
            }
        }
    }
    None
}

fn remove_node_by_key(parent: &mut UiNode, key: &str) -> bool {
    if let Some(children) = children_of_mut(&mut parent.primitive) {
        if let Some(pos) = children.iter().position(|c| c.key == key) {
            children.remove(pos);
            return true;
        }
        for child in children {
            if remove_node_by_key(child, key) {
                return true;
            }
        }
    }
    false
}

fn apply_patch_op(root: &mut UiNode, op: &UiPatchOp) -> Result<(), UiPatchError> {
    match op {
        UiPatchOp::ReplaceNode { key, node } => {
            let target =
                find_node_mut(root, key).ok_or_else(|| UiPatchError::MissingKey(key.clone()))?;
            *target = node.clone();
            Ok(())
        }
        UiPatchOp::UpdateText { key, value } => {
            let target =
                find_node_mut(root, key).ok_or_else(|| UiPatchError::MissingKey(key.clone()))?;
            match &mut target.primitive {
                UiPrimitive::Text { value: v, .. } => *v = value.clone(),
                UiPrimitive::Badge { label, .. } => *label = value.clone(),
                UiPrimitive::Markdown { source } => *source = value.clone(),
                UiPrimitive::Button { label, .. } => *label = value.clone(),
                UiPrimitive::Input { value: v, .. } => *v = value.clone(),
                _ => {
                    return Err(UiPatchError::InvalidResult(UiValidationError::InvalidJson(
                        format!("节点 {key} 不支持 update_text"),
                    )));
                }
            }
            Ok(())
        }
        UiPatchOp::SetVisible { key, visible } => {
            let target =
                find_node_mut(root, key).ok_or_else(|| UiPatchError::MissingKey(key.clone()))?;
            target.visible = *visible;
            Ok(())
        }
        UiPatchOp::InsertChild {
            parent_key,
            index,
            node,
        } => {
            let parent = find_node_mut(root, parent_key)
                .ok_or_else(|| UiPatchError::MissingKey(parent_key.clone()))?;
            let children = children_of_mut(&mut parent.primitive)
                .ok_or_else(|| UiPatchError::NotAContainer(parent_key.clone()))?;
            let clamped = (*index).min(children.len());
            children.insert(clamped, node.clone());
            Ok(())
        }
        UiPatchOp::RemoveNode { key } => {
            if root.key == *key {
                return Err(UiPatchError::CannotRemoveRoot);
            }
            if !remove_node_by_key(root, key) {
                return Err(UiPatchError::MissingKey(key.clone()));
            }
            Ok(())
        }
    }
}

fn contains_inline_event_attr(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        let prev_is_space_or_tag = i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'<');
        if prev_is_space_or_tag && bytes[i] == b'o' && bytes[i + 1] == b'n' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_lowercase() {
                j += 1;
            }
            if j > i + 2 {
                let mut k = j;
                while k < bytes.len() && matches!(bytes[k], b' ' | b'\t') {
                    k += 1;
                }
                if k < bytes.len() && bytes[k] == b'=' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn contains_external_markdown_image(lower: &str) -> bool {
    let mut rest = lower;
    while let Some(bang) = rest.find("![") {
        let after_bang = &rest[bang + 2..];
        if let Some(mid) = after_bang.find("](") {
            let url_start = &after_bang[mid + 2..];
            let url_end = url_start.find(')').unwrap_or(url_start.len());
            let url = url_start[..url_end].trim();
            if url.starts_with("http://") || url.starts_with("https://") {
                return true;
            }
            rest = &url_start[url_end..];
        } else {
            break;
        }
    }
    false
}
