# M4b-2e 补丁 Diff 高亮审阅与沙箱画像升级闭环（FR-F32）验收报告

## 完成内容

1. **沙箱拒绝原因诊断（`crates/harnix-agent/src/permissions.rs`）**
   - 新增 `SandboxDenialDiagnosis` 与 `diagnose_sandbox_denial`：识别真实 OS 沙箱内的三类拦截通路（`network -> build_network`、`credential_op -> credential_op`、`scratch_write -> test_scratch`），给出中文可读原因与建议升级画像；常规业务/单测失败返回 `None`，避免误触发。

2. **运行时画像升级闭环与授权生效注入（`crates/harnix-agent/src/runtime.rs`）**
   - `tool_proc_exec` 在命令因沙箱权限失败时自动调用 `maybe_record_sandbox_denial_upgrade`：检查同画像是否已授权、校核单任务申请上限 `max_grants_per_task`（超限发射 `grant_budget_exhausted`），签发含 HMAC 令牌的 `PendingGrantRequest`、写入 `sandbox_denial_diagnosed` 审计记录、发射 `grant_requested` 事件并在工具返回中附带可读 FR-F32 指引。
   - 人工批准 `test_scratch` 或 `build_network` 后，运行时自动向后续沙箱命令注入 `HARNIX_TEST_SCRATCH`（受控 `scratch/test-tmp`）与 `HARNIX_GRANT_PROFILE`，或确保只读包缓存代理可用；批准一次在有效期内自动覆盖同类后续命令，不再重复弹窗；`decide_grant` 发射 `grant_decided` 事件通知界面刷新。

3. **桌面端 Diff 高亮审阅、快捷授权条与流式进度打磨（`crates/harnix-desktop/src/ui.rs`）**
   - 审阅抽屉新增 `render_highlighted_diff`：按 `+`/`-`/`@@`/`+++`/`---` 渲染语义着色与背景高亮，补丁卡片标题显示 `+added / -removed` 统计，支持 16 行折叠与完整 Diff 展开切换；新增「生效中授权画像」列表展示。
   - 当无待审补丁但存在待审画像申请时，输入栏上方显示 `agent-grant-strip`，支持一键批准画像或打开审阅抽屉。
   - 流式执行卡片（`agent-streaming-card`）支持同时显示独立「思考过程」折叠框、已完成工具实时进度条与正文流式输出。

## 验收结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --offline --workspace --all-targets -- -D warnings`：通过
- 全工作区单元测试与 `harnixd` 端到端集成测试（含 `m4b2e_diff_and_grant_upgrade`）：全部通过
