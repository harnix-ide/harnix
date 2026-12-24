# 桌面端选择器改成贴着按钮弹出的浮层

## 问题

桌面端有不少选择器的选项直接铺在触发按钮上方或内嵌在卡片里：输入框的协作模式、助手角色、模型选择器，内联 AI 改写的模型选择，设置里的“选择模型”，设置里 4 个只会循环切值的 `▾` 控件，以及输入框的 `/` 命令和 `@` 文件联想。它们要么撑高输入框，要么把横向长条塞进卡片，和“点哪个按钮就在哪儿弹出菜单”的常见交互不一致。

## 目标

- 点击类选择器都在触发按钮附近弹出深色圆角富菜单卡片，贴着按钮对齐；下方空间不够时自动翻面。卡片顶部有一行弱化小标题，每项由左侧图标、粗体标题、一行说明和最右侧选中勾组成，宽度按内容区分（约 340–400 像素），不再用窄文字条。
- 输入框底栏的选择器向上弹出，设置和内联改写卡里的选择器优先向下弹出。
- 输入联想条改成非模态上拉列表，不挡输入框，也不参与输入框布局。
- 同一时刻只允许一个点击类浮层，所有关闭路径都把搜索框文本和焦点清干净。
- 触发按钮不在树上时不渲染浮层，不能挂到左上角。

## 状态与关闭

新增 `PickerMenu` 枚举，替换分散的 `role_menu`、`mode_menu`、`model_menu`、`inline_edit_model_menu`、`role_picker_open`：

- `None`
- `Mode` / `Role` / `Model`
- `InlineEditModel`
- `SettingsRoleModel(String)`
- `SettingsExecMode` / `SettingsDefaultRole` / `SettingsLocale` / `SettingsReasoningEffort`

`DesktopState` 提供统一方法：

- `open_picker`：切到新浮层；离开模型浮层时清搜索框并让 `Tx` 失焦；打开模型浮层时清空并聚焦搜索框，没有实时模型时触发刷新。
- `close_picker`：关闭当前浮层，清空 `model_search_input` 文本和 `focused`；原来开的是模型浮层且传了 `Tx` 时调用 `tx.blur()`。
- `toggle_picker`：同一个浮层再点一次就关闭，否则切换过去。

以下路径都走统一关闭：Esc、点外部、选中选项、切换浮层、打开设置、离开设置、切设置分区、打开或取消内联改写、`agent.switch_model` 命令。

## 浮层挂载与定位

新增 `crates/harnix-desktop/src/ui/popover.rs`，在 `workbench::view` 最末尾把所有浮层挂到窗口根节点，排在设置弹窗之后。

点击类浮层统一使用：

- `El::anchored_fit(anchor_key, side, Align::Start, 6.0)`：自动翻面、贴边收紧。
- `.role("menu")` 或 `.role("listbox")` 加 `.label(...)`。
- `.modal_tx(true, close_picker)`：原生模态处理点外部和 Esc，不手写全屏遮罩。

浮层表面统一由 `menu_surface` 生成：固定宽度、圆角 12、细边框和投影；顶部用 `menu_header` 放小标题，选项统一由 `rich_row` 生成图标 + 标题 + 说明 + 选中勾的富菜单行；滚动列表补 `.shrink().min_h(0)` 收缩链，窗口很矮时仍能压缩并滚动。

| 浮层 | 锚点 | 方向 | 宽度 |
| --- | --- | --- | --- |
| 输入框协作模式 / 助手角色 | `agent-mode-toggle-btn` / `agent-role-cycle-btn` | 上方 | 380 |
| 输入框模型选择 | `agent-model-picker-btn` | 上方 | 400 |
| 内联改写模型选择 | `inline-edit-model-btn` | 下方 | 340 |
| 设置角色模型选择 | `role-pick-btn-{role}` | 下方 | 380 |
| 设置 4 个下拉 | 各自原触发键 | 下方 | 340 |

`/` 和 `@` 联想条不再插进 `composer_dock`，改为根层 `anchored_fit("agent-prompt-box", Top, Start, 6.0)`，只设宽度、最大高度和滚动，不加遮罩和模态；保留 `agent-slash-suggestions`、`agent-at-suggestions`、`slash-opt-*`、`at-opt-*` 这些键和原来的点击行为。

输入框左下角的 `+`（`composer-quick-plus`）也不再直接打开右侧 `DrawerTab::Launcher`，改为 `PickerMenu::QuickActions` 贴按钮上方弹出紧凑菜单 `composer-quick-actions-panel`（宽 248，顶部标题“添加上下文”）。菜单项用 `compact_row` 做单行图标 + 文案 + 可选快捷键提示：`quick-action-mentions` 插入 `@` 并聚焦输入框，`quick-action-slash` 插入 `/`，`quick-action-files` / `quick-action-review` / `quick-action-search` 在选中后打开对应右侧面板，`quick-action-more` 打开原快捷入口。菜单支持 Esc、点外部和再次点击 `+` 关闭，打开菜单本身不改变 `drawer_tab`。

## 选项来源

- 角色菜单共用 `DesktopState::agent_role_options()`：优先用 `agent_roles` 的 `name/title/description`，为空时提供 `designer, implementer, diagnoser, fixer, reviewer` 的默认标题与说明。设置里的默认角色下拉、输入框角色菜单和角色模型设置共用同一份角色列表；`agent_role_names` 只作为测试辅助保留。
- 默认协作模式下拉列出 `plan`、`advisor`、`execute` 三档，写入走 `set_exec_mode`。
- 界面语言下拉列出 `Locale::ZhCn`、`Locale::EnUs`，选完直接改 `s.locale`；轻量单文件模式下同步更新状态栏标签。
- 思考深度下拉列出 `auto`、`low`、`medium`、`high`，写入走 `set_reasoning_effort`。
- 设置角色模型下拉保留“跟随默认”“自动 (Auto)”和全部可用模型；按当前绑定输入高亮选中项，不再固定只高亮自动项，也不再截断到 24 个模型。

## 显示条件

- 输入框浮层：非轻量单文件模式、未最大化、桌面端或移动端停在对话面板、没有设置/对话框/命令面板/文件选择待处理，且没有其他会盖住输入框的层。模型选择器还要求 `layout.stage > 480`，和模型按钮的紧凑隐藏条件一致。
- 内联改写模型浮层：`editor_visible()` 为真、当前活动标签页就是内联改写所属标签页、代码区确实渲染（和 `view_inline_edit` 的插入条件一致），并且没有模态层打开。
- 设置类浮层：设置弹窗打开且当前分区匹配；角色模型浮层还要求角色仍存在于 `agent_roles`。
- 输入联想：只在没有点击类浮层、输入框可见且没有模态层时显示。

## 测试

- 几何：浮层宽度、与触发按钮水平重叠、与按钮间距约 6 像素；紧凑隐藏按钮时模型浮层不出现；矮窗口下模型浮层收缩在窗口内并保留搜索框。
- 交互：打开模型浮层后直接键入能过滤；Esc、点外部、选中选项都关闭并清理搜索文本/焦点；设置里的浮层 Esc 只关自己不关设置弹窗。
- 覆盖：角色/模式、模型、内联模型、设置角色模型、设置 4 个下拉、`/` 和 `@` 联想条；输入联想点别处不消失，且开关联想不改变输入框位置。