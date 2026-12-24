# 桌面端选择器改成贴按钮浮层实施计划

**目标：** 把输入框、内联改写、设置和输入联想里的同类选择器统一改成贴着触发按钮弹出的浮层，并补上几何、关闭清理和焦点测试。

**方案文档：** [`docs/superpowers/specs/2026-12-24-desktop-picker-popovers-design.md`](../specs/2026-12-24-desktop-picker-popovers-design.md)

## 步骤

1. **统一状态和关闭逻辑**
   - 在 `ui.rs` 新增 `PickerMenu`，替换 5 个分散字段。
   - 加 `open_picker`、`close_picker`、`toggle_picker`、`agent_role_options`（测试用 `agent_role_names`）；Esc、打开/离开设置、切分区、内联改写打开/取消/应用、`agent.switch_model` 全部接统一关闭。
   - 检查结果：旧字段在源码里搜不到；模型搜索框关闭后文本为空、`focused` 为假。

2. **新建根层浮层模块**
   - 新建 `ui/popover.rs`：`layers` 统一生成浮层，`menu_surface` / `menu_header` / `rich_row` / `anchor_click_popup` 做公共外观和锚定模态。
   - 在 `workbench::view` 末尾挂载浮层；打开对话框、命令面板或文件选择时直接不渲染。
   - 检查结果：点击类浮层为固定宽度的深色圆角富菜单卡片，顶部有小标题，每项有图标、粗体标题、说明和右侧选中勾；列表纵向排列，滚动容器有收缩链。

3. **迁移各选择器**
   - 删除 `conversation.rs` 里的 `model_picker` 和 `picker`，改由 `popover.rs` 输出；输入框、内联卡和设置角色模型改为 `toggle_picker`。
   - 设置 4 个 `▾` 控件改成打开对应菜单；默认模式含三档，默认角色和输入框共用列表。
   - `/`、`@` 联想从 `composer_dock` 移到根层，使用非模态锚定上拉列表。
   - 检查结果：原有 `model-opt-*`、`mode-opt-*`、`role-opt-*`、`inline-edit-model-*`、`role-picker-panel-*`、`role-opt-*`、`slash-opt-*`、`at-opt-*` 键仍能找到并点击。

4. **补测试**
   - 新增 `picker_popovers_anchor_to_triggers_and_clear_focus_when_dismissed`、`settings_pills_open_anchored_menus_with_full_options`、`compact_composer_does_not_float_hidden_model_picker_at_origin`、`inline_model_popup_closes_with_card_or_hidden_editor`、`model_picker_fits_short_window_and_scrolls_long_list`。
   - 加强现有模型/内联/角色测试和 `/`、`@` 联想测试的几何与关闭断言。
   - 更新思考深度测试和模式测试，不再依赖循环点击或直接改旧布尔字段。

5. **验收**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p harnix-desktop --lib`
   - 记录 Windows 上与本改动无关的既有失败（远程 Unix 路径诊断按钮、文件锁用例）。