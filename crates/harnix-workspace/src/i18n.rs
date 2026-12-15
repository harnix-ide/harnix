//! 英文 + 简体中文双语资源表（FR-A11：界面与语义标注全部走资源表）。

/// 支持的界面语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Locale {
    #[default]
    ZhCn,
    EnUs,
}

impl Locale {
    pub const fn toggle(self) -> Self {
        match self {
            Self::ZhCn => Self::EnUs,
            Self::EnUs => Self::ZhCn,
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::ZhCn => "中文",
            Self::EnUs => "EN",
        }
    }
}

/// 界面与命令文案键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKey {
    AppTitle,
    ModeFull,
    ModeLite,
    ToggleLeftRail,
    ToggleDrawer,
    ToggleTheme,
    ToggleLocale,
    OpenCommandPalette,
    CommandPalettePlaceholder,
    SaveFile,
    CloseTab,
    ToggleMarkdownView,
    FindToggle,
    FindNext,
    ReplaceAll,
    AddCursorBelow,
    WordStatsCmd,
    LeftRailTitle,
    DrawerTitleOutline,
    DrawerTitleInfo,
    NoFileOpen,
    PreviewLabel,
    SourceLabel,
    DirtyBadge,
    ConflictBannerTitle,
    ConflictReload,
    ConflictOverwrite,
    ConflictCancel,
    HighlightDegraded,
    ControlWritable,
    ControlStandby,
    EditorViewportLabel,
    WorkspaceTreeLabel,
    SearchGlobalCmd,
    SearchWorkspaceSymbolCmd,
    LspGotoDefinitionCmd,
    LspHoverCmd,
    LspReferencesCmd,
    LspDiagnosticsCmd,
    GitPanelCmd,
    TerminalToggleCmd,
    ConfigInspectCmd,
    RemoteConnectCmd,
    RemoteDisconnectCmd,
    RemoteTransferCmd,
    RemotePortForwardCmd,
    RemotePanelTitle,
    TransferPanelTitle,
    SftpStandaloneBadge,
    AgentToggleViewCmd,
    AgentNewTaskCmd,
    AgentReviewDrawerCmd,
    AgentAuditVerifyCmd,
}

impl TextKey {
    /// 全部文案键清单，供单测核验无遗漏翻译。
    pub const ALL: &'static [Self] = &[
        Self::AppTitle,
        Self::ModeFull,
        Self::ModeLite,
        Self::ToggleLeftRail,
        Self::ToggleDrawer,
        Self::ToggleTheme,
        Self::ToggleLocale,
        Self::OpenCommandPalette,
        Self::CommandPalettePlaceholder,
        Self::SaveFile,
        Self::CloseTab,
        Self::ToggleMarkdownView,
        Self::FindToggle,
        Self::FindNext,
        Self::ReplaceAll,
        Self::AddCursorBelow,
        Self::WordStatsCmd,
        Self::LeftRailTitle,
        Self::DrawerTitleOutline,
        Self::DrawerTitleInfo,
        Self::NoFileOpen,
        Self::PreviewLabel,
        Self::SourceLabel,
        Self::DirtyBadge,
        Self::ConflictBannerTitle,
        Self::ConflictReload,
        Self::ConflictOverwrite,
        Self::ConflictCancel,
        Self::HighlightDegraded,
        Self::ControlWritable,
        Self::ControlStandby,
        Self::EditorViewportLabel,
        Self::WorkspaceTreeLabel,
        Self::SearchGlobalCmd,
        Self::SearchWorkspaceSymbolCmd,
        Self::LspGotoDefinitionCmd,
        Self::LspHoverCmd,
        Self::LspReferencesCmd,
        Self::LspDiagnosticsCmd,
        Self::GitPanelCmd,
        Self::TerminalToggleCmd,
        Self::ConfigInspectCmd,
        Self::RemoteConnectCmd,
        Self::RemoteDisconnectCmd,
        Self::RemoteTransferCmd,
        Self::RemotePortForwardCmd,
        Self::RemotePanelTitle,
        Self::TransferPanelTitle,
        Self::SftpStandaloneBadge,
        Self::AgentToggleViewCmd,
        Self::AgentNewTaskCmd,
        Self::AgentReviewDrawerCmd,
        Self::AgentAuditVerifyCmd,
    ];
}

/// 查询指定语言文案。
pub const fn t(locale: Locale, key: TextKey) -> &'static str {
    match (locale, key) {
        (Locale::ZhCn, TextKey::AppTitle) => "Harnix 编辑器工作台",
        (Locale::EnUs, TextKey::AppTitle) => "Harnix Editor Workbench",
        (Locale::ZhCn, TextKey::ModeFull) => "完整模式",
        (Locale::EnUs, TextKey::ModeFull) => "Full Workspace",
        (Locale::ZhCn, TextKey::ModeLite) => "轻量模式",
        (Locale::EnUs, TextKey::ModeLite) => "Lite Single-File",
        (Locale::ZhCn, TextKey::ToggleLeftRail) => "切换左侧边栏",
        (Locale::EnUs, TextKey::ToggleLeftRail) => "Toggle Left Sidebar",
        (Locale::ZhCn, TextKey::ToggleDrawer) => "切换右侧抽屉",
        (Locale::EnUs, TextKey::ToggleDrawer) => "Toggle Right Drawer",
        (Locale::ZhCn, TextKey::ToggleTheme) => "切换深浅主题",
        (Locale::EnUs, TextKey::ToggleTheme) => "Toggle Dark/Light Theme",
        (Locale::ZhCn, TextKey::ToggleLocale) => "切换中英文界面",
        (Locale::EnUs, TextKey::ToggleLocale) => "Switch Language (ZH/EN)",
        (Locale::ZhCn, TextKey::OpenCommandPalette) => "命令面板",
        (Locale::EnUs, TextKey::OpenCommandPalette) => "Command Palette",
        (Locale::ZhCn, TextKey::CommandPalettePlaceholder) => "输入命令名称或快捷键过滤…",
        (Locale::EnUs, TextKey::CommandPalettePlaceholder) => "Filter commands or shortcuts…",
        (Locale::ZhCn, TextKey::SaveFile) => "保存当前文件",
        (Locale::EnUs, TextKey::SaveFile) => "Save Current File",
        (Locale::ZhCn, TextKey::CloseTab) => "关闭当前标签",
        (Locale::EnUs, TextKey::CloseTab) => "Close Current Tab",
        (Locale::ZhCn, TextKey::ToggleMarkdownView) => "切换 Markdown 预览/源码",
        (Locale::EnUs, TextKey::ToggleMarkdownView) => "Toggle Markdown Preview/Source",
        (Locale::ZhCn, TextKey::FindToggle) => "查找与替换",
        (Locale::EnUs, TextKey::FindToggle) => "Find & Replace",
        (Locale::ZhCn, TextKey::FindNext) => "查找下一处",
        (Locale::EnUs, TextKey::FindNext) => "Find Next",
        (Locale::ZhCn, TextKey::ReplaceAll) => "全部替换",
        (Locale::EnUs, TextKey::ReplaceAll) => "Replace All",
        (Locale::ZhCn, TextKey::AddCursorBelow) => "在下一行添加光标",
        (Locale::EnUs, TextKey::AddCursorBelow) => "Add Cursor Below",
        (Locale::ZhCn, TextKey::WordStatsCmd) => "L1 模块：统计当前文档字数与行数",
        (Locale::EnUs, TextKey::WordStatsCmd) => "L1 Module: Document Word & Line Stats",
        (Locale::ZhCn, TextKey::LeftRailTitle) => "工作区文件",
        (Locale::EnUs, TextKey::LeftRailTitle) => "WORKSPACE FILES",
        (Locale::ZhCn, TextKey::DrawerTitleOutline) => "大纲与模块状态",
        (Locale::EnUs, TextKey::DrawerTitleOutline) => "Outline & Modules",
        (Locale::ZhCn, TextKey::DrawerTitleInfo) => "协议与运行信息",
        (Locale::EnUs, TextKey::DrawerTitleInfo) => "Daemon & Protocol",
        (Locale::ZhCn, TextKey::NoFileOpen) => {
            "从左侧工作区选择文件，或按 Cmd/Ctrl+Shift+P 打开命令面板"
        }
        (Locale::EnUs, TextKey::NoFileOpen) => {
            "Select a file from the left tree or press Cmd/Ctrl+Shift+P"
        }
        (Locale::ZhCn, TextKey::PreviewLabel) => "预览",
        (Locale::EnUs, TextKey::PreviewLabel) => "Preview",
        (Locale::ZhCn, TextKey::SourceLabel) => "源码",
        (Locale::EnUs, TextKey::SourceLabel) => "Source",
        (Locale::ZhCn, TextKey::DirtyBadge) => "未保存",
        (Locale::EnUs, TextKey::DirtyBadge) => "Modified",
        (Locale::ZhCn, TextKey::ConflictBannerTitle) => {
            "磁盘文件已被外部程序修改，请选择处理方式："
        }
        (Locale::EnUs, TextKey::ConflictBannerTitle) => "File changed on disk externally:",
        (Locale::ZhCn, TextKey::ConflictReload) => "放弃本地并重载",
        (Locale::EnUs, TextKey::ConflictReload) => "Discard & Reload",
        (Locale::ZhCn, TextKey::ConflictOverwrite) => "保留本地并覆盖磁盘",
        (Locale::EnUs, TextKey::ConflictOverwrite) => "Overwrite Disk",
        (Locale::ZhCn, TextKey::ConflictCancel) => "取消",
        (Locale::EnUs, TextKey::ConflictCancel) => "Cancel",
        (Locale::ZhCn, TextKey::HighlightDegraded) => "高亮: 已降级(超阈值)",
        (Locale::EnUs, TextKey::HighlightDegraded) => "Syntax: Degraded",
        (Locale::ZhCn, TextKey::ControlWritable) => "控制权: 可写",
        (Locale::EnUs, TextKey::ControlWritable) => "Control: Writable",
        (Locale::ZhCn, TextKey::ControlStandby) => "控制权: 本机独立",
        (Locale::EnUs, TextKey::ControlStandby) => "Control: Local",
        (Locale::ZhCn, TextKey::EditorViewportLabel) => "代码编辑视口",
        (Locale::EnUs, TextKey::EditorViewportLabel) => "Code Editor Viewport",
        (Locale::ZhCn, TextKey::WorkspaceTreeLabel) => "工作区文件树",
        (Locale::EnUs, TextKey::WorkspaceTreeLabel) => "Workspace File Tree",
        (Locale::ZhCn, TextKey::SearchGlobalCmd) => "全局全文搜索 (ripgrep)",
        (Locale::EnUs, TextKey::SearchGlobalCmd) => "Global Search (ripgrep)",
        (Locale::ZhCn, TextKey::SearchWorkspaceSymbolCmd) => "工作区符号检索 (LSP)",
        (Locale::EnUs, TextKey::SearchWorkspaceSymbolCmd) => "Workspace Symbol Search",
        (Locale::ZhCn, TextKey::LspGotoDefinitionCmd) => "LSP：跳转到定义",
        (Locale::EnUs, TextKey::LspGotoDefinitionCmd) => "LSP: Go to Definition",
        (Locale::ZhCn, TextKey::LspHoverCmd) => "LSP：查看悬停信息",
        (Locale::EnUs, TextKey::LspHoverCmd) => "LSP: Hover Info",
        (Locale::ZhCn, TextKey::LspReferencesCmd) => "LSP：查找全部引用",
        (Locale::EnUs, TextKey::LspReferencesCmd) => "LSP: Find References",
        (Locale::ZhCn, TextKey::LspDiagnosticsCmd) => "LSP：展开诊断列表",
        (Locale::EnUs, TextKey::LspDiagnosticsCmd) => "LSP: Show Diagnostics",
        (Locale::ZhCn, TextKey::GitPanelCmd) => "打开 Git 面板",
        (Locale::EnUs, TextKey::GitPanelCmd) => "Open Git Panel",
        (Locale::ZhCn, TextKey::TerminalToggleCmd) => "切换集成终端 (PTY)",
        (Locale::EnUs, TextKey::TerminalToggleCmd) => "Toggle Integrated Terminal (PTY)",
        (Locale::ZhCn, TextKey::ConfigInspectCmd) => "查看三级配置与工作区信任",
        (Locale::EnUs, TextKey::ConfigInspectCmd) => "Inspect 3-Tier Config & Trust",
        (Locale::ZhCn, TextKey::RemoteConnectCmd) => "SSH 连接远端工作区",
        (Locale::EnUs, TextKey::RemoteConnectCmd) => "Connect Remote Workspace via SSH",
        (Locale::ZhCn, TextKey::RemoteDisconnectCmd) => "断开 SSH 并切回本机",
        (Locale::EnUs, TextKey::RemoteDisconnectCmd) => "Disconnect SSH & Return Local",
        (Locale::ZhCn, TextKey::RemoteTransferCmd) => "打开文件传输与远程浏览",
        (Locale::EnUs, TextKey::RemoteTransferCmd) => "Open File Transfer & Remote Browser",
        (Locale::ZhCn, TextKey::RemotePortForwardCmd) => "管理 SSH 双向端口转发",
        (Locale::EnUs, TextKey::RemotePortForwardCmd) => "Manage Bidirectional Port Forwards",
        (Locale::ZhCn, TextKey::RemotePanelTitle) => "SSH 远端工作区与端口转发",
        (Locale::EnUs, TextKey::RemotePanelTitle) => "SSH Remote & Port Forwards",
        (Locale::ZhCn, TextKey::TransferPanelTitle) => "远程文件与分片传输",
        (Locale::EnUs, TextKey::TransferPanelTitle) => "Remote Files & Chunked Transfer",
        (Locale::ZhCn, TextKey::SftpStandaloneBadge) => "纯 SSH SFTP 工具模式（非工作区模式）",
        (Locale::EnUs, TextKey::SftpStandaloneBadge) => "Standalone SSH SFTP Mode (Non-Workspace)",
        (Locale::ZhCn, TextKey::AgentToggleViewCmd) => "切换 Agent 顾问/编辑器主视角",
        (Locale::EnUs, TextKey::AgentToggleViewCmd) => "Toggle Agent Advisor / Editor View",
        (Locale::ZhCn, TextKey::AgentNewTaskCmd) => "新建 Agent 顾问会话任务",
        (Locale::EnUs, TextKey::AgentNewTaskCmd) => "New Agent Advisor Task",
        (Locale::ZhCn, TextKey::AgentReviewDrawerCmd) => "打开 Agent 审批与审计抽屉",
        (Locale::EnUs, TextKey::AgentReviewDrawerCmd) => "Open Agent Review & Audit Drawer",
        (Locale::ZhCn, TextKey::AgentAuditVerifyCmd) => "校验 Agent 审计哈希链与检查点",
        (Locale::EnUs, TextKey::AgentAuditVerifyCmd) => "Verify Agent Audit Chain & Checkpoint",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_text_keys_have_non_empty_zh_and_en_strings() {
        for &key in TextKey::ALL {
            assert!(!t(Locale::ZhCn, key).is_empty(), "empty zh for {key:?}");
            assert!(!t(Locale::EnUs, key).is_empty(), "empty en for {key:?}");
        }
    }
}
