# M4b-2a 阶段验收报告：MCP 工具托管

日期：2026-12-16
状态：已完成并验收

## 1. 做了什么

按 [milestones.md](file:///Users/xdo/ws/harnix/docs/requirements/milestones.md) 与 [agent.md](file:///Users/xdo/ws/harnix/docs/design/agent.md) 的 M4b-2 第一项，落地了基于 stdio 的外部 MCP（Model Context Protocol）工具宿主：

1. **MCP 客户端与信任锁文件（D32 / D46 / FR-F29 / FR-F31）**：
   - 新增 [mcp.rs](file:///Users/xdo/ws/harnix/crates/harnix-agent/src/mcp.rs)，支持读取并合并用户级（`mcp.json`）与工作区项目级（`.harnix/mcp.json`）配置，项目级同名服务覆盖用户级。
   - **来源指纹锁定**：用 `SHA-256` 对启动命令、参数、环境变量、能力声明、网络声明及本地脚本/二进制文件内容计算完整性指纹，信任状态独立存在 `<state_dir>/mcp_trust.json`。未授信或配置变化后状态立即切为 `untrusted` / `fingerprint_changed`，绝不静默启动。
   - **环境清洗与熔断监管**：拉起子进程前经 `build_scrubbed_env` 剥离宿主机敏感密钥与代理变量；单次请求带超时限制，连续失败/超时 3 次自动熔断（`circuit_open`）并清理工具表。
   - **只做工具目录与调用**：按 D32 约定只实现 `initialize`、`notifications/initialized`、`tools/list`、`tools/call`，工具以 `mcp__<server>__<tool>` 命名空间接入。

2. **Agent 运行时接入与加密审计**：
   - 在 [runtime.rs](file:///Users/xdo/ws/harnix/crates/harnix-agent/src/runtime.rs) 中把已授信且运行中的 MCP 工具拼接进模型工具列表，并拦截 `mcp__*` 工具调用回传结果。
   - 新增配置变更（`mcp_server_upserted`）、人工授信（`mcp_trust_updated`）、删除（`mcp_server_deleted`）以及每次 `mcp_tool_call` / `mcp_tool_result` 的防篡改加密审计记录，且返回给前端的快照绝不携带 `env` 明文值。

3. **协议层、守护进程与桌面端设置页**：
   - 在 [messages.rs](file:///Users/xdo/ws/harnix/crates/harnix-protocol/src/messages.rs) 与 [lib.rs](file:///Users/xdo/ws/harnix/crates/harnix-protocol/src/lib.rs) 追加 tag `78..=85`（`AgentMcpList*` / `AgentMcpUpsert*` / `AgentMcpTrust*` / `AgentMcpDelete*`）。
   - 在 [agent.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/agent.rs) 与 [lib.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/lib.rs) 完成 `harnixd` 服务端分发与按工作区隔离管理。
   - 在 [client.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/client.rs) 与 [ui.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/ui.rs) 的双栏设置页新增「扩展与 MCP」分类（`SettingsSection::Extensions`），支持新增/覆盖配置、查看指纹与工具清单、真实点击「信任并启用」（`is_trusted_input = true`）、启停切换、撤销信任与删除。

## 2. 验证结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --offline --workspace --all-targets -- -D warnings`：0 警告通过
- `cargo test --offline --workspace --all-features`：全量通过，含新增：
  - `harnix_agent::mcp::tests::config_merge_fingerprint_invalidation_and_stdio_roundtrip`
  - `harnix_agent::mcp::tests::timeout_triggers_circuit_breaker`
  - [m4b2_mcp.rs](file:///Users/xdo/ws/harnix/crates/harnixd/tests/m4b2_mcp.rs) 端到端测试（`untrusted` 拦截 -> 真实授信启动 -> Agent 调用 `mcp__demo__echo_upper` -> 防篡改审计链验真 -> 改参后指纹自动失效）
