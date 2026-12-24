# 取消单任务上限（步数 / Token / 调用次数 / 子代理步数）实施计划

> 本计划由 guided-implementation 消费：不执行，代码由用户写。

**Goal:** 彻底去掉产品里的单任务上限：界面上的步数/Token 设置、配置项、协议字段、主循环步数上限、Token 与 40 次调用熔断、角色模板 `max_steps`、子代理工具内部步数上限全部删除。任务只由完成、失败、用户取消或暂停、已有的循环保护（重复失败拦截、只读重复熔断）结束。

**Architecture:** 分四个阶段。阶段 1 在 `harnix-agent` 内核做无界循环与熔断移除，同时改 `harnixd` 的手工映射和受影响的两个集成测试文件；阶段 2 先把集成测试与 UI 测试里的协议字面量改成用 `..Default::default()` 省略上限字段（行为不变，纯为删字段扫清编译依赖）；阶段 3 一次性删掉配置、协议、服务端读写和桌面设置项（Rust 结构体删字段必须同一批改完所有构造点，所以合成一个任务）；阶段 4 同步文档、评测脚本并做全局验收。

**Tech Stack:** Rust 1.100.1 workspace（`harnix-agent`、`harnix-workspace`、`harnix-protocol`、`harnixd`、`harnix-desktop`），prost protobuf，Python 3 评测脚本。

**Spec:** [`docs/superpowers/specs/2026-12-24-remove-task-limits-design.md`](../specs/2026-12-24-remove-task-limits-design.md)

## Global Constraints

- 改动都在 `F:\ws\harnix`；每次提交用 `git commit -s`。
- 不新增依赖；各 crate 维持 `unsafe_code = forbid`。
- 协议只删字段，其他字段的 tag 不动。
- 主任务循环与三个子代理循环一律用 `for step in 0u32..` 替换 `for step in 0..max_steps`，保留 `step + 1` 表示“第几步”的原语义，不改成手工计数的 `loop`（`continue` 会跳过手工自增，现有 `step + 1 < max_steps` 三处逻辑也依赖原语义）。
- 文案用白话中文；桌面端同步的英文走 `s.tr("中文", "English")`。
- 阶段 1–3 不碰 `docs/` 和 `experiments/`；文档与评测脚本统一在阶段 4 改。
- 每个阶段收尾跑三条命令并全过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --all-features`。

## Review Focus

- 超过原默认 24 步的任务不能被截断：Task 3 后，`m4b2b` 的 `long_session_over_30_steps_with_compaction_and_recovery` 删掉 `max_steps: Some(40)` 仍断言 `completed` 且助手消息 ≥32。
- 累计超过 50 万 Token 不能被熔断：Task 2 新增 `token_usage_over_old_budget_does_not_fuse`（mock 第一步 usage `prompt_tokens = 600000`，第二步给终稿，断言 `completed`）。
- 单任务超过 40 次模型调用不能被熔断：Task 2 新增 `more_than_40_model_calls_do_not_fuse`（mock 前 41 次返回标题各异的 `task_plan` 调用，第 42 次给终稿，断言 `completed` 且助手消息 ≥42）。
- 旧 `config.toml` 残留 `task_max_steps` / `task_token_budget` 不能报错：Task 9 新增 `legacy_task_budget_keys_are_ignored`（无 `level == "error"` 的 `agent.task_*` 诊断；JSON Schema 的 `agent.properties` 没有这两个键）。
- 子代理不能再按步数截断：Task 4 把 `subagent_explore` 测试脚本改成 8 步只读调用 + 第 9 步摘要（超过默认 6、也越过 clamp 上限 8），断言完成且 `subagent_completed` 的 `steps == 9`。
- 角色模板写 `max_steps: 1` 不生效：Task 1 的 `frontmatter_fallbacks_and_capability_warnings` 保留 `max_steps: 24` 行，断言 `RoleProfile` 序列化结果不含 `max_steps`、加载不报错。

---

### Task 1: 角色模板不再解析 max_steps

**Files:**
- Modify: `crates/harnix-agent/src/roles.rs`
- Modify: `crates/harnix-agent/src/runtime.rs`（只改 `start_session_turn` 与 `run_once` 两处 `.or(prepared.role_profile.max_steps)`）

**Interfaces:**
- Produces: `RoleProfile` 无 `max_steps` 字段；`ParsedRoleFrontmatter` 无 `max_steps` 字段。（`SessionTurnRequest.max_steps` 与 `AgentRuntimeConfig.task_max_steps` 本任务先留着，Task 3 再删。）

- [ ] **Step 1: 改测试（先红）** 在 `roles.rs` 的 `frontmatter_fallbacks_max_steps_and_capability_warnings` 里：保留 frontmatter 文本中的 `max_steps: 24` 行，删掉 `assert_eq!(fm.max_steps, Some(24))`，加断言 `!serde_json::to_string(&role).unwrap().contains("max_steps")`；测试改名为 `frontmatter_fallbacks_and_capability_warnings`。
- [ ] **Step 2: Run** `cargo test -p harnix-agent roles::` → FAIL（字段还在，序列化含 `max_steps`）。
- [ ] **Step 3: Implement** 删 `RoleProfile.max_steps` 与 5 个预设角色的 `max_steps: None`；删 `ParsedRoleFrontmatter.max_steps`、`"max_steps" => {...}` 分支、`load_roles` 里的 `max_steps: fm.max_steps`；runtime 两处改成 `req.max_steps.unwrap_or(cfg.task_max_steps).max(1)`（临时，Task 3 整体删）。
- [ ] **Step 4: Run** `cargo test -p harnix-agent roles::` → PASS。
- [ ] **Step 5: Commit** `git add crates/harnix-agent/src/roles.rs crates/harnix-agent/src/runtime.rs && git commit -s -m "refactor(agent): 角色模板不再解析 max_steps"`。

### Task 2: 去掉 Token 预算与 40 次调用熔断

**Files:**
- Modify: `crates/harnix-agent/src/provider.rs`
- Modify: `crates/harnix-agent/src/runtime.rs`

**Interfaces:**
- `ProviderConfig` 删 `task_token_budget: u64`、`task_call_limit: u32` 及默认值 `500_000`、`40`。
- `ResilientProvider` 删 `calls_used: u32`、`tokens_used: u64`；`complete()` 不再做任何任务级检查。

- [ ] **Step 1: 加两条测试（先红）** 在 `runtime.rs` 的测试模块（仿 `fs_write_step_progress_and_multilang_project_context` 的 `spawn_sse` 写法）新增：
  - `token_usage_over_old_budget_does_not_fuse`：mock 第 1 步返回 `fs_list` 工具调用并把该条 SSE 的 `usage.prompt_tokens` 设为 `600000`，第 2 步返回终稿；`start_session_turn` 后等到 provenance 状态非 `running`，断言 `status == "completed"`。
  - `more_than_40_model_calls_do_not_fuse`：mock 生成 42 条回复，前 41 条都是 `task_plan` 工具调用（`steps: [{"id":"1","title":"s{i}","status":"in_progress"}]`，`i` 从 1 到 41），第 42 条返回终稿；断言 `completed` 且 `prov.messages` 里 `ChatRole::Assistant` 条数 ≥ 42。
- [ ] **Step 2: Run** `cargo test -p harnix-agent token_usage_over_old_budget_does_not_fuse more_than_40_model_calls_do_not_fuse` → FAIL（`TASK_TOKEN_BUDGET_EXCEEDED` / `TASK_CALL_LIMIT_EXCEEDED`，任务 failed）。
- [ ] **Step 3: Implement**
  - `provider.rs`：删 `ProviderConfig` 两字段与两行默认值；删 `ResilientProvider` 两字段、`new()` 两行初始化、`complete()` 开头的两段检查、循环里的 `calls_used += 1` 与 `tokens_used = ...`；注释“三类错误退避重试与单任务调用/Token 熔断”改为“三类错误退避重试”。
  - `runtime.rs` 删：`prepare_turn_context` 里的 `provider_cfg.task_token_budget = ...`；回退处的 `fb_cfg.task_token_budget = ...`、`next_resilient.calls_used/tokens_used = ...` 两行；`eligible_for_fallback` 匹配里 `TASK_TOKEN_BUDGET_EXCEEDED` / `TASK_CALL_LIMIT_EXCEEDED` 两个字面量；`token_budget_warned` 声明与 80% Token 提醒块；三个子代理函数里的 `sub_cfg.task_call_limit = ...` 与 `sub_cfg.task_token_budget = ...`。
- [ ] **Step 4: Run** `cargo test -p harnix-agent` → PASS。
- [ ] **Step 5: Commit** `git add crates/harnix-agent/src/provider.rs crates/harnix-agent/src/runtime.rs && git commit -s -m "feat(agent): 去掉 Token 预算与调用次数熔断"`。

### Task 3: 主任务循环无界，删请求/配置里的 max_steps

**Files:**
- Modify: `crates/harnix-agent/src/runtime.rs`
- Modify: `crates/harnixd/src/agent.rs`
- Modify: `crates/harnixd/tests/m4b2b_tools_context.rs`

**Interfaces:**
- `SessionTurnRequest`、`AgentRunRequest` 删 `max_steps: Option<u32>`。
- `AgentRuntimeConfig` 删 `task_max_steps: u32`、`task_token_budget: u64`；`ActiveTaskInfo` 删 `max_steps`；`run_turn_core` 形参删 `max_steps: u32`。
- `step_progress` 事件 detail 只留 `session_id`/`step`/`active_context_tokens`/`context_window_tokens`，delta 为 `步骤 N`。

- [ ] **Step 1: 改测试（先红）** `runtime.rs` 测试里 20 处 `SessionTurnRequest`/`AgentRunRequest` 字面量删 `max_steps: Some(...)`；`fs_write_step_progress_and_multilang_project_context` 的 `assert_eq!(v["max_steps"], 6)` 改为 `assert!(v.get("max_steps").is_none())`。`m4b2b` 第 645 行左右的 `SessionTurnRequest` 字面量删 `max_steps: Some(1)`。
- [ ] **Step 2: Run** `cargo test -p harnix-agent fs_write_step_progress_and_multilang_project_context` → FAIL（detail 里还有 `max_steps`）。
- [ ] **Step 3: Implement**
  - `runtime.rs`：删四个结构字段（`SessionTurnRequest.max_steps`、`AgentRunRequest.max_steps`、`AgentRuntimeConfig.task_max_steps/task_token_budget` 与 `Default` 两行、`ActiveTaskInfo.max_steps`）；`start_session_turn` 删 `max_steps` 解析（`.or(...).unwrap_or(...).max(1)` 整段）、`ActiveTaskInfo` 初始化的 `max_steps,`、`run_turn_core` 传参；`run_once` 同样删解析与传参；`run_turn_core` 签名删 `max_steps: u32`。
  - 循环：`for step in 0..max_steps {` → `for step in 0u32.. {`；删步数 80% 提醒块（`if !step_budget_warned && max_steps >= 2 && ...` 整块）与 `step_budget_warned` 声明；两处 `step_progress` 的 delta 改 `&format!("步骤 {}", step + 1)` 并删 `"max_steps": max_steps` 行；删 3 处 `step + 1 < max_steps` 条件（`calls.is_empty()` 里的是去掉 `if` 外壳保留内部 steers 逻辑，另两处只删这一行条件）。
  - 循环收尾：删掉循环后整段 `max_steps_reached` 逻辑，只保留最后一行 `Ok(())` 作为返回类型收尾（`for step in 0u32..` 是无限迭代，rustc 不会报 unreachable）。
  - `emit_event` 里 `step_progress` 分支删掉 `info.max_steps = ...` 两行（只保留 `current_step` 更新）。
  - `harnixd/src/agent.rs`：`map_agent_config` 删 `task_max_steps`/`task_token_budget` 两行；`SessionTurnRequest`/`AgentRunRequest` 构造（约 591、1360、2356 行）删 `max_steps` 行；`AgentActiveTaskProto` 构造（约 988 行）的 `max_steps: t.max_steps` 暂改为 `max_steps: 0`（阶段 3 删字段）。
- [ ] **Step 4: Run** `cargo test -p harnix-agent && cargo test -p harnixd --test m4b2b_tools_context long_session_over_30_steps_with_compaction_and_recovery` → PASS。
- [ ] **Step 5: Commit** `git add crates/harnix-agent/src/runtime.rs crates/harnixd/src/agent.rs crates/harnixd/tests/m4b2b_tools_context.rs && git commit -s -m "feat(agent): 主任务循环不再有步数上限"`。

### Task 4: 子代理工具去掉步数参数与上限

**Files:**
- Modify: `crates/harnix-agent/src/runtime.rs`

**Interfaces:**
- `tool_subagent_explore` / `tool_subagent_review` / `tool_subagent_worktree` 不再读取 `args["max_steps"]`；三者的 JSON Schema 无 `max_steps` 属性；`subagent_started` 事件/审计 detail 无 `max_steps`；`subagent_completed` 的 `steps` 保留。

- [ ] **Step 1: 改/加测试（先红）**
  - 把 `subagent_explore` 已有测试的 mock 脚本改成 8 次只读工具调用（读不同文件或不同范围）+ 第 9 次最终摘要；断言工具返回含摘要、`subagent_completed` 事件 `detail["steps"] == 9`。
  - 新增 `subagent_tool_schemas_have_no_max_steps`：遍历 `agent_tool_specs(...)` 里名字以 `subagent_` 开头的工具，断言 `input_schema["properties"].get("max_steps").is_none()`。
- [ ] **Step 2: Run** `cargo test -p harnix-agent subagent` → FAIL（默认 6 步截断；schema 里还有 `max_steps`）。
- [ ] **Step 3: Implement**
  - 三个 `tool_subagent_*`：删 `let max_steps = args.get("max_steps")...clamp(...)` 块；删 `subagent_started` 的审计与事件 detail 里 `"max_steps": max_steps`（每个工具两处）；`for step in 0..max_steps {` → `for step in 0u32.. {`；删循环末尾 `if step + 1 == max_steps { final_text = resp.text_concat(); }` 三行。
  - 工具定义（`agent_tool_specs` 里三个子代理工具）：删 JSON Schema 的 `"max_steps": { ... }` 属性。
  - 测试里给子代理传的 `"max_steps": 3` 入参（约 16547、18907、18927 行）删掉。
- [ ] **Step 4: Run** `cargo test -p harnix-agent subagent` → PASS。
- [ ] **Step 5: Commit** `git add crates/harnix-agent/src/runtime.rs && git commit -s -m "feat(agent): 子代理工具去掉步数上限"`。

### Task 5: 无头入口删掉 --max-steps

**Files:**
- Modify: `crates/harnixd/src/main.rs`
- Modify: `crates/harnixd/src/agent.rs`
- Modify: `crates/harnixd/tests/m4b2b_tools_context.rs`

**Interfaces:**
- `HeadlessAgentRunOptions` 删 `pub max_steps: Option<u32>`；CLI 不再解析 `--max-steps`。

- [ ] **Step 1: Implement** `main.rs`：usage 文本删 `[--max-steps <n>] `；删 `let mut max_steps` 与 `"--max-steps" => {...}` 分支；`HeadlessAgentRunOptions { ... }` 初始化删 `max_steps,`。`agent.rs` 删 `HeadlessAgentRunOptions.max_steps` 字段。`m4b2b` 里全部 `HeadlessAgentRunOptions` 字面量（9 处左右，含长会话测试的 `max_steps: Some(40)`）删 `max_steps: ...` 行。
- [ ] **Step 2: Verify** `cargo run -p harnixd -- --help` → 用法里没有 `--max-steps`；`cargo test -p harnixd --test m4b2b_tools_context` → PASS。
- [ ] **Step 3: Commit** `git add crates/harnixd/src/main.rs crates/harnixd/src/agent.rs crates/harnixd/tests/m4b2b_tools_context.rs && git commit -s -m "feat(harnixd): 无头入口删掉 --max-steps"`。

### Task 6: 更新 m4b2d 的预算告警断言并跑阶段 1 全量

**Files:**
- Modify: `crates/harnixd/tests/m4b2d_role_routing.rs`

- [ ] **Step 1: Implement** 删掉 `budget_warning` 事件断言块（约 425–432 行）与注释里的 FR-F24 说法（文件头第 6 条、285–288、390 行注释）；测试改名 `m4b2d_role_routing_fallback_and_warnings_e2e`。`task_max_steps: 2` 等 `AgentProviderConfigReq` 字段本阶段先留着（阶段 3 删）。
- [ ] **Step 2: Run** `cargo test -p harnixd --test m4b2d_role_routing` → PASS。
- [ ] **Step 3: 阶段 1 验收** 依次跑：
  - `cargo fmt --all -- --check` → 通过
  - `cargo clippy --workspace --all-targets -- -D warnings` → 通过
  - `cargo test --workspace --all-features` → 全部通过
- [ ] **Step 4: Commit** `git add crates/harnixd/tests/m4b2d_role_routing.rs && git commit -s -m "test(harnixd): 去掉任务预算告警断言"`。

---

### Task 7: 集成测试里的会话请求字面量不再写 max_steps

**Files:**
- Modify: `crates/harnixd/tests/m4b1_daily_driver.rs`
- Modify: `crates/harnixd/tests/m4b2_mcp.rs`
- Modify: `crates/harnixd/tests/m4b2b_tools_context.rs`
- Modify: `crates/harnixd/tests/m4b2c_session_ops.rs`
- Modify: `crates/harnixd/tests/m4b2d_role_routing.rs`
- Modify: `crates/harnixd/tests/m4b2e_diff_and_grant_upgrade.rs`
- Modify: `crates/harnix-desktop/tests/m3_remote.rs`

**Interfaces:**
- 协议结构体本任务不动；测试改用 prost 生成的 `Default` 填充其余字段（同 `m2_services.rs` 的 `..Default::default()` 写法）。

- [ ] **Step 1: Implement** 7 个文件里所有 `AgentSessionTurnReq { ... }` 字面量：删掉 `max_steps: N,` 行；字面量末尾没有 `..Default::default()` 的补一行。
- [ ] **Step 2: Run** `cargo test --workspace --all-features` → 全部通过（行为不变）。
- [ ] **Step 3: Commit** `git add crates/harnixd/tests crates/harnix-desktop/tests && git commit -s -m "test: 会话请求字面量改用默认值省略上限字段"`。

### Task 8: 提供商配置与活跃任务字面量脱钩

**Files:**
- Modify: `crates/harnixd/tests/m4b1_daily_driver.rs`
- Modify: `crates/harnixd/tests/m4b2c_session_ops.rs`
- Modify: `crates/harnixd/tests/m4b2d_role_routing.rs`
- Modify: `crates/harnixd/tests/m4b2e_diff_and_grant_upgrade.rs`
- Modify: `crates/harnix-desktop/src/ui/tests_v3.rs`

- [ ] **Step 1: Implement**
  - `AgentProviderConfigReq` 字面量删 `task_max_steps:`、`task_token_budget:` 两行并补 `..Default::default()`（m4b1、m4b2c、m4b2d、m4b2e）。
  - `m4b2d` 的角色模板字符串删掉 `max_steps: 6\n`。
  - `ui/tests_v3.rs`：两处 `AgentActiveTaskProto` 字面量删 `max_steps: ...`、一处 `AgentProviderConfigResp` 字面量删 `task_max_steps: 24,` 与 `task_token_budget: 500_000,`，都补 `..Default::default()`。
- [ ] **Step 2: Run** `cargo test --workspace --all-features` → 全部通过。
- [ ] **Step 3: Commit** `git add crates/harnixd/tests crates/harnix-desktop/src/ui/tests_v3.rs && git commit -s -m "test: 提供商配置协议字面量改用默认值省略上限字段"`。

---

### Task 9: 一次性删掉配置、协议、服务端读写与桌面设置项

**Files:**
- Modify: `crates/harnix-workspace/src/config.rs`
- Modify: `crates/harnix-protocol/src/messages.rs`
- Modify: `crates/harnixd/src/agent.rs`
- Modify: `crates/harnix-desktop/src/ui.rs`
- Modify: `crates/harnix-desktop/src/ui/tests_v3.rs`

**Interfaces:**
- `AgentConfig` 删 `task_max_steps: u32`、`task_token_budget: u64`（含 `Default`、JSON Schema、`validate`、合并兜底）。
- `messages.rs` 删 6 个字段：`AgentActiveTaskProto.max_steps`、`AgentSessionTurnReq.max_steps`、`AgentProviderConfigReq.task_max_steps`/`task_token_budget`、`AgentProviderConfigResp.task_max_steps`/`task_token_budget`。
- 桌面端删 `agent_task_max_steps_input`、`agent_task_token_budget_input`、`agent_current_max_steps` 三个状态字段及全部引用；`step_progress` 只解析 `step`。

- [ ] **Step 1: 加配置测试（先红）** `config.rs` 测试模块新增 `legacy_task_budget_keys_are_ignored`：临时工作区写 `.harnix/config.toml` 含 `[agent]\ntask_max_steps = 2\ntask_token_budget = 250000\ndefault_provider = "deepseek"\n`；`load_resolved_config(None, &ws)` 后断言：没有 `level == "error"` 且 `path` 以 `agent.` 开头的诊断；`effective.agent.default_provider == "deepseek"`；`HarnixConfig::json_schema()["properties"]["agent"]["properties"].get("task_max_steps").is_none()` 且同上对 `task_token_budget` 成立。
- [ ] **Step 2: Run** `cargo test -p harnix-workspace legacy_task_budget_keys_are_ignored` → FAIL（schema 里还有键）。
- [ ] **Step 3: Implement `config.rs`** 删 `AgentConfig` 两字段、`Default` 两行（`24`、`500_000`）、JSON Schema 两行、`validate` 两段范围检查、合并兜底两段 clamp；`schema_catches_invalid_values_and_defaults_stay_safe` 里 `AgentConfig` 字面量删 `task_token_budget: 250_000,`，并检查删掉依赖它的断言。
- [ ] **Step 4: Implement `messages.rs`** 删上列 6 个字段定义（保留其他字段与 tag）。
- [ ] **Step 5: Implement `harnixd/src/agent.rs`** 删 `handle_provider_config` 里 `if req.task_max_steps > 0 {...}`、`if req.task_token_budget > 0 {...}` 两段和 `AgentProviderConfigResp` 的 `task_max_steps`/`task_token_budget` 两行；删 `ActiveTaskProto` 构造里 Task 3 临时写的 `max_steps: 0,` 行。
- [ ] **Step 6: Implement `ui.rs`**
  - 删三状态字段及初始化（`"24"`、`"500000"`、`0`）、`is_text_input_focused` 两行、`blur_text_inputs` 两行、所有 `agent_current_max_steps = 0` 重置行。
  - 删 5 处 `AgentProviderConfigReq` 字面量的 `task_max_steps`/`task_token_budget` 行；删 `trigger_agent_role_routing_save` 里读两个输入框的 `let max_steps`/`token_budget` 解析与字段赋值（约 2436–2449、2461–2462）；删响应处理里按 `resp.task_max_steps`/`task_token_budget` 回填输入框的块（约 4593–4600）。
  - 删设置项整块 `setting_row("mod-role-budget", "单次任务步数与用量上限", ...)`（约 6481–6529）；`"保存角色与预算设置"` 改 `"保存角色设置"`，说明改 `"保存各角色的模型分工与备用切换配置"`。
  - `active.current_step` 两处赋值保留，删 `active.max_steps` 两行；`"task_started"` 构造的 `AgentActiveTaskProto` 删 `max_steps: 0,`；活跃任务 `"step_progress"` 处理删 `t.max_steps = ...` 两行；当前会话 `"step_progress"` 处理删 `self.agent_current_max_steps = ...` 两行。
  - 运行中前缀（约 8018–8027）改为 `if s.agent_current_step > 0 { format!("{} {} · ", s.tr("步骤", "Step"), s.agent_current_step) } else { String::new() }`；并行任务条（约 8570–8572）改为 `if task.current_step > 0 { detail_parts.push(format!("第 {} 步", task.current_step)); }`。
  - 事件展示分支 `"model_fallback" | "role_warning" | "budget_warning"` 去掉 `budget_warning`，删 `"budget_warning" => "任务用量提醒"` 那行。
- [ ] **Step 7: Implement `ui/tests_v3.rs`** `step_progress_and_context_window_pill_render_and_compact`：`delta` 改 `"步骤 2"`，`detail_json` 删 `"max_steps":24,`，删 `assert_eq!(rt.state.agent_current_max_steps, 24);`；如编译报其余字段/断言错误一并清理。
- [ ] **Step 8: Run** 三条命令全过；再跑 `rg "单次任务步数与用量上限|task_max_steps|task_token_budget|max_steps_reached|budget_warning|max_steps" crates` → 无结果。
- [ ] **Step 9: Commit** `git add crates && git commit -s -m "feat: 删掉配置、协议与桌面端的单任务上限设置"`。

---

### Task 10: 同步规格与原型文档

**Files:**
- Modify: `docs/requirements/agent.md`
- Modify: `docs/design/agent.md`
- Modify: `docs/decisions.md`
- Modify: `docs/design/ui-prototype-v3.html`

- [ ] **Step 1: `docs/requirements/agent.md`** FR-F24 行需求陈述改“角色级预算（V2）”，验收口径改“V1 单 agent 不设任务级步数与 Token 上限（D70）；V2 多角色每角色独立核算，是否设角色级上限另行决策”；第 110 行删“并支持单次调用步数上限（对标 OpenCode 的 steps）”，改为“每个角色独立预算（token / 时间 / 费用）；V1 不设任务级步数或 Token 上限（D70）。”
- [ ] **Step 2: `docs/design/agent.md`** 第 104 行无头入口清单删 `--max-steps`；第 108 行 `step_progress` 字段删 `max_steps`、“展示 `步骤 X/Y`”改“展示 `步骤 N`”，并补一句“任务循环不设步数或 Token 上限，按完成、失败、用户取消或暂停结束（D70）。”
- [ ] **Step 3: `docs/decisions.md`** 表格末尾 D69 行后新增 D70 一行：标题“取消单任务步数、Token 与调用次数上限（2026-12-24 新增）”；内容写清：设置界面不再提供步数/Token 上限；配置、协议、运行时主循环、Token 与 40 次调用熔断、角色模板 `max_steps`、子代理工具 `max_steps` 全部取消；旧配置与模板里的残留键按未知键忽略；子代理只读子集、禁嵌套、取消信号、Token 记账保留；理由是任务跑多久交给用户，成本保护若要做应显式设计。
- [ ] **Step 4: `docs/design/ui-prototype-v3.html`** 设置卡片“审查与预算”（约 5577–5581 行）删掉“任务级 Token 预算”和“单任务步数上限 · 80% 预算告警”两行示例，卡片标题改“审查”。
- [ ] **Step 5: Verify** `rg "task_max_steps|task_token_budget|max_steps|--max-steps|步骤 X/Y|任务级预算与步数上限" docs/requirements/agent.md docs/design/agent.md docs/design/ui-prototype-v3.html` → 无结果。
- [ ] **Step 6: Commit** `git add docs && git commit -s -m "docs: 同步取消单任务上限的规格与原型"`。

### Task 11: 同步评测脚本

**Files:**
- Modify: `experiments/agent-self-development/eval_harnix.py`
- Modify: `experiments/agent-self-development/test_eval_harnix.py`

- [ ] **Step 1: Implement `eval_harnix.py`** 删 `--max-steps` CLI 参数与 `args.max_steps` 传递；`build_harnix_agent_run_cmd` 与 `run_harnix_case` 删 `max_steps` 形参及 `cmd.extend(["--max-steps", ...])`；删 `run_harnix_resume_case`（依赖 `--max-steps` 打断第一轮）与 `main()` 的 `harnix-resume` runner 分支、argparse 的 `harnix-resume` 选项、`first_max_steps`/`second_max_steps` 默认值；`classify_failure` 删 `status == "max_steps_reached"` 分支。
- [ ] **Step 2: Implement `test_eval_harnix.py`** 删依赖 `max_steps_reached` 的用例断言、`--max-steps` 断言、`run_harnix_resume_case` 的测试（约 40–80、150–190 行），其余保持通过。
- [ ] **Step 3: Verify** 在 `experiments/agent-self-development` 下跑 `python -m unittest test_eval_harnix -v` → 全部通过；`rg "max_steps|max-steps" experiments/agent-self-development` → 无结果。
- [ ] **Step 4: Commit** `git add experiments/agent-self-development && git commit -s -m "chore(eval): 评测脚本去掉 max-steps 与中断续跑场景"`。

### Task 12: 全局验收

- [ ] **Step 1:** 在 `F:\ws\harnix` 依次跑并记录输出：
  - `cargo fmt --all -- --check` → exit 0
  - `cargo clippy --workspace --all-targets -- -D warnings` → exit 0
  - `cargo test --workspace --all-features` → 全过
- [ ] **Step 2:** `rg "单次任务步数与用量上限|task_max_steps|task_token_budget|max_steps_reached|budget_warning|max_steps" crates` → 无结果；`rg "max_steps|--max-steps" docs/requirements/agent.md docs/design/agent.md docs/design/ui-prototype-v3.html experiments/agent-self-development` → 无结果（`docs/superpowers/` 下的本方案/计划/教程除外）。
- [ ] **Step 3:** 对照 spec“验收标准”1–9 条逐条核对，把命令与输出记进 `docs/superpowers/tutorials/2026-12-24-remove-task-limits/PROGRESS.md`。
- [ ] **Step 4:** `git status --porcelain` 确认没有漏提交的文件；如有遗漏，`git add <file> && git commit -s -m "chore: 收尾"`。

---

## 阶段划分表

| 阶段 | 覆盖任务 | 验收入口 | 预计代码量（净增行 / 文件数） |
|---|---|---|---|
| 阶段 1：运行时内核去上限 | Task 1–6 | `cargo test -p harnix-agent -p harnixd`；收尾三条全量命令；长会话 ≥32 步 `completed`，两条新熔断守护测试通过 | 约 -120 行 / 7 个文件 |
| 阶段 2：测试夹具与上限字段脱钩 | Task 7–8 | `cargo test --workspace --all-features` 全过（行为不变） | 约 -25 行 / 8 个文件 |
| 阶段 3：删配置、协议字段与桌面设置项 | Task 9 | 三条全量命令全过；`rg` 检查 `crates/` 无 `max_steps` 等残留；配置旧键测试通过 | 约 -230 行 / 5 个文件 |
| 阶段 4：文档、评测脚本与总验收 | Task 10–12 | 三条全量命令全过；`python -m unittest test_eval_harnix -v` 全过；spec 验收标准 9 条逐条核对 | 约 -20 行 / 6 个文件 |