# Harnix 插件系统 P1c 验收报告（Hook、MCP 与插件专用隔离）

- **日期**：2026-12-29
- **产品版本**：Harnix `0.3.2`（Rust `1.100.1`，edition `2024`）
- **实测平台**：macOS x86_64（本机 Seatbelt `/usr/bin/sandbox-exec` 真机实测）

## 实现内容

- **分阶段能力门控**（`crates/harnixd/src/plugins/mod.rs`、`store.rs`、`store/records.rs`、`scope.rs`、`source.rs`）：新增 `RuntimeCapabilities`（默认 `declarative_only()` 保持 P0–P1b 行为不变；`p1c()` 开启 `hooks_mcp`）。
- **插件专用平台隔离**（`crates/harnixd/src/plugins/sandbox.rs`）：
  - 独立私有可写目录 `plugins/private/<user>/<ws>/<plugin_id>/<source>`，不开放工作区写权限，显式拒绝读取工作区、审计、信任库及 `~/.ssh`/`~/.aws`/`~/.gnupg`。
  - 默认禁止网络、禁止 `fork` 子进程；`env_clear()` 后仅注入清洗后的环境变量；缺少 OS 隔离时返回 `SANDBOX_UNAVAILABLE`（fail-closed）。
  - 独立原始 `stdin`/`stdout`/`stderr` 管道，支持超时终止与 `cancel_token` 取消；静态工具探测 `probe_host_tool` 不执行目标程序。
  - Linux `bwrap` 参数生成（`--unshare-net`、不挂载工作区）与 Windows `AppContainer` 描述已实现并单测覆盖。
- **命令型 Hook**（`crates/harnixd/src/plugins/hooks.rs`）：严格检查 64 KiB/16 条上限、JSON 重复键、`${HARNIX_PLUGIN_ROOT}` 越界与入口禁用 `${WORKSPACE_ROOT}`；要求同时获授 `hook.intercept` 与 `proc.exec`（含 `args_allow` 校验）；拒绝优先、拦截型超时/失败/异常输出 fail-closed；`updated_input` 标记 `needs_reauth = true`；结果写入 `AuditJournal`。
- **插件托管 MCP**（`crates/harnixd/src/plugins/mcp.rs`）：禁止声明明文凭据字段，计算 D46 指纹；安装不自动启动；HTTP/SSE 核对 `net.fetch` 与 D60 `LocalOnly` 边界；Stdio 在插件专用沙箱中拉起并登记句柄，撤销规则触发时立即终止并拒绝重启。

## 实测结果

- `cargo test -p harnixd --test plugin_p1c`：4/4 通过
  - `macos_plugin_sandbox_enforces_fs_net_and_no_fork`（macOS Seatbelt 真机实测）：允许写 `private_dir`、拒绝写工作区、拒绝读敏感文件、拒绝 `fork`（`/bin/sh: fork: Operation not permitted`）、拒绝网络、`probe_host_tool` 不执行程序、`forced_unavailable` 返回 `SANDBOX_UNAVAILABLE`。
  - `linux_and_windows_sandbox_profiles_restrict_workspace_and_network`：验证 Linux `bwrap` 与 Windows `AppContainer` 隔离策略描述。
  - `plugin_command_hooks_enforce_grants_deny_wins_timeout_and_revocation`：验证未授权拒绝、拒绝优先、`updatedInput` 要求重鉴权、默认宿主返回 `RUNTIME_UNAVAILABLE`、撤销后立即拒绝。
  - `plugin_managed_mcp_checks_grants_fingerprint_egress_and_stops_on_revoke`：验证安装不自启、指纹变化拒绝、`LocalOnly` 拦外网、沙箱内 JSON-RPC stdio 往返、撤销即停与超时终止。

## 未实测项与已知限制

- 未在 Linux 与 Windows 真机上实测 `bwrap` 与 `AppContainer` 插件专用沙箱。
- 未实测 SSH 远端主机上的工具依赖探测。
- 正式默认 `PluginHost::open` 保持 `declarative_only()`；如需开放 P1c 运行时需显式使用 `PluginHost::open_with_runtimes(..., RuntimeCapabilities::p1c())`。
