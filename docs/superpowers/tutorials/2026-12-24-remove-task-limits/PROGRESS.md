# PROGRESS

- **功能**：取消单任务上限（步数 / Token / 调用次数 / 子代理步数）
- **spec**：`docs/superpowers/specs/2026-12-24-remove-task-limits-design.md`
- **计划**：`docs/superpowers/plans/2026-12-24-remove-task-limits.md`
- **教程目录**：`docs/superpowers/tutorials/2026-12-24-remove-task-limits/`
- **当前阶段**：4 / 4（已完成）
- **下一动作**：无。用户 2026-12-24 改口“这一次你来帮我做吧，做完之后自己验收”，四个阶段由 AI 代写并完成自验；教程目录冻结。

## 基线

| 阶段 | 开始 | 结束 |
|---|---|---|
| 1 | `HEAD=766c7201952d3175ef37a0eff0754d4eab84e5ab`；未跟踪：`.agents/`、`.oil-ui/`、`docs/superpowers/`、`skills-lock.json` | `5a182b3`（阶段 1 功能）+ `7acf665`（Windows clippy 环境修复），7 个文件 |
| 2 | `HEAD=7acf665`；工作区干净（仅上述基线未跟踪项） | 与阶段 3 合并提交 `7b9fb1a` |
| 3 | 同上 | `7b9fb1a`，13 个文件，+51/−251 |
| 4 | `HEAD=7b9fb1a` | `ccc8484`（文档）、`a95db72`（评测脚本） |

最终 `git status --porcelain` 只剩基线未跟踪项：`.agents/`、`.oil-ui/`、`docs/superpowers/`、`skills-lock.json`。

## 阶段表

| 阶段 | 状态 | 文档 | 验收命令 | 结果 | 实现文件 | 与文档的偏离 |
|---|---|---|---|---|---|---|
| 1 | passed | `01-runtime-unbounded.md` | 阶段文档“验收清单”+ 三条全量命令 | `cargo fmt --all -- --check` 退出 0；`cargo clippy --workspace --all-targets -- -D warnings` 退出 0；`cargo test -p harnix-agent --lib -- <7 条目标测试>` → 7 passed；`cargo test -p harnix-agent --lib` → 49 passed / 15 failed（改动前基线 `git stash` 对照 45 passed / 同 15 failed，15 个均为 Windows 预存失败）；`target\debug\harnixd.exe --max-steps 3` 退出 2，stderr 首行 `未知参数: --max-steps`；`rg "max_steps_reached\|budget_warning\|TASK_TOKEN_BUDGET_EXCEEDED\|TASK_CALL_LIMIT_EXCEEDED" crates/harnix-agent/src crates/harnixd/src` 无生产代码结果；`compare_stage.py` 退出 3：66 个片段块需人工比对，逐块核对 62 块与实现逐字一致，4 块为教程里的中间态片段（见修订记录） | `roles.rs`、`provider.rs`、`runtime.rs`、`harnixd/src/agent.rs`、`harnixd/src/main.rs`、`crates/harnixd/tests/m4b2b_tools_context.rs`、`crates/harnixd/tests/m4b2d_role_routing.rs` | 写法差异：review 循环锁用 `Ordering::Relaxed`；新测试不写 `max_steps: Some(...)`；3 处 Windows-only 预存 clippy 警告加 `cfg_attr`/`cfg(unix)`（`7acf665`）；教程“start_session_turn/run_once 中 max_steps 计算”与“handle_status 构造 AgentActiveTaskProto”是中间态，后续任务按计划删掉 |
| 2 | passed | 计划 Task 7–8（未单独写教程） | `cargo test --workspace --all-features --no-fail-fast` | 8 个测试文件删掉已删除字段的字面量；`cargo check --workspace --all-targets` 退出 0；`m4b2c_session_ops` 1 passed、`m4b2d_role_routing` 2 passed、`m3_remote` 3 passed；全量套件中失败的集成测试均为 Windows 预存环境问题（CRLF、沙箱不可用、缺 gopls/go/ts-language-server、PTY、路径分隔符） | `crates/harnixd/tests/{m4b1_daily_driver,m4b2_mcp,m4b2b_tools_context,m4b2c_session_ops,m4b2d_role_routing,m4b2e_diff_and_grant_upgrade}.rs`、`crates/harnix-desktop/tests/m3_remote.rs`、`crates/harnix-desktop/src/ui/tests_v3.rs` | 曾尝试在删字段后补 `..Default::default()`，clippy `needless_update` 报错（原字面量已列全字段），已全部删掉该补丁并改回直接删字段行 |
| 3 | passed | 计划 Task 9（未单独写教程） | `cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p harnix-workspace --lib config::tests`；桌面两条聚焦测试；`rg` 检查 | fmt 退出 0；clippy 退出 0；`config::tests` 3 passed（含新增 `legacy_task_budget_keys_are_ignored`）；`step_progress_and_context_window_pill_render_and_compact` 与 `workspace_parallel_tasks_bar_switches_starts_new_and_stops_specific_task` 均 ok；`crates/` 下 `task_max_steps\|task_token_budget\|max_steps_reached\|budget_warning\|单次任务步数与用量上限\|agent_current_max_steps\|agent_task_max_steps\|agent_task_token_budget` 只剩新配置测试与角色/事件“不含该字段”的负向断言（生产代码 0 处）；`harnix-desktop --lib` 109 passed / 2 failed（2 条失败已 `git stash` 回到基线复现：文件锁 `Os code 33`、`找不到 diag-agent-0`） | `config.rs`、`messages.rs`、`harnixd/src/agent.rs`、`ui.rs`、`ui/conversation.rs`、`ui/tests_v3.rs` | ① `conversation.rs` 原“会话累计用量 / 任务预算”胶囊改为只显示“会话累计用量”，不再读已删的预算输入框；② 并行任务条原来的 `2/24` 改为 `第 2 步` 后标签变宽，1280 宽下把“+ 并行任务”按钮挤出可点区（实测测试失败），给任务详情加 `max_w(80.)` 截断后按钮完整可见、测试通过；③ `agent.rs` 保存成功文案 “已保存角色模型路由与预算配置” 改为 “已保存角色模型路由配置” |
| 4 | passed | 计划 Task 10–12（未单独写教程） | `python -m unittest test_eval_harnix -v`；两条 `rg`；三条全量命令 | `python -m unittest test_eval_harnix -v` → 4 tests OK（含 Windows `.cmd` 包装修复）；`rg "max_steps\|--max-steps" docs/requirements/agent.md docs/design/agent.md docs/design/ui-prototype-v3.html experiments/agent-self-development` 无结果；`rg "TASK_TOKEN_BUDGET_EXCEEDED\|TASK_CALL_LIMIT_EXCEEDED\|token_budget\|call_limit" crates` 只剩 config 负向测试；全量 `cargo test --workspace --all-features --no-fail-fast` 退出 101，失败项见下方“全量测试说明” | `docs/requirements/agent.md`、`docs/design/agent.md`、`docs/decisions.md`、`docs/design/ui-prototype-v3.html`、`experiments/agent-self-development/eval_harnix.py`、`test_eval_harnix.py` | ① `docs/design/agent.md` 第 27 行“并发上限与任务预算联动熔断”改为“并发上限按配置节流（不设任务级 Token 或调用次数熔断，D70）”；② `docs/decisions.md` 标题/导语 69 条同步改成 70 条；③ `test_eval_harnix.py` 的假 `harnixd` 在 Windows 改用 `.cmd` 包 Python 脚本（原来靠 shebang 直接执行，Windows 必报 `WinError 193`） |

## 全量测试说明

`cargo test --workspace --all-features --no-fail-fast`（最终代码）退出 101：

- 通过：`harnix-core` 6、`harnix-theme` 3、`harnix-workspace` 8、`harnix-editor` 9、`harnix-protocol` 13、`harnixd --lib` 7、`daemon_lifecycle` 2、`m3_remote` 3、`m4b2c_session_ops` 1、`m4b2d_role_routing` 2，以及 `harnix-desktop --lib` 109/111。
- 失败均为 Windows 主机预存环境问题，与本改动无关：`harnix-agent --lib` 15 项（与改动前 `git stash` 基线同一批，见阶段 1 记录）；`harnix-desktop --lib` 2 项（已回基线复现）；`harnixd` 集成套件 `m25_dogfood` 2、`m2_services` 5、`m3_services` 2、`m4a_agent` 3、`m4b1_daily_driver` 1、`m4b2_mcp` 1、`m4b2b_tools_context` 5（`long_session_over_30_steps_with_compaction_and_recovery` 在改动前基线同样失败于 `verification_status: failed != verified`，压缩与 ≥32 步断言均已通过）、`m4b2e_diff_and_grant_upgrade` 1——报错均为 CRLF 断言、`windows-unsupported-tier1` 沙箱不可用、缺 gopls/go/ts-language-server、PTY 握手失败、文件锁、Windows 路径分隔符。

## 验收标准核对（spec 第 78–88 行）

| 条 | 结论 | 证据 |
|---|---|---|
| 1 设置页无该行、`crates/` 无残留 | 通过（生产代码 0 处；测试保留负向断言） | 阶段 3 的 `rg` 结果只剩 `roles.rs` 旧模板夹具及“序列化不含 max_steps”、`runtime.rs` schema/事件“无 max_steps”断言、`config.rs` `legacy_task_budget_keys_are_ignored` 的旧键输入 |
| 2 保存不含两个键；旧键加载不报错 | 通过 | `config::tests::legacy_task_budget_keys_are_ignored` ok（无 `agent.*` 错误诊断、`default_provider=="deepseek"`、schema 无两键）；`schema_catches_invalid_values_and_defaults_stay_safe` ok |
| 3 超过 24 步仍 `completed`、无 `max_steps_reached` | 通过 | `runtime::tests::more_than_40_model_calls_do_not_fuse` ok（41 次工具调用后第 42 次终稿，`completed`）；`max_steps_reached` 生产代码 0 处 |
| 4 超 50 万 Token 仍继续、无两类熔断错误码 | 通过 | `runtime::tests::token_usage_over_old_budget_does_not_fuse` ok（首步 60 万输入 Token 后仍 `completed`）；`TASK_TOKEN_BUDGET_EXCEEDED`/`TASK_CALL_LIMIT_EXCEEDED` 0 处 |
| 5 `max_steps: 1` 自定义角色不截断、加载无警告 | 通过 | `roles::tests::frontmatter_fallbacks_and_capability_warnings` ok（模板含 `max_steps: 24`，解析忽略且序列化不含 `max_steps`；`load_roles` 返回角色无 `max_steps` 字段），代码里 frontmatter 分支已删 |
| 6 子代理无 `max_steps`、超旧上限能完成、取消保留 | 通过 | `runtime::tests::subagent_tool_schemas_have_no_max_steps`；`subagent_explore_past_old_step_cap_completes`（9 步完成 + 取消返回错误）；`subagent_review_and_worktree_isolate_edits_into_pending_patches`（review 与 worktree 各 8 步 / 7 工具完成，取消均返回错误）；取消信号/只读子集/禁嵌套代码未动 |
| 7 界面显示“步骤 N”、无 `/总数` | 通过 | `ui::tests_v3::step_progress_and_context_window_pill_render_and_compact` 新增渲染文本断言；`workspace_parallel_tasks_bar_switches_starts_new_and_stops_specific_task` 验证并行任务条完整显示详情（含工具名）且新建/停止按钮可点击；会话用量胶囊不再跳设置页 |
| 8 三条全量命令全过 | Windows 主机未全过（预存环境失败） | fmt 退出 0、clippy 退出 0；`cargo test` 退出 101，失败项已逐项核对为 Windows 预存环境问题（见上）；本次新增与受影响的 7 条 agent 单元测试、config 3 条、m4b2c/m4b2d/m3_remote 全部通过 |
| 9 文档同步 | 通过 | D70 已加；FR-F24、FR-F12、`docs/requirements/risks.md`、`docs/design/reuse-research.md` 与原型 HTML 已同步；`desktop-release.md` 与相关 `docs/reports/*` 历史记录加了 D70 说明 |

## 修订记录

| 日期 | 阶段 | 症状 | 原因 | 改了什么 |
|---|---|---|---|---|
| 2026-12-24 | 1 | `compare_stage.py` 退出 3，4 个片段块与最终文件不一致 | 教程按任务顺序写，含 Task 3 临时 `max_steps` 计算和占位 `max_steps: 0`，后续 Task 4–6 按计划删掉；新增测试最终不再传 `max_steps: Some(...)` | 不改教程（已冻结）；在阶段表记录 4 块均为预期中间态/写法差异 |
| 2026-12-24 | 2/3 | clippy `needless_update` | 先给测试字面量补 `..Default::default()`，但原字面量已列全字段 | 删掉 44 处补丁，直接删字段行；已同步记录 |
| 2026-12-24 | 3 | `workspace_parallel_tasks_bar_switches_starts_new_and_stops_specific_task` 失败：点击“+ 并行任务”没反应 | “第 2 步”比“2/24”宽，1280 宽视口里按钮被 `scroll_x` 挤出可点区 | 并行任务详情 `hint` 加 `max_w(80.).truncate()`，按钮回到可见区；重跑该测试 ok |
| 2026-12-24 | 4 | `test_eval_harnix` 在 Windows `WinError 193` | 假 `harnixd` 是带 shebang 的 Python 脚本，Windows `CreateProcess` 不能直接执行 | Windows 下写 `.cmd` 包装 `sys.executable` + 脚本；4 条测试全过 |
| 2026-12-24 | 评审修复 | 对抗评审发现：FR-F12/风险表/复用研究仍有旧上限说法；并行任务条 `max_w(80.)` 会截掉当前工具名；步骤进度测试未断言渲染文本；子代理取消与 review/worktree 超旧上限缺测试；会话用量胶囊仍跳模型设置 | 按评审推荐方案修复 | 同步 FR-F12、R19、复用研究、历史文档说明；并行任务条改两行卡片去掉固定 80px；会话用量胶囊去掉点击；补步骤渲染、子代理取消与 8 步回归断言；spec 验收第 1 条注明测试负向夹具保留字面量 |

## 涟漪

| 契约变更 | 受影响阶段 | 回验结果 |
|---|---|---|
| 删 `AgentConfig.task_max_steps/task_token_budget`（含 Default/JSON Schema/validate/合并兜底） | 3 | config 3 passed；旧键测试通过 |
| 删协议 6 字段：`AgentActiveTaskProto.max_steps`、`AgentSessionTurnReq.max_steps`、`AgentProviderConfigReq/Resp.task_max_steps/task_token_budget` | 2、3、4 | `cargo check --workspace --all-targets` 通过；m4b2c/m4b2d/m3_remote 通过；eval 脚本去掉 `--max-steps` 并通过 unittest |
| 删 `Runtime`/`ProviderConfig` 上限字段与 `TASK_*_EXCEEDED` 错误码 | 1、4 | 7 条目标测试通过；rg 无生产残留 |
| 删 `HeadlessAgentRunOptions.max_steps` 与 `harnixd --agent-run --max-steps` | 1、4 | `harnixd --max-steps 3` 报未知参数；eval 脚本与测试同步 |