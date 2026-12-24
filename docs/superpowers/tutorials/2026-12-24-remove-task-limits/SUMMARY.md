# 取消单任务上限——实施总结

日期：2026-12-24
状态：代码、文档、评测脚本已完成；Windows 本机全量测试受预存环境问题影响未全绿，详见 `PROGRESS.md`。

## 做了什么

按用户“这一次你来帮我做吧，做完之后自己验收”的要求，四个阶段由 AI 直接实现并提交。

- **阶段 1（提交 `5a182b3`，另有 Windows clippy 修复 `7acf665`）**：删掉 `RoleProfile.max_steps` 与角色模板解析；删掉 `ProviderConfig.task_token_budget/task_call_limit` 和 `ResilientProvider` 的 `calls_used/tokens_used` 两段熔断；主循环改为无界 `loop`（本地 `step` 计数），删掉 80% 提醒、`max_steps_reached` 出口、`SessionTurnRequest/AgentRunRequest/AgentRuntimeConfig/ActiveTaskInfo` 的 `max_steps`；三个子代理工具删掉 `max_steps` 参数、循环上限、工具 schema 与 `subagent_started` 中的字段；`harnixd --agent-run --max-steps` 删除；新增 4 条守护测试（超 Token、超 40 次调用、子代理 schema、子代理超旧 6 步）。
- **阶段 2–3（提交 `7b9fb1a`）**：8 个测试文件的字面量同步脱钩；`AgentConfig`、JSON Schema、校验、合并兜底删两键并新增 `legacy_task_budget_keys_are_ignored`；协议删 6 个字段（保留其他字段 tag）；`harnixd` 配置读写删两限；桌面端删三个状态字段、输入框、保存/回填、设置行、事件分支；运行状态改“步骤 N”，并行任务条改“第 N 步”；会话用量胶囊改为只显示“会话累计用量”。
- **阶段 4（提交 `ccc8484`、`a95db72`）**：需求、设计、原型 HTML 同步；`decisions.md` 新增 D70；`eval_harnix.py` 删 `--max-steps`、`run_harnix_resume_case`、`harnix-resume` runner 与 `max_steps_reached` 归类，测试同步。

## 与计划的偏离

- 教程含中间态片段，最终实现按计划删掉了；`compare_stage.py` 报 4 个片段块不一致，已人工核对为预期，见 `PROGRESS.md` 修订记录。
- 额外改了 `conversation.rs` 的预算胶囊（原逻辑依赖已删的输入框），只显示会话累计用量。
- 并行任务条详情曾加 `max_w(80.)`，否则“第 2 步”变宽会把“+ 并行任务”按钮挤出 1280 宽视口；对抗评审后改为两行卡片，详情完整显示且按钮保持可见（见 `PROGRESS.md` 修订记录）。
- `test_eval_harnix.py` 的假 `harnixd` 增加 Windows `.cmd` 包装，属测试环境兼容修复。
- Windows 下面向预存警告的 3 处 `cfg` 修复在 `7acf665`。

## 验收结果

- `cargo fmt --all -- --check`：退出 0。
- `cargo clippy --workspace --all-targets -- -D warnings`：退出 0。
- 目标测试：7 条 agent 单元测试全过；`config::tests` 3 条全过；`m4b2c_session_ops` 1、`m4b2d_role_routing` 2、`m3_remote` 3 全过；桌面 `step_progress` 与并行任务条测试全过；`python -m unittest test_eval_harnix -v` 4 条全过。
- `cargo test --workspace --all-features --no-fail-fast`：仍有 Windows 预存失败（CRLF、沙箱 `windows-unsupported-tier1`、缺 gopls/go/ts-language-server、PTY、文件锁、路径分隔符），其中 `harnix-agent --lib` 15 项与改动前基线一致、桌面 2 项已回基线复现；失败清单与对照见 `PROGRESS.md`。
- 规格验收标准 1–9 逐条核对结果见 `PROGRESS.md`，1–7、9 通过；第 8 条在 Windows 本机受预存环境问题影响未全过。

## 已知问题

- 旧 `config.toml` 的 `task_max_steps`/`task_token_budget` 会作为未知键给出 warning 诊断（不报错、不影响生效值）；旧角色模板的 `max_steps` 静默忽略。
- Windows 主机全量测试基线本身就有上述失败，本次未修这些环境问题。

## 怎么跑起来

```powershell
cd F:\ws\harnix
cargo build --workspace
.\target\debug\harnixd.exe --runtime-dir <运行目录> --workspace .
.\target\debug\harnix.exe F:\ws\harnix
```

无头入口已不再接受 `--max-steps`；`harnixd --agent-run` 其余参数不变（见 `docs/design/agent.md`）。