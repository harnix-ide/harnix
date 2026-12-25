# Outcome

把输入区当前工作区按钮改成工作区切换器：点击后贴着按钮弹出工作区菜单，能切换最近本地项目、远程工作区和“无项目”，也能打开“创建项目”弹窗选择本地文件夹或远程工作区。切换工作区时保留原工作区的标签页、未保存内容、会话和后台连接，切回时恢复；首次进入一个新工作区会创建新的空会话。UI 沿用当前桌面端的中性深色、圆角和浮层风格。

# Scope

## Directory structure

### Modified

- `crates/harnix-desktop/src/ui.rs`：把工作区身份扩展为本地目录、远程主机、无项目三类；统一保存/切换后台工作区；新增工作区切换浮层与创建项目弹窗状态；为无项目状态补齐项目级入口禁用和窗口保存覆盖。
- `crates/harnix-desktop/src/ui/hosts.rs`：把当前只服务远程主机的 `parked`/`switch_workspace` 泛化为通用工作区切换，保留远程连接与重连行为；无项目使用应用数据目录下的隔离运行目录。
- `crates/harnix-desktop/src/ui/files.rs`：最近项目切换改走通用工作区切换并保留原状态，不再因切换直接丢弃窗口状态；最近项目持久化继续复用现有 `recent.json`；文件入口仍可打开右侧文件预览。
- `crates/harnix-desktop/src/ui/conversation.rs`：输入区 `composer-project` 按钮改为打开工作区切换浮层，不再调用文件抽屉；无项目时显示“无项目”。
- `crates/harnix-desktop/src/ui/popover.rs`：复用现有锚定浮层和富菜单组件渲染工作区切换器。
- `crates/harnix-desktop/src/ui/tests_v3.rs`（及 `tests_v3/` 下相关测试文件）：补工作区切换、创建项目弹窗、无项目状态、窗口保存和布局边界测试。
- `docs/design/ui-architecture.md`：更新输入区工作区选择、无项目和创建项目弹窗的说明。

### Created

- `crates/harnix-desktop/src/ui/workspaces.rs`（如需独立模块）：工作区身份类型、无项目隔离目录解析、切换菜单与创建项目弹窗渲染辅助。

### Not created

- 不新增后端协议字段，不修改 `harnix-agent`、`harnixd` 协议或数据库格式；无项目复用现有 `harnixd` 与本地沙箱，只通过应用管理的空运行目录隔离。

## Source coverage

覆盖边界：用户提供的图1、图2、图3和用户确认的需求。三张图只作为交互与视觉参考，不按整份产品规格逐条覆盖；实现范围以本 brief 和 `specs/desktop-workspace-switching/spec.md` 为准。

| Source item and location | Read status | Content to preserve | Spec location | Acceptance ID | Coverage status | Reason or replacement |
| --- | --- | --- | --- | --- | --- | --- |
| S1: 图1 工作区菜单 | complete | 输入区工作区菜单列出当前项目并打勾，底部有“新建项目”“无项目”，菜单贴着触发按钮弹出 | `desktop-workspace-switching/spec.md` 工作区入口与切换菜单 | A1、A6 | covered | 用户确认要按参考图实现 |
| S2: 图2 创建项目弹窗 | complete | 创建项目弹窗有“此计算机/远程”切换、添加/选择文件夹和“跳过” | `desktop-workspace-switching/spec.md` 创建项目弹窗 | A4、A5 | covered | 用户确认要按参考图实现 |
| S3: 图3 红框入口与现状 | complete | 点击红框处当前显示为打开右侧文件预览；需求改为切换工作区 | `desktop-workspace-switching/spec.md` 工作区入口与切换菜单；文件预览入口 | A1、A7 | covered | 用户指出的错误行为 |
| S4: 用户确认的补充要求 | complete | 支持无项目状态；参考成熟 Agent 产品；保留原工作区状态；切换后相当于新开会话且工作区是新的；沿用当前 UI 风格 | `desktop-workspace-switching/spec.md` 工作区模型与保留、无项目状态、UI 风格 | A2、A6、A8 | covered | 用户在 Shape 阶段明确确认 |

## Constraints

- 只改桌面端工作区切换与相关 UI；不引入新的后端接口、不改 Agent 协议。
- “此计算机”项目一次只绑定一个本地文件夹；多文件夹项目不在本次范围。
- 保留仓库中已有的未提交改动（`merge-report-origin-main-to-main-2026-12-25.md` 不删除、不覆盖）。
- 不自动提交或推送 Git。
- UI 文案不显示内部枚举、需求编号或裸路径；中文/英文都有可读文案。

# Non-goals

- 不做图2参考产品里的多文件夹项目、远程工作区资源挂载或新建 Git worktree 流程。
- 不改 Agent 角色、模型、审批、沙箱策略或后端会话存储格式。
- 不移除右侧文件抽屉；只把输入区工作区按钮从“打开文件预览”改成“切换工作区”，文件预览继续从原有文件/工作台入口进入。
- 不做跨应用重启的编辑器未保存标签页恢复；会话历史继续由 `harnixd` 持久化。

# Decisions

- 采用 Antigravity 的一等“无项目”思路：无项目是独立工作区状态，没有用户文件夹，可对话和保留自己的会话历史；不使用临时文件冒充项目，不向用户暴露内部目录。
- 采用 Claude Code/Codex 的工作区与会话边界：切换工作区时原工作区完整留在后台，首次进入新工作区创建新会话；已打开过的工作区切回时恢复其原有状态。
- 采用“当前状态”的隔离方式，与已有未提交改动同目录推进。
- 创建项目弹窗的“跳过”表示不创建直接关闭弹窗，不改变当前工作区。

# Acceptance examples

- 点击输入区工作区按钮打开贴着按钮的切换浮层，不打开或切换右侧文件预览；浮层显示当前工作区勾选、最近本地项目、远程工作区、“新建项目”和“无项目”，文字可读且不出现内部枚举值或需求编号。
- 切换到另一个本地工作区时，原工作区的标签页、未保存内容、会话和文件状态完整保留在后台；切回时恢复原状态；首次打开的新工作区显示空会话，不继承当前对话；关闭窗口或退出时的保存检查覆盖所有后台工作区。
- 选择远程工作区时沿用现有 SSH 连接和重连行为，切换后与本地工作区一样后台保留并可切回，不产生重复工作区状态。
- 点击“新建项目”打开居中弹窗，弹窗有“此计算机/远程”切换和“跳过”；“此计算机”通过系统文件夹选择器选择目录，选择后可打开项目并加入持久化最近项目、切换到新工作区的新会话；目录不可用时在弹窗内提示且不崩溃。
- “远程”页列出已有 SSH 主机/远端工作区并可选择连接，没有配置时提示并可进入已有主机管理；点击“跳过”关闭弹窗且保持当前工作区不变。
- “无项目”可从菜单进入，输入区显示“无项目”，可以正常发送消息并保留独立会话历史与新建会话；文件树、Git、LSP、终端和 `@` 工作区文件引用等不暴露用户目录；无项目运行目录位于应用数据下，不指向用户的任何项目。
- 在本地、远程和无项目状态下点击输入区工作区按钮都只弹出切换浮层；右侧文件预览仍可从既有文件入口打开；切换菜单和创建项目弹窗在 1280x800 与窄窗下都不超出窗口，支持 Esc 和点击外部关闭。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --all-features` 通过；新增的 headless UI 测试覆盖上述工作区入口、创建项目、无项目和状态保留行为。

# Open questions

无阻塞开放问题。