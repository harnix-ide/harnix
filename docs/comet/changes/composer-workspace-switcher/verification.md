---
generated_from_state_version: 7
---

# Verification

## Current result

- Result: **Verification passed; your confirmation is required**
- Verification status: **Acceptance reviewed in the implementation session**
- Goal cycle: 1
- Iteration: 1
- Verifier attempt: 1
- Completed: 2026-12-25T10:04:39.941Z
- Summary: 逐项核对原始请求、Spec 与当前工作区实现后，A1-A8 全部通过：点击输入区工作区按钮打开贴按钮浮层，不再打开文件预览；本地/远程/无项目切换会后台保留原状态并在切回时恢复，新工作区使用空会话；新建项目弹窗支持本机目录校验、远程主机选择和跳过；无项目固定在应用数据目录并隔离工作区工具；设计文档已补充，fmt/clippy/9 项 headless 测试与 408 项全量串行测试全部通过。

## Acceptance

| ID | Result | Source | Criterion | Reason |
| --- | --- | --- | --- | --- |
| A1 | passed | brief.md | 点击输入区工作区按钮打开贴着按钮的切换浮层，不打开或切换右侧文件预览；浮层显示当前工作区勾选、最近本地项目、远程工作区、“新建项目”和“无项目”，文字可读且不出现内部枚举值或需求编号。 | conversation.rs 的 composer-project 点击改为 toggle_picker(PickerMenu::Workspace) 并失焦输入框，不再调用文件入口；workspaces::switcher 通过 anchored_fit 贴按钮弹出，菜单包含当前工作区勾选、最近本地项目、远程工作区、新建项目、无项目，文案全部走中英文资源且没有内部枚举或需求编号。headless 测试断言点击后 picker_menu=Workspace、drawer_open=false、1280/390 下浮层在窗口内并可 Esc 关闭。 |
| A2 | passed | brief.md | 切换到另一个本地工作区时，原工作区的标签页、未保存内容、会话和文件状态完整保留在后台；切回时恢复原状态；首次打开的新工作区显示空会话，不继承当前对话；关闭窗口或退出时的保存检查覆盖所有后台工作区。 | switch_workspace_to 在切走前 checkpoint(false) 并把旧 DesktopState 压入 hosts.parked；本地工作区按 WorkspaceKey::Local(canonical path) 去重恢复，原标签页、脏草稿、agent 会话、输入草稿和文件状态都在 parked 中保留，切回原样恢复。首次打开的新本地目录由 Self::new 创建，tabs/agent_active_session_id/prompt 为空且右侧抽屉关闭。window_dirty、request_close、request_quit、save_window 和退出弹窗都遍历当前与 parked 工作区；switching_local_workspaces_parks_and_restores_each_workspace 与 quit_prompt_includes_dirty_tabs_from_parked_local_workspace 覆盖保留、恢复与退出保存。 |
| A3 | passed | brief.md | 选择远程工作区时沿用现有 SSH 连接和重连行为，切换后与本地工作区一样后台保留并可切回，不产生重复工作区状态。 | 远程工作区复用 DaemonClientHandle::start_remote 与 set_initial_remote，open_remote_workspace 沿用未连接时 client.reconnect() 的行为；后台保留按 WorkspaceKey::Remote(RemoteTarget) 匹配，重复选择同一目标恢复已有 parked 状态而不是新增。remote_workspaces_switch_and_deduplicate_in_background 覆盖两台远程工作区切换、各自输入草稿保留及切回 A 后 parked 数量不增长。 |
| A4 | passed | brief.md | 点击“新建项目”打开居中弹窗，弹窗有“此计算机/远程”切换和“跳过”；“此计算机”通过系统文件夹选择器选择目录，选择后可打开项目并加入持久化最近项目、切换到新工作区的新会话；目录不可用时在弹窗内提示且不崩溃。 | 新建项目弹窗有本机/远程分段和跳过；本机页通过 tx.open_folder(FileDialogOptions) 调系统文件夹选择器，选择结果写入 dialog.local_path；点击打开项目调用 open_local_project 对目录 canonicalize 与 is_dir 校验，失败把错误写入 new_project.error 留在弹窗内；成功则走 switch_workspace_to 进入新空会话并经 enable_recovery/touch_recent 写入 recent.json。new_project_modal_validates_folder_and_opens_host_manager 与 switching_local_workspaces_parks_and_restores_each_workspace 覆盖目录选择、打开、错误提示和最近项目恢复。 |
| A5 | passed | brief.md | “远程”页列出已有 SSH 主机/远端工作区并可选择连接，没有配置时提示并可进入已有主机管理；点击“跳过”关闭弹窗且保持当前工作区不变。 | 远程页列出 hosts.saved_hosts() 的已配置主机并可点击直接进入对应远程工作区；无配置时显示说明并提供添加主机按钮，可进入既有 SSH 主机管理，保存主机或按 Esc 关闭主机管理后仍回到新建项目弹窗。两页的跳过按钮只关闭 new_project 并保持当前工作区不变。new_project_modal_lists_and_opens_saved_remote_host 与 new_project_modal_validates_folder_and_opens_host_manager 覆盖主机列表、主机管理往返和跳过不改工作区。 |
| A6 | passed | brief.md | “无项目”可从菜单进入，输入区显示“无项目”，可以正常发送消息并保留独立会话历史与新建会话；文件树、Git、LSP、终端和 `@` 工作区文件引用等不暴露用户目录；无项目运行目录位于应用数据下，不指向用户的任何项目。 | 无项目使用 state_dir 下固定 no-project-workspace 目录并通过 private_dir 创建，workspace_tree=None；project() 返回无项目，输入区切换为无项目图标与占位文案。show_tab/activate_tab 阻止文件、审阅、远程、传输、Git、终端和 LSP 标签，open_file 拒绝打开磁盘文件，快捷菜单禁用引用文件、文件和审阅；输入仍可编辑且 whole_workspace() 为真，固定目录使对话会话与新建会话独立保存在应用数据下。no_project_isolates_workspace_tools_and_can_switch_back 覆盖目录位置、各抽屉拦截、快捷引用禁用、输入可用与切回原本地工作区恢复原状态。 |
| A7 | passed | brief.md | 在本地、远程和无项目状态下点击输入区工作区按钮都只弹出切换浮层；右侧文件预览仍可从既有文件入口打开；切换菜单和创建项目弹窗在 1280x800 与窄窗下都不超出窗口，支持 Esc 和点击外部关闭。 | 本地、远程和无项目下输入区始终渲染同一个 composer-project，点击都只切到 Workspace 浮层；文件预览仍通过原有文件入口（快捷键、命令、文件菜单或快捷菜单中的文件）打开。浮层宽度按窗口收缩并限制最大高度可滚动，弹窗复用居中 files::modal 并在窄窗缩小边距；composer_workspace_button_opens_anchored_switcher_not_file_drawer、workspace_menu_with_many_entries_stays_inside_window、new_project_modal_fits_narrow_window 覆盖 1280 与 390 边界、密集菜单、Esc 关闭，外部点击关闭复用现有 modal_tx/modal 行为。 |
| A8 | passed | brief.md | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --all-features` 通过；新增的 headless UI 测试覆盖上述工作区入口、创建项目、无项目和状态保留行为。 | 本轮实际执行 cargo fmt --all -- --check（EXIT=0）、cargo clippy --workspace --all-targets -- -D warnings（零警告 EXIT=0）、ui::tests_v3::workspaces（9/9），并在普通 Windows 进程串行执行 cargo test --workspace --all-features -- --test-threads=1，408 通过 / 0 失败 / 0 忽略 / EXIT=0；新增 headless 测试覆盖工作区入口与边界、新建项目、无项目隔离、状态保留和后台退出保存检查。 |

## Checks

| Agent-reported check | Result | Execution and evidence | Acceptance | Why it ran |
| --- | --- | --- | --- | --- |
| cargo fmt --all -- --check | passed | EXIT=0 | A8 | — |
| cargo clippy --workspace --all-targets -- -D warnings | passed | 零警告，EXIT=0 | A8 | — |
| cargo test -p harnix-desktop --lib ui::tests_v3::workspaces | passed | 9 passed / 0 failed / 0 ignored | A1, A2, A3, A4, A5, A6, A7, A8 | — |
| 干净 Windows 进程串行全量 cargo test --workspace --all-features -- --test-threads=1 | passed | 408 passed / 0 failed / 0 ignored / EXIT=0；日志 %LOCALAPPDATA%\Temp\harnix-workspace-switcher-full.log | A1, A2, A3, A4, A5, A6, A7, A8 | — |

### Builder-reported evidence

These are Builder reports, not Runtime check receipts or independent verification results.

- cargo fmt --all -- --check: passed — EXIT=0
- cargo clippy --workspace --all-targets -- -D warnings: passed — 零警告，EXIT=0
- cargo test -p harnix-desktop --lib ui::tests_v3::workspaces: passed — 9 passed / 0 failed / 0 ignored，覆盖工作区入口浮层与 1280/390 边界、密集菜单、本地与远程切换及去重、新建项目校验与主机管理、无项目隔离、退出保存检查覆盖 parked 本地工作区
- 干净 Windows 进程串行全量 cargo test --workspace --all-features -- --test-threads=1: passed — 408 passed / 0 failed / 0 ignored / EXIT=0；日志 %LOCALAPPDATA%\Temp\harnix-workspace-switcher-full.log
- Known limitation: 远程工作区切换的后台保留与去重由 headless UI 测试覆盖；没有连接真实 SSH 远端做人工冒烟。
- Known limitation: 当前代理进程被 Doubao Local 沙箱注入时直接运行 PTY 用例会返回 CreatePseudoConsole 0x80070006，全量串行测试改在普通 Windows 进程执行并通过，未修改 PTY 实现。
- Known limitation: docs/comet/changes/composer-workspace-switcher/specs/documentation-structure 为早期误关联留下的空规格，待归档前按 Comet 流程处理，不属于本次代码范围。

## Blockers

- **user**: Verification passed; user acceptance is required before Archive. — next: `await-user`

## Risks and skipped work

- 没有连接真实 SSH 远端或启动真实桌面窗口做人工冒烟；远程切换与视觉边界由 headless UI 测试覆盖。
- docs/comet/changes/composer-workspace-switcher/specs/documentation-structure 是早期误关联留下的空规格，归档前需要按 Comet 流程处理，不影响本次代码验收。

## Previous iterations

| Goal cycle | Iteration | Attempt | Outcome | Unresolved | Summary | Completed |
| ---: | ---: | ---: | --- | --- | --- | --- |
| 1 | 1 | 1 | pass | — | 逐项核对原始请求、Spec 与当前工作区实现后，A1-A8 全部通过：点击输入区工作区按钮打开贴按钮浮层，不再打开文件预览；本地/远程/无项目切换会后台保留原状态并在切回时恢复，新工作区使用空会话；新建项目弹窗支持本机目录校验、远程主机选择和跳过；无项目固定在应用数据目录并隔离工作区工具；设计文档已补充，fmt/clippy/9 项 headless 测试与 408 项全量串行测试全部通过。 | 2026-12-25T10:04:39.941Z |



## Conclusion

逐项核对原始请求、Spec 与当前工作区实现后，A1-A8 全部通过：点击输入区工作区按钮打开贴按钮浮层，不再打开文件预览；本地/远程/无项目切换会后台保留原状态并在切回时恢复，新工作区使用空会话；新建项目弹窗支持本机目录校验、远程主机选择和跳过；无项目固定在应用数据目录并隔离工作区工具；设计文档已补充，fmt/clippy/9 项 headless 测试与 408 项全量串行测试全部通过。
