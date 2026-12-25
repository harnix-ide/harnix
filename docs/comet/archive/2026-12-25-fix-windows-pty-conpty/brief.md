# 目标

修复 Windows 上 Harnix 托管 PTY 打开后无输出的缺陷，让 Windows 的 ConPTY 会话能够正常启动 shell、交互和回放；移除 3 个 PTY 联动用例上的 Windows `ignore`，让它们在 Windows 上真正运行并通过。

根因调查结论：

- 当前命令执行 shell 由 Doubao Local 沙箱注入（进程内加载 `aiep_sbox.dll`），在该 shell 内调用 `CreatePseudoConsole` 返回 `0x80070006`（`ERROR_INVALID_HANDLE`）；在未注入该沙箱的普通 Windows 进程中，同一个调用返回 `S_OK`，说明 `0x80070006` 是外层沙箱拦截，不是 Harnix 或 Windows 本身的缺陷，产品代码不应绕过。
- 在普通 Windows 进程中继续复现后，真实的产品缺陷是：`portable-pty` 打开 ConPTY 时带上 `PSEUDOCONSOLE_INHERIT_CURSOR`，ConPTY 会先输出 `ESC[6n` 并向宿主索要光标位置；`harnixd` 从未回复，导致 ConPTY 一直等待，shell 没有输出。Unix PTY 没有这个握手，所以此前只在 Windows 暴露。
- 3 个 PTY 联动用例在 Windows 上被硬编码 `ignore`，其中优先级测试还使用 Unix shell 的 `for i in $(seq ...)` 命令，在 Windows 默认 `cmd.exe` 下不会真正产生 PTY 刷屏。

# 范围

## 目录结构

- 修改 `crates/harnixd/src/pty.rs`：在 PTY 读线程增加 ConPTY 初始光标位置查询处理：识别会话开头由 ConPTY 发出的 `ESC[6n`，自动通过 PTY 输入写回 `ESC[1;1R`，不把该初始化查询转发给客户端；只处理会话开头的这一次初始化握手，后续 shell/应用自己发出的查询仍原样透传。新增状态机单元测试覆盖完整查询、分片查询、非查询输出、后续查询透传以及非 Windows 不启用。
- 修改 `crates/harnixd/tests/m2_services.rs`：移除 `pty_persists_across_detach_and_filters_osc52` 的 Windows `ignore`，保留原有断言，在 Windows 上真实运行。
- 修改 `crates/harnixd/tests/m25_dogfood.rs`：移除 `dogfood_pty_builds_and_tests_harnix_core` 的 Windows `ignore`，在 Windows 上真实运行真实 `cargo test` PTY 联动与 scrollback 回放。
- 修改 `crates/harnixd/tests/m3_services.rs`：移除 `stream_priority_prevents_control_head_of_line_blocking` 的 Windows `ignore`；为 PTY 刷屏命令增加 Windows 分支（`cmd.exe` 的 `for /L` 循环），避免测试在 Windows 上因为 Unix 命令不执行而失去 PTY 刷屏压力。
- 修改 `docs/reports/agent-capability-roadmap.md`：把 Windows PTY 从“未验收/被忽略”更新为已修复并验证，记录真实根因、当前工具 shell 的沙箱限制和验证方式；更新测试统计。

## 约束

- 不替换 `portable-pty` 依赖，不引入或侧载外部 ConPTY DLL/OpenConsole，不改 PTY 控制面协议和桌面端终端渲染。
- 不在产品代码里绕过 Doubao Local 沙箱拦截；本机验证需要在未注入该沙箱的普通 Windows 进程中执行 PTY 测试。
- 保留工作区已有的未提交改动，不提交 Git。

# 非目标

- 不解决 Doubao Local 沙箱自身拦截 `CreatePseudoConsole` 的问题，不修改沙箱 DLL 或启动方式。
- 不新增 Windows 终端 UI 功能，不改 `allow_osc52`、scrollback 上限、流优先级策略或 LSP/Agent 逻辑。
- 不清理历史遗留的 `%LOCALAPPDATA%\Harnix\sandbox-cache` 缓存目录。

# 验收示例

1. harnixd 打开 Windows ConPTY 会话时，会话开头的 `ESC[6n` 被内部回复为 `ESC[1;1R`，不会转发给客户端；查询被分片读取时也能正确识别；会话开始后的普通输出不被吞掉，后续应用发起的 `ESC[6n` 仍原样透传。
2. `m2_services` 的 `pty_persists_across_detach_and_filters_osc52` 在 Windows 上不再被忽略并通过：PTY 打开成功、命令输出可见、OSC 52 被过滤、断开后会话保活且 scrollback 可回放。
3. `m25_dogfood` 的 `dogfood_pty_builds_and_tests_harnix_core` 在 Windows 上不再被忽略并通过：通过 Harnix PTY 跑通真实 `cargo test --offline -p harnix-core`，输出和 scrollback 保留。
4. `m3_services` 的 `stream_priority_prevents_control_head_of_line_blocking` 在 Windows 上不再被忽略并通过，且 Windows 下 PTY 刷屏命令真实执行，控制面 Ping 优先级阈值仍满足。
5. `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；在未注入 Doubao Local 沙箱的普通 Windows 进程中跑 `cargo test --workspace --all-features -- --test-threads=1` 无失败，3 个 PTY 用例不再显示为 ignored。
6. `docs/reports/agent-capability-roadmap.md` 已反映 Windows PTY 修复和验证结果，不再把 Windows 真实 PTY 记为未验收缺陷。

# Open questions

无阻塞开放问题。