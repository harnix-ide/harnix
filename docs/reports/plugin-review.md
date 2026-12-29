# 插件系统实现核对与修复记录

2026-12-29 · Harnix 0.3.2 · 基于 `643c091` 和本次工作区修复

## 现在可以用什么

桌面端能运行内置 L1 模块。默认服务端能管理 L0 声明包，并把命令、技能和角色交给 Agent。安装一个带 Hook、MCP、WASM、独立进程或自定义视图的包，普通服务端会返回 `RUNTIME_UNAVAILABLE`。

[服务端入口](../../crates/harnixd/src/lib.rs)调用 `RuntimeCapabilities::declarative_only()`。[运行时开关](../../crates/harnixd/src/plugins/mod.rs)把后面的阶段分开。Cargo 默认编译了 WASM 支持，启动时仍要由宿主显式开启。即使开启全部开关，Agent、编辑器与插件之间还有几段调用没有接上。

本次保留默认开关。按 [FR-B1 至 FR-B13](../requirements/plugins.md)、[插件设计第 6.4 节](../design/plugin-system-v2.md)和[桌面发布计划](../requirements/desktop-release.md)，V1 先交付内置模块。内部开发文档排在桌面正式版后，第三方执行环境和 SVN 属于 V2。

## 分阶段核对

| 阶段和需求 | 已接通或可以单独验证 | 还缺什么 |
| --- | --- | --- |
| [L1 内部模块](../../crates/harnix-workspace/src/modules.rs) · B1、B5、B13 | `ModuleHost` 注册字数统计，命令面板能调用，设置页列出模块和预算。 | 升级时不会自动生成重编译清单。未见按调用预算限流或告警的逻辑。 |
| [P0 契约](plugin-p0.md) · B2、B3、B6、B9 | 清单、依赖图、能力、锁文件、WIT、协议及无界面测试。访问控制区分订阅、只读和写入权。 | 兼容前两个次版本的承诺从 1.0 开始。静态检查无法证明实际组件能激活和执行。 |
| [P1a 声明包](plugin-p1a.md) · B1、B10、B11 | 本地目录导入、工作区命令、角色、技能、快捷键建议及冲突恢复。主题支持强调色，高亮查询覆盖 Rust、Go。 | 没有通用的插件菜单和可执行命令回调。重新连接服务端后可查请求结果，退出桌面进程后不会恢复未决草稿。 |
| [P1b 分发](plugin-p1b.md) · B3、B4、B8、B12 | [CLI](../../crates/harnix-desktop/src/plugin_cli.rs)和设置页支持预览、确认、授权与回退。服务端有多版本锁定、Git、离线包、静态索引、验签、撤销、三级配置和开发链接。 | 开发链接有显式重载入口。作者工具以声明包为主。未验证线上索引、真实远程工作区的安装与回退。 |
| [P1c 可执行声明](plugin-p1c.md) · B3、B4、B9 | 命令 Hook、MCP 标准输入输出、HTTP 出网判断及 macOS 插件沙箱可单独验证。 | Agent 的工具调用未自动执行插件 Hook，常规 MCP 管理器未自动加载插件配置。Linux 只有 bwrap 参数，Windows 只有隔离策略描述。两者实际启动时拒绝执行。 |
| [P2 界面](plugin-p2.md) · B3、B4、B10 | 内置示例跑通 5 个槽位、14 类控件、双连接权限、快照、补丁与私有表单。 | 外部插件可以声明视图，缺少运行时快照时只显示占位。外部动作未分发给组件或进程。缺跨窗口实时推送，33 毫秒合并逻辑还没接入发送端。 |
| [P3 WASM](plugin-p3.md) · B2、B3、B4、B13 | Wasmtime 能独立加载工具组件和完整组件。文件读取、私有存储、事件合并、工具描述及内部 Rust SDK 有测试。 | 启用插件后不会自动激活组件。Agent 实际工具调用、编辑器事件和视图回调没有接通。Git、诊断、提议修改、命令执行、HTTP、状态栏更新未接后端。 |
| [P4 进程与 SVN](plugin-p4.md) · B4、B7、[D5 至 D7](../requirements/vcs.md) | 标准输入输出支持 protobuf 和 JSON-RPC，含握手、分块、超时、取消及崩溃处理。SVN 封装了首版 13 项命令，另有差异摘要。 | 缺自动启动、定期探活、重启和熔断的统一调度。未接本地套接字或命名管道。真实 SVN 调用没有在途取消，缺桌面版本控制入口和后台刷新。 |

### 容易误判的几个地方

- [桌面设置页](../../crates/harnix-desktop/src/ui/plugin_settings.rs)里的授权、撤销按钮只发送能力名。要限定到某个目录，目前需用 CLI 的 `--capability` 和 `--scope`。设置页显示包文件总大小和最近的错误信息，缺运行时资源用量、重启次数和完整日志。
- [Agent 插件入口](../../crates/harnixd/src/plugins/agent.rs)已经能取命令、技能和角色。普通会话没有调用 [with_plugin_tools](../../crates/harnix-agent/src/runtime/tool_search.rs)，也没有把 `@<plugin_id>:<query>` 送到 WASM 上下文接口。工具描述测试通过后，还需要验证真正执行时的权限。
- [MCP 辅助接口](../../crates/harnixd/src/plugins/mcp.rs)按宿主身份和插件授权检查。接入普通会话时还要传入发起连接的控制权和 Agent 限制，验证交接期间的在途调用。HTTP 目前做地址和出网策略预检，实际发送时还要核对解析结果和每次重定向。
- [事件队列](../../crates/harnixd/src/plugins/wasm.rs)提供 150 毫秒去抖。还没接文件保存、诊断更新、Git HEAD 变化和会话事件。只看到队列里的测试事件不能确认编辑器事件已经送达插件。

现有的 LSP、普通 MCP 和 Agent 命令沙箱分别有自己的调用路径。它们的测试不能代替插件专用隔离测试。公开 SDK、官方市场、第三方格式导入、Web 渲染器以及 SVN 的 merge 和 externals 都在当前验收范围外。

### 当前 L1 重编译清单

| IDE 版本 | Rust | 模块 | 所属 crate | 发布时怎么处理 |
| --- | --- | --- | --- | --- |
| 0.3.2 | 1.100.1 | `harnix.module.word_stats` | `harnix-workspace` | 与桌面端一起编译和发布，命令为 `module.word_stats.run`。 |

## 这次修了什么

| 问题 | 改动与回归测试 |
| --- | --- |
| 显式开启的能力在导入时被拒绝，重新启动时又可能沿用旧能力。 | 导入、变更、恢复按当前宿主检查。停用、切换与策略撤销统一使旧实例失效，清理进程和视图。[管理测试](../../crates/harnixd/tests/plugin_management.rs)和[运行时测试](../../crates/harnixd/tests/plugin_p1c.rs)覆盖重新打开和撤销。 |
| 授权整个工作区后，撤销子目录仍可通过通配符读取。 | 保存子目录的拒绝范围并优先执行。区分授权中的 `workspace/` 和真实同名目录。命令及参数须同时匹配同一条声明。[权限测试](../../crates/harnix-plugin/tests/policy.rs) |
| Hook 可以在没有写入权时运行，前面的询问会盖过后面的拒绝。MCP 等响应时会阻塞进程表，连续读行可能丢数据。 | 先核对控制权，拒绝优先。分开处理输入、标准输出和错误输出，保留行缓冲，限制输出和等待时间，撤权停止旧进程。[Hook 与 MCP 测试](../../crates/harnixd/tests/plugin_p1c.rs) |
| 两个窗口复用请求号会串表单，保存的私有备注曾进入共享面板。旧快照和已关闭视图也可能留在客户端。 | 去重绑定连接、工作区、用户和动作内容。私有备注断线即清。拒绝旧版本，按全量快照清理控件。没有处理器的外部动作明确报错。[双窗口测试](../../crates/harnixd/tests/plugin_p2_ui.rs) |
| 打开文件和复制按钮只更新内部状态，输入框只显示文本。 | 接入编辑器跳转、剪贴板和 Rune 输入控件，限制本地文件范围。用输入法组词和提交事件验证防抖及补丁刷新。[桌面测试](../../crates/harnix-desktop/src/ui/tests_v3/plugins.rs) |
| WASM 停用失败后继续清理可能触发宿主异常。缺失导出、过期回调和工具参数文件也没有正确处理。 | 加载时检查必需导出和宿主函数参数数量。只在调用成功后清理，时钟随实例存活。回调绑定实例和控制权，文件及私有存储限制大小与路径。工具参数从已核验的包内文件读取并校验。[组件测试](../../crates/harnix-plugin-wasm/tests/wasm_runtime.rs)和[服务端测试](../../crates/harnixd/tests/plugin_p3_wasm.rs) |
| 进程通信可能接受不兼容的握手、超限消息或乱序分块。SVN 路径解析失败时会扩大操作范围，写入后回查失败也可能报成功。 | 协商帧大小，检查分块顺序与总量，提前取消的请求不下发。用 `roxmltree` 解析多行 XML，检查本地路径及参数，保留看似文件头的差异行。写入后无法核实时返回 `RESULT_UNKNOWN`，不重放。[协议测试](../../crates/harnix-plugin/tests/l3_protocol.rs)和[进程与 SVN 测试](../../crates/harnixd/tests/plugin_p4_l3_svn.rs) |

## 后续验收顺序

1. 先补 Linux 和 Windows 的插件专用启动路径，在三平台验证读写、外联、子进程和撤权。底层进程客户端还接受无沙箱调用，不能把这个测试入口直接接到第三方安装包。
2. 从安装一个测试插件开始，走完启用、工具检索、实际调用、交接控制权、撤权、热重载和停用。确认旧实例不能提交结果，同时验证两个窗口能看到相同的共享视图。
3. 单独验证 SVN 的执行权限。现有插件沙箱默认禁止读工作区和启动子进程，真实 SVN 需要受控的工作副本访问和 CLI 调用。用临时仓库验证完整差异、提交后回查、取消和断线，确认没有重复提交。

## 跨平台隔离与调用链路补齐

在保留默认 `RuntimeCapabilities::declarative_only()` 不变的前提下，本轮补齐了 Linux/Windows 插件专用隔离路径，并打通了显式开启运行时后的 Agent、WASM 与插件 UI 实际调用链路。

| 方面 | 改动与测试 |
| --- | --- |
| Linux 插件隔离 | [linux.rs](../../crates/harnixd/src/plugins/sandbox/linux.rs) 使用 Bubblewrap 隔离文件系统和网络，并通过 fd 3 传入 seccomp 过滤禁止 `fork`/`vfork`/非线程 `clone`/`clone3`/`socket`/`io_uring`/`unshare`/`setns`/`mount`/`ptrace`/`bpf`；同时拒绝私有目录与工作区重叠。已在 `harnix-test` Linux 虚拟机实测通过 `plugin_p1c`（10 项）与 `plugin_p4_l3_svn`（12 项）。 |
| Windows 插件隔离 | [harnix-win-sandbox](../../crates/harnix-win-sandbox/src/lib.rs) 抽出共享的 `ensure_named_profile_sid` 与 `launch_appcontainer_process`，新增 `spawn_plugin`：使用独立插件 AppContainer 配置 `harnix.pl.<sha256_32>`（不授予工具或网络能力 SID），校验 `package_dir`/`private_dir` 不重叠、拒绝 `.cmd`/`.bat`，仅给包目录只读执行与私有目录读写删权限（不触碰工作区），并设 Job Object `ActiveProcessLimit = 1`。原有 Agent `spawn`/`spawn_piped` 行为不变。已通过 `x86_64-pc-windows-msvc` 目标 `cargo check` 和 `clippy -D warnings`。 |
| 导入开关校验 | [import.rs](../../crates/harnixd/src/plugins/import.rs) 去掉了对可执行条目的写死拒绝，改为按当前宿主 `ensure_manifest_runtime_supported` 检查；默认宿主仍返回 `RUNTIME_UNAVAILABLE`，显式开启全部能力时可正常安装并启用。 |
| WASM 实例生命周期与真实宿主回调 | [wasm.rs](../../crates/harnixd/src/plugins/wasm.rs) 新增 `WasmRuntimeHost`（按 `(workspace, plugin_id)` 缓存实例、熔断器复用、`control_generation` 与 `client_id` 边界检查、目录变更驱逐旧实例并清空旧事件队列）；停用/未启用返回统一错误码 `PLUGIN_STALE`；`check_cap` 改为动态读取当前工作区授权，撤权立即生效；补齐真实 `query_git_status` 与 `update_statusbar`。 |
| Agent 与插件 UI 实链打通 | [contributions.rs](../../crates/harnix-agent/src/contributions.rs)、[runtime.rs](../../crates/harnix-agent/src/runtime.rs)、[hooks.rs](../../crates/harnix-agent/src/runtime/hooks.rs) 与 [agent.rs](../../crates/harnixd/src/plugins/agent.rs) 接通 `ToolSearch` 懒加载、`invoke_plugin_tool`、`PreToolUse` Hook（拒绝优先）、`resolve_plugin_context` 与 150ms 事件去抖投递。[ui.rs](../../crates/harnixd/src/plugins/ui.rs)、[mod.rs](../../crates/harnixd/src/plugins/mod.rs) 与 [rpc.rs](../../crates/harnixd/src/plugins/rpc.rs) 接通 `handle_ui_action_async`，将外部 `wasm` 视图动作分发给 `views.on-ui-action` 并写入去重缓存。 |
| 端到端回归测试 | 新增 [plugin_e2e_flow.rs](../../crates/harnixd/tests/plugin_e2e_flow.rs)（2 项）：覆盖默认拒绝、安装启用、授权、`ToolSearch`、真实 WAT 组件读工作区文件与写私有 KV、上下文解析、Hook 拦截、150ms 事件批处理、动态撤权、停用返回 `PLUGIN_STALE`，以及双窗口外部 WASM UI 动作分发与控制权交接。 |

## 本机可做的 6 块收尾（2026-12-29）

在保留默认 `RuntimeCapabilities::declarative_only()` 不变的前提下，本轮把此前列出的本机可做 6 块全部补齐：

| 模块 | 改动与测试 |
| --- | --- |
| 1. Agent 全生命周期接入 | [agent.rs](../../crates/harnixd/src/plugins/agent.rs) 与 [runtime/hooks.rs](../../crates/harnix-agent/src/runtime/hooks.rs) 合并命令型 Hook 与 WASM Hook（拒绝优先，透传 `updated_input` 和 `additional_context`），覆盖 `PreToolUse`/`PostToolUse`/`UserPromptSubmit`/`PreCompact`/`Stop`；[runtime.rs](../../crates/harnix-agent/src/runtime.rs) 接通 `@<plugin_id>:<query>` 上下文展开（不误伤 `@file:line`）、插件托管 MCP 列表与逐次鉴权调用、`session_started`/`session_ended` 事件；[lib.rs](../../crates/harnixd/src/lib.rs) 在 `FsWrite`/`GitAction`/`LspDocSync`/`LspQuery(diagnostics)` 后投递真实事件，并由后台定时任务每 ~70ms 冲刷达到 150ms 窗口的事件批次。 |
| 2. WASM 剩余回调与激活 | [wasm.rs](../../crates/harnixd/src/plugins/wasm.rs) 实现 `propose_edit`（生成 unified diff 并入审批队列，不直接改工作区文件）、`query_diagnostics_batch`（接入 `LspManager`）、`run_allowed_command`（走 `PluginSandbox::run`）、`http_fetch`（DNS SSRF 拦截 + 最多 5 跳逐跳重查授权/D60/IP + 响应体限额），并新增 `activate_matching_plugins`（`activation_events`）与 `run_wasm_command`（`palette_commands`）。 |
| 3. UI 跨窗口推送、L3 动作与设置页 | 协议新增可选字段 `WorkspaceAccess.plugin_ui_changed`（tag 11），服务端通过 33ms 合并窗口主动推送变更，桌面端 [access.rs](../../crates/harnix-desktop/src/ui/access.rs) 收到后自动刷新快照；`handle_ui_action_async` 支持分发 `HandlerKind::Process` 到 `L3Supervisor`；`Op::Inspect` 返回 `runtime` 运行态（WASM/L3/MCP 状态、重启次数与 4 KiB 脱敏日志）；[plugin_settings.rs](../../crates/harnix-desktop/src/ui/plugin_settings.rs) 支持输入授权范围（`cap@scope`）并展示运行态；[plugins.rs](../../crates/harnix-desktop/src/ui/plugins.rs) 支持桌面草稿与未决请求号持久化（Unix `0600`）并在 `bind()` 按工作区恢复。 |
| 4. L3 监管调度、Unix Socket 与 SVN | [process.rs](../../crates/harnixd/src/plugins/process.rs) 收口无沙箱启动为 `#[doc(hidden)] spawn_unsandboxed_for_test`（生产入口 `spawn_sandboxed` 强制沙箱），新增 `L3Supervisor`（受控启动、15s 定期探活、1/3/10s 退避、60s 3 次崩溃熔断、4 KiB 脱敏日志、目录变更回收）和 `connect_unix_socket` 本地 Unix 域套接字传输；[sandbox.rs](../../crates/harnixd/src/plugins/sandbox.rs) 与 [linux.rs](../../crates/harnixd/src/plugins/sandbox/linux.rs) 新增私有 `first_party_vcs` 受控策略 `for_first_party_vcs`（仅放行第一方 VCS 工作副本读写与 CLI 子进程，保持禁网与敏感目录拒绝，第三方 `for_plugin` 仍禁止子进程）；[svn.rs](../../crates/harnixd/src/plugins/svn.rs) 与 [harnix-svn-plugin.rs](../../crates/harnixd/src/bin/harnix-svn-plugin.rs) 改为工作线程执行并接通 `L3Cancel` 在途杀进程；桌面端 [ui.rs](../../crates/harnix-desktop/src/ui.rs) 增加 `.svn` 工作副本检测、刷新按钮与 30s 后台刷新。 |
| 5. L1 预算监控与重编译清单 | [modules.rs](../../crates/harnix-workspace/src/modules.rs) 统计模块调用耗时，超预算记录告警，连续 3 次超预算暂时限流 5s，并提供 `recompile_manifest` 与 Markdown 清单导出。 |
| 6. 开发期运行时开关 | [mod.rs](../../crates/harnixd/src/plugins/mod.rs) 新增 `RuntimeCapabilities::parse_csv`，[main.rs](../../crates/harnixd/src/main.rs) 支持 `--plugin-runtimes` / `HARNIX_PLUGIN_RUNTIMES`（未设置时仍默认 `declarative_only()`）。 |

## 自审修复（10 项安全、并发与持久化问题）

在 `2ba4f67` 与 `3997c31` 之后，自审又查出 10 项实际问题并逐一修复、补齐回归测试：

1. **`propose_edit` 父目录符号链接绕过**（[wasm.rs](../../crates/harnixd/src/plugins/wasm.rs)）：目标文件尚不存在时，逐级用 `symlink_metadata()` 检查所有祖先目录，阻断符号链接逃逸。
2. **`http_fetch` DNS 重绑定、跨源泄密与流式上限**（[wasm.rs](../../crates/harnixd/src/plugins/wasm.rs)）：拒绝 URL 内嵌凭据；逐跳通过 `.resolve(&host, addrs[0]).no_proxy()` 固定已核验 IP 并禁用代理；跨源重定向剥离 `Authorization`、`Proxy-Authorization`、`Cookie`；先查 `Content-Length` 再用 `chunk()` 增量累计并硬截断响应体。
3. **`run_allowed_command` 参数与工作目录收口**（[wasm.rs](../../crates/harnixd/src/plugins/wasm.rs)）：补充 `allows_command` 检查 `args_allow`，并明确拒绝非空 `cwd`。
4. **L3 视图动作返回值归属与授权校验**（[mod.rs](../../crates/harnixd/src/plugins/mod.rs)）：`handle_ui_action_async` 对 `HandlerKind::Process` 返回的 `snapshot_json` 逐项核对工作区、插件、实例、代次、`client_id`、清单声明以及 `ui.panel`/`ui.statusbar` 授权后再注册视图。
5. **第一方 VCS 沙箱重叠校验**（[sandbox.rs](../../crates/harnixd/src/plugins/sandbox.rs)）：`checked_policy` 与 `build_linux_bwrap_args` 新增 `allowed_workspace_rw` 与受保护目录及系统运行库目录的重叠检查。
6. **`L3Supervisor` 锁粒度拆分**（[process.rs](../../crates/harnixd/src/plugins/process.rs)）：改为按插件持有独立 `Arc<Mutex<SupervisedEntry>>`，避免单插件阻塞调用或探活锁住全局表，`status()` 与 `probe_all()` 使用 `try_lock`。
7. **SVN 在途取消透传到全部命令**（[svn.rs](../../crates/harnixd/src/plugins/svn.rs)）：把 `cancel` 透传到全部 13 条真实 `svn.*` 方法的 `exec_cancellable`，不再只覆盖探测方法。
8. **拦截型插件 Hook 异常改为默认拒绝**（[runtime/hooks.rs](../../crates/harnix-agent/src/runtime/hooks.rs)）：`PreToolUse` 和 `UserPromptSubmit` 调用插件 Hook 出错时 fail-closed 拦截；`PreCompact`、`Stop`、`PostToolUse` 出错时追加告警上下文。
9. **桌面草稿多工作区合并与恢复**（[plugins.rs](../../crates/harnix-desktop/src/ui/plugins.rs)、[plugin_settings.rs](../../crates/harnix-desktop/src/ui/plugin_settings.rs)、[plugin_views.rs](../../crates/harnix-desktop/src/ui/plugin_views.rs)）：`save_drafts()` 先读盘合并仅更新当前工作区条目；完成或明确失败清理 `original` 后同步落盘；`bind()` 始终读取目标工作区的草稿；快照挂载时一次性恢复 `restored_view_inputs`。
10. **后台 WASM 视图更新主动推送**（[mod.rs](../../crates/harnixd/src/plugins/mod.rs)、[wasm.rs](../../crates/harnixd/src/plugins/wasm.rs)）：抽出 `UiPushCoordinator` 注入 `LiveInstance`，让后台 `publish_view` 和 `update_statusbar` 也走 33ms 合并推送。

## 本次验证

在 macOS x86_64 上跑全量自动化测试（插件沙箱使用真实 Seatbelt，双窗口和 L3 传输使用本地 Unix 套接字，WASM 使用真实 WAT 编译组件，HTTP 重定向使用本机回环服务，SVN 在途取消使用模拟脚本）；Linux 隔离与第一方 VCS 沙箱在 Lima `harnix-test` 虚拟机中实测通过；Windows 仅完成交叉编译与静态检查。

仍未实测项：
- 在真实 Windows 系统上运行 `spawn_plugin` 与 `plugin_tests`。
- 本机未安装 `svn`/`svnadmin`，未验证真实 SVN 命令行与远程仓库。
- 未手动操作 GPU 桌面窗口或测量滚动帧率。
- 未在真实 SSH 远端主机上复测插件流程。

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --offline --workspace --all-targets -- -D warnings` | 通过（0 警告） |
| `cargo check --offline --locked -p harnixd --no-default-features` | 通过（0 警告） |
| `cargo check` / `clippy -- -D warnings` (`x86_64-pc-windows-msvc`, `harnix-win-sandbox --tests`) | 通过（0 警告） |
| Linux 虚拟机 `harnix-test`：`plugin_p1c` + `plugin_p4_l3_svn` | 28 个通过（10 + 18），0 个失败 |
| macOS `cargo test --offline --workspace --all-features` | 684 个通过，0 个失败，1 个按仓库标记跳过（`m2_services::lsp_real_rust_analyzer_nfr_p6_cached_goto` 在 `--test-threads=2` 并行时与同文件 `rust-analyzer` 用例争用 CPU 超时 5 秒，单独重跑 8.70s 通过） |

全量测试中，桌面和服务端的 18 个 `tests/plugin_*.rs` 文件共 120 个用例全部通过（含 `plugin_e2e_flow.rs` 5 项、`plugin_p4_l3_svn.rs` 18 项）；桌面单元测试 `tests_v3::plugins` 21 项通过。
