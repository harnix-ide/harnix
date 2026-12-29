# 插件系统实现核对与修复记录

2026-12-30 · Harnix 0.3.2 · 核对到 `3f214b3`，含本轮工作区修复

## 现在可以用什么

桌面端能运行内置 L1 模块。服务端默认只接受 L0 声明包，可管理插件、执行文本命令和使用技能、角色。带执行入口或自定义视图的包默认会被拒绝。这个默认值没有改。

[服务端启动参数](../../crates/harnixd/src/main.rs)和[运行时开关](../../crates/harnixd/src/plugins/mod.rs)支持 `--plugin-runtimes` 和 `HARNIX_PLUGIN_RUNTIMES`。按需选择 `hooks_mcp`、`declarative_ui`、`wasm`、`process`。WASM 还需要编译时启用 `wasm-plugins`。打开开关后，插件仍须声明能力并取得授权。

按[插件需求 FR-B1 至 B13](../requirements/plugins.md)、[分阶段验收条件](../design/plugin-system-v2.md)和[桌面发布计划](../requirements/desktop-release.md)，V1 先交付内置模块。内部开发文档排在桌面正式版后，外部运行时和 SVN 按 V2 验收。

## 从调用入口核对进度

| 范围 | 已有实现 | 还缺什么 |
| --- | --- | --- |
| [L1 内置模块](../../crates/harnix-workspace/src/modules.rs) · B1、B5、B13 | 字数统计可从命令面板运行。模块宿主能记耗时、告警、限流和生成重编译清单。 | 清单生成只有测试调用，未接升级或发布流程。 |
| [P0 数据契约](plugin-p0.md) · B2、B3、B6、B9 | 清单、依赖图、授权、锁文件、WIT、协议和无界面测试。 | 1.0 后才承诺兼容前两个次版本。 |
| [P1a 声明包](plugin-p1a.md) · B1、B10、B11 | 本地导入、工作区命令、角色、技能、键位建议和冲突恢复。命令面板和快捷键可以执行声明了回调的 WASM、L3 命令。 | 主题只支持强调色，高亮查询只覆盖 Rust、Go。桌面端调用运行时命令时传空参数对象。 |
| [P1b 分发](plugin-p1b.md) · B3、B4、B8、B12 | [CLI](../../crates/harnix-desktop/src/plugin_cli.rs)和设置页能预览、确认、按范围授权、撤销和回退。支持 Git、离线包、静态索引、验签、锁定版本、三级配置和开发链接。桌面端能恢复未决草稿。 | [作者工具](../../crates/harnixd/src/plugins/author.rs)以声明包为主。线上索引和真实远端安装、回退还需实测。 |
| [P1c Hook 和 MCP](plugin-p1c.md) · B3、B4、B9 | [Agent](../../crates/harnix-agent/src/runtime/hooks.rs)会执行命令型和 WASM Hook。[MCP 管理器](../../crates/harnix-agent/src/mcp.rs)接收插件声明，按服务单独授信。Agent 能搜索和调用插件的 stdio、HTTP/SSE 工具。 | 插件 MCP 只开放工具。资源、提示词、根目录查询和模型采样没有接入。Windows 缺真机验收。 |
| [P2 界面](plugin-p2.md) · B3、B4、B10 | 内置示例覆盖 5 个槽位、14 类控件。支持共享快照、私有表单、补丁、跨窗口合并通知和外部 WASM、L3 动作。L3 进程可以在首次操作时启动。 | 外部视图未发布快照时只有默认卡片。未实测滚动 60fps。 |
| [P3 WASM](plugin-p3.md) · B2、B3、B4、B13 | [Agent](../../crates/harnix-agent/src/runtime.rs)在非 Plan 模式接入 ToolSearch。工具、上下文、Hook、宿主事件和视图会按需加载真实组件。支持文件读取、KV、Git、诊断、命令和 HTTP。用户可在设置页预览、批准或拒绝修改。 | 待审批内容只保存在内存中。`activate_matching_plugins` 尚未接到启动事件。已开始的会话不会随插件目录版本更新工具描述。 |
| [P4 进程与 SVN](plugin-p4.md) · B4、B7、[D5 至 D7](../requirements/vcs.md) | [进程客户端](../../crates/harnixd/src/plugins/process.rs)支持双协议、标准输入输出、Unix 套接字、限时、分块和取消。[Agent 工具](../../crates/harnixd/src/plugins/tools.rs)、视图和命令共用同一进程。宿主按需启动进程，定期探活，失败后退避重启或熔断。[SVN 服务](../../crates/harnixd/src/plugins/svn.rs)实现了 13 项命令。 | 自动启动目前只支持 `stdio`，Windows 命名管道未接。桌面端只检测本地工作副本，未通过插件查询状态、查看差异或提交。 |

对外 SDK、官方市场、第三方格式导入和 Web 渲染器另行排期。L2 和 L3 的冷启动预算还需在发布环境实测。

## 在 Agent 里使用插件工具

1. 启动 `harnixd` 时选择所需运行时。例如同时启用两类工具可用 `--plugin-runtimes hooks_mcp,process`。服务端的默认开关没有变。
2. 在插件页安装、启用插件，核对并授予清单中的权限。L3 工具要有 `agent.tool.register` 和入口程序的 `proc.exec`。插件 MCP 进程需要 `proc.exec`，HTTP 服务需要对应主机的 `net.fetch`，还受网络和本机模式限制。
3. 对于 MCP，在“扩展与 MCP”里找到 `plugin/<插件 ID>/<服务名>`，核对程序、参数、来源指纹后确认信任。停用和撤销信任不改工作区的 `mcp.json`。更换来源、包内容、程序或服务配置后需要重新核对信任。
4. 开始新的 Agent 回合。工具摘要先进入 `tool_search`，选中后才加载完整的参数定义。Plan 不提供插件工具。Advisor 只提供声明为只读的 L3 和 WASM 工具。MCP 按服务信任和工具许可范围开放。工具名绑定插件实例，重载、停用或撤权后旧名称不能继续执行。

[插件 MCP](../../crates/harnix-agent/src/mcp/plugin.rs)沿用 MCP 管理器的握手、分页和故障熔断。标准输入输出进程由[服务端插件沙箱](../../crates/harnixd/src/plugins/mcp.rs)启动。`capabilities` 可用 `tools.query` 只开放名为 `query` 的工具，或用 `tools` 允许全部工具。没有指定时按普通 MCP 的默认配置处理。

L3 工具在 `contributions.tools` 中声明 `handler` 为 `process`。服务端检查输入是否为符合声明的 JSON 对象。请求方法为 `tools.invoke_tool`，参数为 `name`、`arguments_json` 和 `call_id`。`result_json` 内的 JSON 对象用 `content` 返回文本，用 `is_error` 标记错误。返回内容上限为 1 MiB。下面是只读工具的清单片段，可与下方的 `worker` 进程配置一起使用。

```json
{
  "capabilities": [
    {"resource": "proc", "action": "exec", "scope": ["worker"]},
    {"resource": "agent", "action": "tool.register", "scope": ["inspect"]}
  ],
  "contributions": {
    "tools": [{"name": "inspect", "summary": "检查计数", "read_only": true, "handler": "process"}]
  }
}
```

## 命令、审批和进程怎么用

- **命令**。在 `contributions.palette_commands` 指定 `handler` 为 `wasm` 或 `process`。启用插件后，命令面板显示标题和全名。快捷键按现有冲突规则注册。WASM 命令沿用本机模式，不能直接出网。运行时命令保留 Agent 草稿，停用时从目录移除。[服务端](../../crates/harnixd/src/plugins/commands.rs)核对实例、代次、工作区、写入权和参数。[调用协议](../../crates/harnix-protocol/src/messages/plugins.rs)复用 `PluginInvokeReq`，不带 `turn`，返回 `command_output`。相同请求号不会重复执行。
- **审批**。在完整工作区打开[设置 → 插件](../../crates/harnix-desktop/src/ui/plugin_edits.rs)。需要启用分发管理并持有整个工作区写入权。先取摘要，点“查看差异”再取完整内容，每页 60 行。可拒绝或批准写入。原文件和新内容各限 256 KiB，每个工作区最多保留 64 条待批提议。控制权交接、实例失效或服务端重启后，要重新提交提议。
- **L3 进程**。开启 `process` 运行时，给清单中的入口授予 `proc.exec`。视图还需开启 `declarative_ui` 并授权相应槽位。第一次调用时核验安装包和参数，再在插件沙箱里握手。每 15 秒探活。进程退出后只重启进程，不重发上次操作。停用、重载和服务端关闭会清理旧进程。

[进程集成测试](../../crates/harnixd/tests/plugin_p4_l3_svn.rs)采用下面的清单片段。程序 `worker` 随包提供。命令方法是 `commands.run_command`，参数包含 `command_id` 和 `args`，回复使用 `result_json`。视图方法是 `views.on_ui_action`。

```json
{
  "capabilities": [{"resource": "proc", "action": "exec", "scope": ["worker"]}],
  "contributions": {
    "palette_commands": [{"id": "count", "title": "计数", "handler": "process"}]
  },
  "runtime": {
    "process": {"entry": "worker", "args": [], "protocol": "jsonrpc-2.0:ndjson", "transport": "stdio"}
  }
}
```

## 本轮修复

| 复现的问题 | 修复方式和验证 |
| --- | --- |
| 插件 MCP 旧接口能绕过信任直接启动进程。插件工具发现只检查 WASM 入口。 | 旧接口和会话共用已授信连接。[MCP 测试](../../crates/harnixd/tests/plugin_p1c.rs)核对未信任、缺少出网授权、停用、恢复和撤销。L3 工具可在不编译 WASM 的构建中运行。两类工具都经过[本机模拟模型的完整会话](../../crates/harnixd/tests/support/plugin_tool_agent.rs)，检查搜索、调用和结果回传。 |
| 运行时命令缺少目录项，注册时还需区分同名子代理。 | [目录](../../crates/harnixd/src/plugins/scope.rs)按贡献类型区分名字。同一插件的文本命令和运行时命令不能重名。双窗口测试覆盖目录、只读限制、重试和重载后的旧实例。 |
| 旧差异只保留前 200 行，只有写权限的插件也能从差异里读取原文。 | 审批人可查看完整差异。插件没有读取授权时只收到自己提交的文本。[写入前](../../crates/harnixd/src/plugins/edits.rs)复核提议摘要、用户、控制权、实例、授权、路径和原文。用同目录临时文件提交，新建时禁止覆盖。测试覆盖独立修改、符号链接替换、重复请求和拒绝。 |
| 进程探活可能延迟界面推送，崩溃后缺少自动重启。 | [服务端](../../crates/harnixd/src/lib.rs)单独调度探活和重启。测试插件写入一行后退出，重启后仍只有一行。 |
| 未授权的工具能被检索、调用，未授权的插件也能读取上下文查询和 Hook 内容。 | [Agent 桥接](../../crates/harnixd/src/plugins/agent.rs)和[WASM 宿主](../../crates/harnixd/src/plugins/wasm.rs)按当前用户、工作区、包来源、内容摘要、声明和授权范围判断。工具参数拒绝重复键和不符合 Schema 的输入。撤权后旧工具也不能调用。 |
| WASM 缓存可能沿用上次的用户、写入权或出网策略。加载时会重读已核验目录里的可变文件。 | 缓存核对连接、用户、目录、控制权和权限参数。同一插件首次并发加载只激活一次。执行核验时保留的字节。[端到端测试](../../crates/harnixd/tests/plugin_e2e_flow.rs)覆盖磁盘文件替换、身份切换、撤权、停用和过期视图。 |
| Hook 返回 `ask` 且没有理由时会放行，已授权的拦截器加载失败时可能被跳过。 | 保留确认要求。拒绝无效决定和无效修改参数。调用失败交给 Agent 的拦截规则处理。 |
| 冲刷一个工作区会丢掉其他工作区的事件。未订阅的插件也能收到文件路径和会话详情。 | [事件队列](../../crates/harnixd/tests/plugin_p3_wasm.rs)按工作区取出，150 毫秒内每个实例保留最近 64 条。入队和投递检查订阅及读取权限。后台无写入权。会话事件只传标识，工具结果只传名称和错误标记。 |
| 文件保存冲突、Git 暂存和查询会触发变更通知。Agent 任务完成时漏发结束事件，普通工具调用也没通知插件。 | [服务端](../../crates/harnixd/src/lib.rs)检查操作类型和结果。[Agent](../../crates/harnix-agent/src/runtime.rs)统一处理串行和并行工具结果，完成、失败、取消都发结束通知，暂停不发。 |
| 外部 UI 可以伪造默认卡片版本或私有身份，重复点击可能在第一次执行完之前再次进入插件。 | [视图宿主](../../crates/harnixd/src/plugins/ui.rs)核对实际快照和接收窗口。默认卡片只接受第 1 版的无参数刷新。同一窗口按顺序检查和处理请求。 |
| 两次并发启动得到不同的 L3 进程，热重载可能继续使用旧进程。 | 启动前先按工作区和插件占位。代次变化后重新启动，拒绝过时代次。损坏的分块会让监管器清理已关闭的连接。[进程测试](../../crates/harnixd/tests/plugin_p4_l3_svn.rs)覆盖并发启动、代次、探活和崩溃退避。 |
| 桌面 SVN 后台检测仅在测试中调用，远程路径还会被当成本机路径。 | [桌面轮询](../../crates/harnix-desktop/src/ui.rs)每 30 秒检查本地根目录的 `.svn`，可识别新建和移除。远程工作区不检查本机同名路径。[桌面测试](../../crates/harnix-desktop/src/ui/tests_v3/plugins.rs) |

## 当前 L1 重编译清单

| IDE 版本 | Rust | 模块 | 所属 crate | 发布时怎么处理 |
| --- | --- | --- | --- | --- |
| 0.3.2 | 1.100.1 | `harnix.module.word_stats` | `harnix-workspace` | 与桌面端一起编译和发布，命令为 `module.word_stats.run`。 |

## 此前已经修复的相关问题

- [授权与撤销](../../crates/harnix-plugin/tests/policy.rs)覆盖子目录拒绝优先、真实目录名和命令参数范围。[安装管理](../../crates/harnixd/tests/plugin_management.rs)覆盖包切换、恢复与旧实例失效。
- [Hook 与 MCP](../../crates/harnixd/tests/plugin_p1c.rs)覆盖拒绝优先、写入权、行缓冲和撤权停止。[专用沙箱](../../crates/harnixd/src/plugins/sandbox.rs)限制工作区、私有目录和子进程访问。
- [界面测试](../../crates/harnixd/tests/plugin_p2_ui.rs)覆盖连接间的请求去重、私有表单隔离、断开清理与重新获取快照。桌面端支持文件跳转、剪贴板、输入法和草稿恢复。
- [组件测试](../../crates/harnix-plugin-wasm/tests/wasm_runtime.rs)覆盖导出校验、调用限额和异常清理。服务端还检查提议修改的父目录、HTTP 重定向、命令参数和工作目录。
- [进程和 SVN 测试](../../crates/harnixd/tests/plugin_p4_l3_svn.rs)覆盖握手、消息上限、乱序分块、取消、路径检查和提交后回查。写入结果未知时禁止自动重放。

## 后续验收顺序

1. 补 Windows 真机隔离测试，验证越权读写、外联、子进程和撤权回收。复查 Agent 的调用者限制能否传递到每个宿主回调。
2. 让已开始的回合跟随目录变更更新工具描述。用真实桌面窗口验证命令、长差异翻页、审批和控制权交接。
3. 让桌面端通过第一方 SVN 沙箱调用插件。用临时仓库从桌面端执行状态、差异、日志和提交，核对取消和断线不会重复提交。

## 本轮验证

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过 |
| `cargo check --offline --locked -p harnixd --no-default-features` | 通过 |
| macOS · `RUST_TEST_THREADS=1 cargo test --workspace --all-features` | 690 项通过，0 项失败，1 项按仓库标记跳过。18 个 `tests/plugin_*.rs` 文件里的 123 项集成测试和 23 项桌面插件单元测试全部通过。 |
| Linux 虚拟机 `harnix-test` | 未启用 WASM 编译特性。`plugin_p1c` 12 项和 `plugin_p4_l3_svn` 19 项全部通过 |
| Windows 交叉检查 | `harnix-win-sandbox --tests` 的 check 和 Clippy 通过。完整服务端在 `ring` 编译时找不到 Windows 头文件 `assert.h`，没有完成交叉编译。 |

单独重跑了 `plugin_e2e_flow`、`plugin_p1c` 和 `plugin_p4_l3_svn`，36 项全部通过。标准输入输出 MCP 和 L3 分别使用本机模拟模型运行 Execute 和 Plan 回合。Execute 先搜索，再调用，并把工具结果带到下一轮。Plan 的工具列表和提示词里都没有这两个工具。HTTP MCP 用本机回环服务验证，缺少 `net.fetch` 时没有发出请求。

此前并行全量测试中，`lsp_real_rust_analyzer_nfr_p6_cached_goto` 的首次查询超过了 5 秒。先前单跑进程测试时也有两次握手超时。串行复测全部通过，没有改动超时门槛。唯一默认跳过的是 `index::tests::bench_20050_files_cold_refresh_and_first_search`。

macOS 使用本机沙箱、本地套接字、真实 WASM 组件和本机回环 HTTP 服务。模型、MCP、L3 和 SVN 使用测试服务、程序和脚本。本轮没有在 Windows 真机、真实 SVN 仓库、SSH 远端或 GPU 桌面窗口验收。
