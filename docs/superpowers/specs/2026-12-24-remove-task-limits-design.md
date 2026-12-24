# 取消单任务步数、Token 与调用次数上限——设计方案

日期：2026-12-24
状态：已确认并落地（2026-12-24）

## 要做什么，为什么

项目设置里不该有“单次任务步数与用量上限”。一个任务跑多久，由用户决定；任务是否结束，看它完成了、失败了，还是被用户停下，不靠事先设死的步数或 Token 预算自动截断。

这次把“单任务上限”从产品里彻底拿掉：设置界面、配置项、协议字段、运行时的步数循环上限、Token 熔断、隐藏的 40 次调用熔断、角色模板里的 `max_steps`，以及子代理工具内部的步数上限，全部取消。

## 现状

- 设置 → 模型与隐私 → 角色卡片底部有一行“单次任务步数与用量上限”，两个输入框（步 / tokens）。点“保存角色与预算设置”写入用户级 `config.toml` 的 `[agent] task_max_steps`（默认 24，范围 1..=100）和 `task_token_budget`（默认 500000，范围 1000..=10000000）。JSON Schema、配置校验 `validate()`、合并回退都带这两个字段。
- 桌面端通过 `AgentProviderConfigReq` / `AgentProviderConfigResp` 读写这两个值（prost tag 10/11 与 tag 9/10）。
- 会话请求 `AgentSessionTurnReq.max_steps`、内部 `SessionTurnRequest.max_steps` 与 `AgentRunRequest.max_steps`、无头入口 `harnixd --agent-run --max-steps`（`HeadlessAgentRunOptions.max_steps`）可以另外指定步数。
- 运行时步数上限按“请求 > 角色模板 `.harnix/agents/*.md` frontmatter 的 `max_steps` > `cfg.task_max_steps`”取值，`run_turn_core` 用 `for step in 0..max_steps` 控制循环。跑到上限时把任务状态写成 `max_steps_reached` 并结束。步数到 80%、Token 到 80% 各发一条 `budget_warning` 事件。
- `ResilientProvider::complete` 每次调模型前检查 `task_call_limit`（固定 40 次）和 `task_token_budget`，超过直接返回 Fatal（`TASK_CALL_LIMIT_EXCEEDED` / `TASK_TOKEN_BUDGET_EXCEEDED`），运行时也不允许这种错误切备用模型。`ResilientProvider` 里的 `calls_used`、`tokens_used` 只服务于这两个检查和回退时继承。
- 界面运行中显示“步骤 X/Y”，并行任务条显示“current/max”；`ActiveTaskInfo` 与协议 `AgentActiveTaskProto` 都带 `max_steps`。
- 子代理工具（`subagent_explore`、`subagent_review`、`subagent_worktree`）也自带内部步数（参数 `max_steps`，2..8 / 2..10），循环用 `for step in 0..max_steps`，并把 `task_call_limit` 设为 `max_steps + N`、`task_token_budget` 设为 `cfg.task_token_budget / 2`；工具 JSON Schema 和 `subagent_started` 事件/审计里都带 `max_steps`。按本次决定，这些也一并取消。
- 文档：`docs/requirements/agent.md` 的 FR-F12、FR-F24 写着“V1 单 agent 仅任务级预算与步数上限”；`docs/design/agent.md` 写到 80% 提醒、“步骤 X/Y”和 `--max-steps`；`docs/design/ui-prototype-v3.html` 的原型设置里有“单任务步数上限 · 80% 预算告警”示例行。

## 目标

1. 设置界面不再出现单次任务步数、Token 上限的输入项；相关界面状态字段、保存与回填逻辑删除。
2. 配置结构、JSON Schema、校验、合并逻辑不再有 `task_max_steps` / `task_token_budget`。旧 `config.toml` 里残留这两个键时被忽略，不报错。
3. 协议删字段：`AgentProviderConfigReq` 去掉 `task_max_steps`、`task_token_budget`；`AgentProviderConfigResp` 同样；`AgentSessionTurnReq` 去掉 `max_steps`；`AgentActiveTaskProto` 去掉 `max_steps`。其他字段 tag 保持不变。
4. 运行时主任务循环不再有步数上限；删掉 80% 步数与 Token 提醒；删掉 `max_steps_reached` 状态出口；删掉 `ProviderConfig.task_token_budget`、`task_call_limit` 及两处熔断检查、`ResilientProvider` 的 `calls_used` / `tokens_used`。主任务只在完成、失败、用户取消或暂停、循环保护（重复失败拦截、只读重复熔断）等正常出口结束。
5. 角色模板 `RoleProfile.max_steps` 与 `.harnix/agents/*.md` 的 `max_steps` 解析删除。模板里写了 `max_steps` 会被当作未知键忽略，不生效也不报错。
6. 界面只显示当前步数：运行状态显示“步骤 N · 正在执行…”，并行任务条显示当前步骤数；不再出现“/总数”。
7. 三个子代理工具的 `max_steps` 参数、循环步数上限、`subagent_started` 事件与审计里的 `max_steps` 一并删除：工具 JSON Schema 去掉 `max_steps` 属性，循环改成无界，直到模型给出最终答复、用户取消或调用出错。子代理的只读工具子集、禁嵌套、取消信号、Token 计入父任务/会话总账这些行为保留。
8. `harnixd --agent-run --max-steps`、`HeadlessAgentRunOptions.max_steps` 删除；`experiments/agent-self-development` 里用 `--max-steps` 打断任务的调用同步处理。
9. 规格同步：`docs/requirements/agent.md`（FR-F12、FR-F24 与正文里任务级步数/预算上限的说法）、`docs/design/agent.md`（80% 提醒、“步骤 X/Y”、`--max-steps` 的描述）、`docs/design/ui-prototype-v3.html` 的示例设置行；`docs/decisions.md` 新增一条 D70 记录本次决定。

## 非目标

- 不删上下文窗口管理、自动压缩、重复失败检测、只读重复熔断——它们防的是上下文超长和原地打转，不是单任务步数或 Token 上限。
- 不删子代理的只读工具子集、禁嵌套、取消信号和 Token 计入父任务/会话总账。
- 不删 `max_retries`（单次 HTTP 调用的重试次数）和 `max_grants_per_task`（授权申请次数上限）。
- 不删会话累计 Token 用量的展示和 `TaskProvenance` 的用量统计。
- 不改模型单次回复的 `max_tokens: 8192`（单次输出长度，与任务预算无关）。

## 约束

- 所有 crate 继续 `unsafe_code = forbid`。
- 协议只删字段，不重排其他字段的 tag；prost 默认忽略未知字段，旧客户端或服务端发来被删字段不会报错。
- 不新增依赖。
- 提交前三条命令全过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --all-features`。

## 考虑过的做法

1. **只删设置行**，保留字段与默认上限（24 步 / 50 万 Token）：改动最小，但任务仍会在 24 步或 50 万 Token 时停住，用户还改不了；和“不应该有这个设置”对不上。放弃。
2. **彻底取消单任务上限**（选中）：界面、配置、协议、运行时循环、Token 与调用次数熔断、角色模板 `max_steps`、子代理内部步数一起删。改动跨 5 个 crate 与文档、测试。
3. **删设置但内部保留很高的保底**（如 200 步 / 500 万 Token）：能防模型原地烧钱，但用户看不到也改不了，跑到那个数仍会停；等于把用户不想要的限制藏起来。放弃。

选 2：任务跑多久只由用户和完成/失败条件决定。以后若要做成本保护，应该作为显式功能重新设计，而不是藏一个上限。

## 已定下的细节

- 主循环：`for step in 0..max_steps` 改成 `loop` 加本地计数 `step: u32`（从 0 开始，每轮末尾加 1）。循环内原来带 `step + 1 < max_steps` 的三处条件——插话注入、验证提醒、项目钩子提醒——去掉步数条件；后两处仍由 `verification_nudged` / `stop_hook_nudged` 保证只触发一次。
- `step_progress` 事件两处发送：detail 去掉 `max_steps` 键，保留 `session_id`、`step`、`active_context_tokens`、`context_window_tokens`；摘要文字从“步骤 X/Y”改为“步骤 X”。
- 任务状态取值不再有 `max_steps_reached`；`run_turn_core` 循环结束后原来写这个状态的那段代码删除（循环改成无界后靠循环内的 `return` 退出，这段代码不会走到）。
- `ActiveTaskInfo` 与 `AgentActiveTaskProto` 去掉 `max_steps`，保留 `current_step`。桌面端删 `agent_current_max_steps` 字段，显示改为“步骤 N · …”；并行任务条有 `current_step > 0` 时显示“第 N 步”。
- 桌面端事件处理去掉 `budget_warning` 分支和“任务用量提醒”文案；`model_fallback`、`role_warning` 保留。
- 配置兼容：`AgentConfig` 没有 `deny_unknown_fields`，旧 `config.toml` 的两个键读取时被忽略，不需要迁移代码；保存配置后不再写出这两个键。
- 角色模板兼容：frontmatter 的 `max_steps` 行按未知键忽略。
- `ResilientProvider`：删 `task_call_limit`、`task_token_budget` 字段和 `complete()` 开头的两段检查；删 `calls_used`、`tokens_used` 字段及 runtime 回退处对它们的继承赋值。
- 子代理：`tool_subagent_explore`、`tool_subagent_review`、`tool_subagent_worktree` 三个函数删掉从参数读 `max_steps` 和 `clamp` 的代码；删掉设置 `sub_cfg.task_call_limit` / `sub_cfg.task_token_budget` 的两行（字段已删）；`subagent_started` 的事件与审计 detail 去掉 `max_steps`（`subagent_completed` 的 `steps` 保留，表示实际走了几步）。三个循环从 `for step in 0..max_steps` 改成 `loop`，`steps_used` 变成每轮加 1；删掉循环末尾 `if step + 1 == max_steps { final_text = ... }` 的截断处理——模型给出最终答复时本来就在 `calls.is_empty()` 分支里记录 `final_text` 并 `break`。三个工具定义里 JSON Schema 的 `max_steps` 属性删掉。runtime 测试里给子代理传的 `"max_steps": 3` 参数值同步删掉。
- 无头入口：`harnixd` 删除 `--max-steps` 参数、usage 文本；`HeadlessAgentRunOptions` 删除 `max_steps`。`experiments/agent-self-development/eval_harnix.py` 删掉 `--max-steps` 选项与传递，`test_eval_harnix.py` 里依赖它的断言同步改掉。
- 规格文档按“目标 9”同步。

## 留给实现的决定

- `loop` 改写后 `step` 在哪里递增、借用怎么组织，只要语义一致即可。
- 桌面端“步骤 N”中英文文案的具体措辞。
- 测试里只为给循环设小上限而写的 `max_steps: Some(n)` 直接删字段；专门验证 `budget_warning`、`max_steps_reached` 的断言随功能删除，或改测别的行为（计划里逐条列）。

## 验收标准

1. 设置 → 模型与隐私页没有“单次任务步数与用量上限”这一行；生产代码（不含测试里的负向断言和旧配置/旧模板夹具）中 `rg "单次任务步数与用量上限|task_max_steps|task_token_budget|max_steps_reached|budget_warning|max_steps"` 在 `crates/` 下无结果。负向测试和夹具保留这些字面量，用于证明旧键被忽略或字段不再暴露。
2. 保存角色设置后，用户 `config.toml` 的 `[agent]` 段没有 `task_max_steps`、`task_token_budget`；手动往配置里写这两个键，加载不报错、不影响运行。
3. mock 一个需要超过 24 步才给出最终答复的任务，能一直跑到 `completed`，不出现 `max_steps_reached`。
4. mock 返回的累计 usage 超过 50 万 Token 后任务仍能继续；不再出现 `TASK_TOKEN_BUDGET_EXCEEDED`、`TASK_CALL_LIMIT_EXCEEDED`。
5. `.harnix/agents/*.md` 里写了 `max_steps: 1` 的自定义角色，跑多步任务不被第 1 步截断，加载无警告。
6. 三个子代理工具的参数定义里没有 `max_steps`；mock 子代理连续调用工具超过原来默认上限（6 步）后再给出结论，能拿到完整结论、不被中途截断；`subagent_started` 事件里没有 `max_steps`，`subagent_completed` 的 `steps` 是实际步数；取消信号仍能中断子代理。
7. 运行中界面显示“步骤 3 · …”，没有“/总数”；并行任务条没有“/总数”。
8. `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --all-features` 全部通过。
9. 文档同步完成：requirements / design / decisions / 原型 HTML 里不再有任务级步数或 Token 上限、“步骤 X/Y”、子代理步数上限的说法。

## 影响文件（预估）

- `crates/harnix-workspace/src/config.rs`
- `crates/harnix-protocol/src/messages.rs`
- `crates/harnix-agent/src/roles.rs`
- `crates/harnix-agent/src/provider.rs`
- `crates/harnix-agent/src/runtime.rs`
- `crates/harnixd/src/main.rs`
- `crates/harnixd/src/agent.rs`
- `crates/harnix-desktop/src/ui.rs`
- `crates/harnixd/tests/m4b1_daily_driver.rs`、`m4b2_mcp.rs`、`m4b2b_tools_context.rs`、`m4b2c_session_ops.rs`、`m4b2d_role_routing.rs`、`m4b2e_diff_and_grant_upgrade.rs`
- `crates/harnix-desktop/src/ui/tests_v3.rs`、`crates/harnix-desktop/tests/m3_remote.rs`
- `docs/requirements/agent.md`、`docs/design/agent.md`、`docs/decisions.md`、`docs/design/ui-prototype-v3.html`
- `experiments/agent-self-development/eval_harnix.py`、`test_eval_harnix.py`