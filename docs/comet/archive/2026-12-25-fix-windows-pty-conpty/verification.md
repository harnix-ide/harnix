---
generated_from_state_version: 15
---

# 验证

## 当前结果

- 结果: **验收通过，需要你确认**
- 验证情况: **已在实现会话中完成验收**
- 目标周期: 1
- 迭代: 3
- 验证器尝试次数: 1
- 完成时间: 2026-12-25T07:56:42.947Z
- 摘要: 第三轮验收通过：记录级测试缺口已补齐，新增 3 项故障注入单测覆盖光标查询应答与尾随输出、退出冲刷及握手写失败退出码 1；fmt/clippy 通过，干净 Windows 串行全量 396 通过 / 0 失败 / 0 忽略。

## 验收

| 编号 | 结果 | 来源 | 验收项 | 原因 |
| --- | --- | --- | --- | --- |
| A1 | passed | brief.md | harnixd 对 Windows ConPTY 会话开头的 ESC[6n 初始化光标查询内部回复 ESC[1;1R 且不转发给客户端；分片查询可正确识别，后续应用自己的 ESC[6n 仍原样透传，非 Windows 平台行为不变。 | pty.rs 的 PtyOutputPump 与 finish_reader_session 已覆盖应答、尾随输出、退出冲刷和写失败路径；pty 单测 10 passed，干净 Windows 串行全量 396 passed / 0 failed。 |
| A2 | passed | brief.md | m2_services 的 pty_persists_across_detach_and_filters_osc52 在 Windows 上移除 ignore 后通过：PTY 打开成功、命令输出可见、OSC 52 被过滤、断开保活且 scrollback 可回放。 | m2_services 12/12 通过，pty_persists_across_detach_and_filters_osc52 无 ignore，含初始化查询不转发与 scrollback 断言；日志 harnix-pty-full-clean5-serial.log。 |
| A3 | passed | brief.md | m25_dogfood 的 dogfood_pty_builds_and_tests_harnix_core 在 Windows 上移除 ignore 后通过：通过 Harnix PTY 运行真实 cargo test --offline -p harnix-core 成功，输出和 scrollback 保留。 | m25_dogfood 3/3 通过，dogfood_pty_builds_and_tests_harnix_core 无 ignore；日志 harnix-pty-full-clean5-serial.log。 |
| A4 | passed | brief.md | m3_services 的 stream_priority_prevents_control_head_of_line_blocking 在 Windows 上移除 ignore 后通过：Windows 下 PTY 刷屏命令真实执行，控制面 Ping 优先级阈值仍满足。 | m3_services 5/5 通过，stream_priority_prevents_control_head_of_line_blocking 无 ignore，Windows cmd 刷屏断言 FLOOD_LINE_200 且无 ESC[6n；日志 harnix-pty-full-clean5-serial.log。 |
| A5 | passed | brief.md | cargo fmt --all -- --check 与 cargo clippy --workspace --all-targets -- -D warnings 通过；在未注入 Doubao Local 沙箱的普通 Windows 进程中运行全量测试无失败，3 个 PTY 用例不再显示为 ignored。 | cargo fmt --all -- --check 与 cargo clippy --workspace --all-targets -- -D warnings 均通过；干净 Windows 进程串行全量 396 passed / 0 failed / 0 ignored / EXIT=0。 |
| A6 | passed | brief.md | docs/reports/agent-capability-roadmap.md 已更新 Windows PTY 修复根因、验证结果与测试统计，不再把 Windows 真实 PTY 功能记为未验收缺陷。 | roadmap GAP-10 与第 11 节已更新为 396 通过/0 失败/0 忽略、harnixd 单元 24/24、9 项 pty 单测及长路径边界实测记录。 |

## 检查

| Agent 报告的检查 | 结果 | 执行与证据 | 验收项 | 执行原因 |
| --- | --- | --- | --- | --- |
| cargo fmt --all -- --check | passed | EXIT=0 | A5 | — |
| cargo clippy --workspace --all-targets -- -D warnings | passed | 零警告，EXIT=0；日志 %TEMP%\harnix-pty-clippy4.log | A5 | — |
| cargo test -p harnixd --lib pty::tests | passed | 10 passed / 0 failed / 0 ignored；日志 %TEMP%\harnix-pty-unit3.log | A1 | — |
| 干净 Windows 进程串行全量 cargo test --workspace --all-features -- --test-threads=1 | passed | 396 passed / 0 failed / 0 ignored / EXIT=0；harnixd 单元 24/24，m2 12/12，m25 3/3，m3 5/5；日志 %LOCALAPPDATA%\Temp\harnix-pty-full-clean5-serial.log | A1, A2, A3, A4, A5 | — |
| 长路径边界探针 | passed | 工作目录长度 291 时 cmd.exe / powershell.exe / pwsh.exe 在普通路径与 \\?\ 路径下均于 CreateProcessW 阶段返回 267，证明去前缀未引入长路径回归 | A1 | — |

### Builder 报告的证据

以下为 Builder 报告，不等同于 Runtime 检查凭据或独立验收结果。

- cargo fmt --all -- --check: passed — EXIT=0
- cargo clippy --workspace --all-targets -- -D warnings: passed — 零警告，EXIT=0；日志 %TEMP%\harnix-pty-clippy4.log
- cargo test -p harnixd --lib pty::tests: passed — 10 passed / 0 failed / 0 ignored；日志 %TEMP%\harnix-pty-unit3.log
- 干净 Windows 进程串行全量 cargo test --workspace --all-features -- --test-threads=1: passed — 396 passed / 0 failed / 0 ignored / EXIT=0；harnixd 单元 24/24，m2 12/12，m25 3/3，m3 5/5；日志 %LOCALAPPDATA%\Temp\harnix-pty-full-clean5-serial.log
- 长路径边界探针: passed — 工作目录长度 291 时 cmd.exe / powershell.exe / pwsh.exe 在普通路径与 \\?\ 路径下均于 CreateProcessW 阶段返回 267，证明去前缀未引入长路径回归
- 已知限制: 并行全量测试此前出现一次既有 harnix-agent mcp::tests::timeout_triggers_circuit_breaker 时序波动，单跑与串行全量通过；本轮未改 harnix-agent。
- 已知限制: 超过 MAX_PATH 的工作目录在 Windows CreateProcessW 启动 shell 阶段即返回 267，普通路径与 \\?\ 路径均不支持，不属于本次规范化范围。
- 已知限制: 当前代理命令行被 Doubao Local 沙箱注入，直接调用 CreatePseudoConsole 返回 0x80070006；PTY 测试在未注入的干净 Windows 进程执行，未绕过沙箱。

## 阻塞项

- **user**: Verification passed; user acceptance is required before Archive. — next: `await-user`

## 风险与跳过的工作

- 未在 macOS/Linux 实机重跑全量测试；非 Windows 分支由 cfg 单测覆盖。
- 并行全量测试此前出现过一次既有 harnix-agent mcp::tests::timeout_triggers_circuit_breaker 时序波动，单跑与串行全量通过，本轮未改 harnix-agent。
- 超过 MAX_PATH 的工作目录在 Windows CreateProcessW 启动 shell 阶段即返回 267，普通与 \\?\ 路径均不支持，已记录为边界。

## 之前的迭代

| 目标周期 | 迭代 | 尝试 | 结果 | 未解决项 | 摘要 | 完成时间 |
| ---: | ---: | ---: | --- | --- | --- | --- |
| 1 | 1 | 1 | pass | — | 验收通过：P0 Windows ConPTY 卡死与 CMD 工作目录问题已修复，3 个原 ignored 用例全部实际通过，fmt/clippy 与全量 392 测试零失败零忽略，roadmap 已同步。 | 2026-12-25T07:17:55.990Z |
| 1 | 1 | 1 | recovery | — | The user rejected the Skill-coordinated Verifier pass. | 2026-12-25T07:29:45.389Z |
| 1 | 2 | 1 | pass | — | 二轮验收通过：对抗评审 4 条发现全部修复（集成断言、finish 冲刷、应答失败处理、热路径去拷贝），最终代码 fmt/clippy 通过，干净 Windows 进程串行全量 393 通过 / 0 失败 / 0 忽略。 | 2026-12-25T07:42:43.198Z |
| 1 | 2 | 1 | recovery | — | The user rejected the Skill-coordinated Verifier pass. | 2026-12-25T07:49:47.988Z |
| 1 | 3 | 1 | pass | — | 第三轮验收通过：记录级测试缺口已补齐，新增 3 项故障注入单测覆盖光标查询应答与尾随输出、退出冲刷及握手写失败退出码 1；fmt/clippy 通过，干净 Windows 串行全量 396 通过 / 0 失败 / 0 忽略。 | 2026-12-25T07:56:42.947Z |



## 结论

第三轮验收通过：记录级测试缺口已补齐，新增 3 项故障注入单测覆盖光标查询应答与尾随输出、退出冲刷及握手写失败退出码 1；fmt/clippy 通过，干净 Windows 串行全量 396 通过 / 0 失败 / 0 忽略。
