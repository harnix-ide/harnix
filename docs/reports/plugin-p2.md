# 插件系统 P2 验收报告（声明式插件 UI）

日期：2026-12-29  
范围：`harnix-plugin::ui`、`harnix-protocol`（`plugin_ui_v1`）、`harnixd::plugins::ui`、`harnix-desktop` 原生 `rune` 渲染器

## 已实现内容

1. **纯数据契约与安全校验**（[ui.rs](file:///Users/xdo/ws/harnix/crates/harnix-plugin/src/ui.rs)）：
   - 5 类槽位（`DrawerTab`、`SidebarSection`、`StatusbarItem`、`AgentToolCard`，以及仅限单个窗口可见的私有槽位 `ModalForm` / `Toast`）。
   - 14 种原语：`Stack`、`Scroll`、`Card`、`Section`、`Text`、`Badge`、`Markdown`、`CodeDiff`、`Tree`、`Table`、`Button`、`Input`、`Toggle`、`Select`。
   - 7 种语义色令牌（`primary`、`muted`、`accent`、`success`、`warning`、`danger`、`mono`），不接受裸色值。
   - 硬限额：单视图最多 1,000 个可见节点、单帧最大 256 KiB、侧边栏最多 15 项、状态栏最多 16 字且只允许轻量原语、模态表单最多 6 个输入控件、私有槽位必须带 `client_id`。
   - 安全拦截：拒绝 Markdown 中的 `<script>` / `<iframe>` / `javascript:` / 内联事件 / 外链图片；拒绝 `open_file` 绝对路径与 `..` 穿越；拒绝 `run_command` 调用 `plugin.*` / `host.exec` / `sandbox.*` 等宿主特权命令；JSON 解析复用重复键检测。
   - 补丁应用（`apply_patch`）：严格校验 `workspace_id`/`plugin_id`/`instance_id`/`generation`/`view_id`/`client_id`、乱序（`OutOfOrder`）和版本缺口（`RevisionGap`），并在应用后重新跑完整校验。

2. **协议与能力协商**（[plugins.rs](file:///Users/xdo/ws/harnix/crates/harnix-protocol/src/messages/plugins.rs)、[messages.rs](file:///Users/xdo/ws/harnix/crates/harnix-protocol/src/messages.rs)）：
   - 新增可选能力 `plugin_ui_v1`（依赖 `plugin_catalog_v1`），未启用 `RuntimeCapabilities::declarative_ui` 时服务端不协商。
   - 在 `ControlEnvelope` 新增 `tags 122–125`：`PluginUiSnapshotReq`、`PluginUiSnapshotResp`、`PluginUiActionReq`、`PluginUiActionResp`。

3. **服务端视图宿主**（[ui.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/plugins/ui.rs)、[rpc.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/plugins/rpc.rs)、[lib.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/lib.rs)）：
   - 保持 `PluginHost::open` 默认 `declarative_only()` 不破坏 P0–P1b 行为；新增 `RuntimeCapabilities::p2()` 和 `run_daemon_until_with_runtimes` 显式开启。
   - 内置示范面板 `builtin.ui_demo`：覆盖 4 个共享槽位和全部 14 种原语，支持递增补丁、筛选、开关、模式切换、私有表单/通知、受控语义动作、故障模拟与重载恢复。
   - 双窗口与安全边界：`PluginUiSnapshotReq` 为只读，`PluginUiActionReq` 需要工作区写许可；私有 `ModalForm`/`Toast` 按 `client_id` 隔离，断开连接自动清理；同 `request_id` 同载荷幂等去重，不同载荷返回 `REQUEST_CONFLICT`；陈旧实例或跨客户端访问直接拒绝；提供 33ms 合并检查窗口 `should_coalesce`。

4. **桌面端 `rune` 原生渲染器**（[plugin_views.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/ui/plugin_views.rs)、[plugins.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/ui/plugins.rs)、[workbench.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/ui/workbench.rs)、[ui.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/ui.rs)）：
   - 全部 5 类槽位与 14 种原语均已接入 `rune` 渲染，语义色直接映射 `harnix-theme` 深色/浅色两套令牌。
   - 无插件视图时各槽位返回 `None`，不往现有布局插入多余节点。
   - UI 动作使用独立 `pui-` 请求号前缀，避免报错混入分发管理流程。
   - 支持增量补丁缺口/过期自动标记 `needs_resync` 并触发全量快照重拉；支持 300ms 搜索防抖；IME `preedit` 组词期间刷新快照或补丁不覆盖正在输入的控件；单槽位故障渲染局部降级卡片并提供重载按钮；`run_command` 仅允许无害客户端内置命令白名单。

## 验证结果

全部于 2026-12-29 在本机（macOS x86_64，Rust 1.100.1）实跑通过：

- `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings`：零警告通过。
- `cargo test -p harnix-plugin --test ui_schema`：4/4 通过。
- `cargo test -p harnix-protocol`：单元测试 7/7、属性测试 13/13 通过。
- `cargo test -p harnixd --test plugin_p2_ui`：1/1 通过（real UDS 双窗口只读、`request`/`accept` 控制权交接、私有 `ModalForm`/`Toast` 隔离、幂等去重、冲突拒绝、陈旧 `generation` 拒绝、单槽位故障降级与重载恢复、受控语义动作）。
- `cargo test -p harnix-desktop --lib ui::tests_v3::plugins`：16/16 通过（含 P2 全部 5 槽位 + 14 原语深/浅色主题构建、IME 组词保护、300ms 搜索防抖、补丁缺口重拉、过期补丁拒绝、故障降级卡片与危险命令拦截）。
- 回归测试：`cargo test -p harnixd --test plugin_p1c --test plugin_management`：`plugin_management` 10/10，`plugin_p1c` 4/4。

## 本机未实测项

- 真实 GPU 桌面窗口下的人工点击交互与滚动手感（当前只跑了 `rune` 布局树构建测试）。
- macOS / Windows / Linux 系统级中文输入法真实候选窗联动（当前用 `begin_ime_composition` 状态保护单测覆盖）。
- 移动端 Web/PWA 端声明式 UI 渲染（排在桌面版 `v1.0.0` 之后）。
- 真实 SSH 远端会话下的插件 UI 双向同步（当前只在本地 UDS 双窗口连接上验证）。
