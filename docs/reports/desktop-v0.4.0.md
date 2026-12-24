# 桌面版 v0.4.0 验证记录

> 历史记录：以下内容描述当时版本；文中提到的任务步数/Token 上限、预算告警与 `harnix-resume` 入口已按 D70（2026-12-24）取消。

[发布计划](../requirements/desktop-release.md)第 9 项正在进行，版本尚未发布。

## 第 9 项 · 代码智能

在完整工作台的编辑器中，把光标放到函数名上。按 F12 跳到定义，按 Shift+F12 查看引用。也可以从命令面板打开悬停文档或诊断，在面板中点“定义”“引用”或“悬停”。

只有一个定义时直接跳转。多个定义和引用会列出文件、行号和列号，点击任意一行打开对应位置。引用也包含声明。每次显示 50 条，点“显示更多”继续看。文件已经删除时，原文件的光标保持不动。

| 编辑操作 | 使用方法 |
| --- | --- |
| 代码补全 | 输入 `.` 或 `::`，也可以按 Ctrl+Space。用上下键选择，按 Tab 或回车接受，也可以直接点候选。按 Esc 取消。 |
| 参数提示 | 输入 `(` 或 `,`，也可以按 Ctrl+Shift+Space。提示框显示函数签名、当前参数和说明。 |
| 格式化当前文件 | 按 Cmd/Ctrl+Shift+I，或在命令面板选择“格式化当前文件”。支持一次撤销全部格式调整，确认后手动保存。 |
| 跨文件重命名 | 把单个光标放在名称上，按 F2 或选择“重命名符号”。输入新名称后按回车预览，检查文件、行号和列号，点“应用修改”。按 Esc 可取消。 |
| 从诊断发起 Agent 修复 | 在命令面板搜索“诊断列表”，等索引结束后刷新诊断。点“交给 Agent 修复”，确认草稿和当前模式后手动发送。 |
| 系统占用了快捷键 | 在命令面板搜索“代码补全”或“显示参数提示”。 |

当前只对可写、单光标、没有选区且不超过 2 MiB 的代码文件提供补全。每次最多列出 100 条前缀匹配的候选。仅替换当前行的一段文本，跳过代码片段、跨行替换和需要额外修改其他位置的候选。补全可一步撤销，不自动保存。

### 2026-12-20 实测

| 环境 | 验证结果 |
| --- | --- |
| macOS x86_64，Rust 1.100.1，`rust-analyzer` 1.100.1 | [桌面联调](../../crates/harnix-desktop/src/ui/tests_v3/navigation.rs)启动临时 `harnixd`，从 `main.rs` 读取悬停文档，用 F12 跳到 `lib.rs`，再用 Shift+F12 找到引用并点击返回。调用前有表情，返回后的光标仍对准函数名。 |
| Harnix 自身源码 | [复制 harnix-core 到独立项目](../../crates/harnixd/tests/m25_dogfood.rs)，核对 `LineMap::line_range` 的定义、两处调用、悬停文档和工作区符号。 |
| Ubuntu 26.04.1 LTS x86_64，Go 1.26.8，`gopls` 0.16.1 | [服务端测试](../../crates/harnixd/tests/m2_services.rs)在独立 Go 模块中打开 `main.go` 和 `math.go`，核对定义、声明和两处调用的行列，并检查悬停文档。Go 工具只解包到虚拟机临时目录。 |

### 2026-12-21 补全、参数提示和格式化

- 本机 Rust 项目中，打开 `twice(21)` 的参数提示，检查当前参数为 `n: i32`。把函数名删成 `twi`，按 Ctrl+Space，点击候选恢复 `twice`。核对撤销后的文本、光标和原始磁盘内容。
- macOS 桌面端通过 SSH 连接 Ubuntu 上的临时 `harnixd`。在 Go 标准库 `encoding/hex/hex.go` 的独立副本中增加 `size.go`，从第 3 行调用 `EncodedLen`。检查悬停文档，用 F12 跳到 `hex.go` 第 39 行，再用 Shift+F12 从四个位置中选回 `size.go` 第 3 行第 39 列。两处标签都属于同一个远端项目。参数提示为 `n int`。把 `Encoded` 补成 `EncodedLen`，再撤销，内容正确。此次跨系统测试使用临时联调程序，不依赖仓库内的主机配置。
- [桌面回归测试](../../crates/harnix-desktop/src/ui/tests_v3/navigation.rs)覆盖 390 像素宽的窗口、中文输入法组合状态、表情占用两个 UTF-16 单元、取消和键盘选项。旧请求返回时，如果切换了标签、光标已移动、修改后又撤销或写权限已失效，界面会丢弃结果。输入法测试模拟组合状态，系统候选窗仍需真机复测。
- 本机 Rust 项目中，用格式化命令把 `fn main(){` 改成 `fn main() {`。在 Ubuntu 的 Go 项目中，用快捷键整理 `size.go` 里一个函数的多处空格，与 `gofmt` 的输出一致。两端都能一步撤销。另用 SSH 读回远端文件，与格式化前逐字节比较，磁盘未被改写。
- 如果语言服务器返回其他文件的路径、越界或重叠区间，或把表情的 UTF-16 代理对拆开，整批格式化都会取消。撤销和重做后，工作台会把新内容同步给语言服务器。

### 2026-12-21 跨文件重命名

- [本机 Rust 联调](../../crates/harnix-desktop/src/ui/tests_v3/navigation.rs)从 `main.rs` 的 `nav::twice(21)` 发起重命名，预览后取消，确认未打开 `lib.rs`。再次预览并应用后，定义和调用都变成 `double`。原标签仍处于选中状态。每个文件都能一次撤销，磁盘原文未变。
- macOS 桌面端通过 SSH 连接 Ubuntu，在 390 像素宽的窗口里只打开 `main.go`，将 `Twice` 改为 `Double`。预览列出两个文件。确认后，两处调用、`math.go` 中的定义和说明注释共四处更新，分别撤销成功。操作前后从远端读取两个文件的 SHA-256，结果一致。联调使用临时项目和测试程序。
- [Go 服务端测试](../../crates/harnixd/tests/m2_services.rs)覆盖了一个版本差异。`gopls` 0.16.1 对未打开的文件返回版本号 0。服务端仅在 Go 文件未打开时将这个值视为磁盘版本，已打开的文件仍核对文档版本。
- [桌面回归测试](../../crates/harnix-desktop/src/ui/rename/tests.rs)覆盖了保留未保存草稿、取消后收到旧响应、子目录失去写权限、文件冲突、范围越界和重叠。预览后文件内容或修改位置变化时整批取消。

目前只支持把原名称直接替换为新名称。需要同时移动文件、改写其他代码或修改工作区外文件时，整批取消。单文件上限 2 MiB，整批预览上限 8 MiB，最多 10000 处。应用只改编辑器中的文本，检查后可用“全部保存”写回磁盘。

### Rust 索引和跳转计时

旧测试把第一次找到定义当成预热结束。一次追踪中，第 9 次查询已经返回目标，第 33 次查询后才收到 `quiescent=true`。两次偶发失败没有保留当时的原始响应，无法断定都由索引未完成引起。

现在 `harnixd` 订阅 `rust-analyzer` 的索引状态。建立索引时仍能查看已找到的定义和引用。遇到空结果会提示稍后再试。联调时在索引期间请求悬停曾触发 5 秒超时，现在服务端收到正在索引的通知后会直接提示等待。未收到通知时继续正常查询。字段兼容性见[协议说明](../design/protocol.md)。

小型双文件 Rust 项目在索引就绪并命中正确文件和行号后才开始计时。连续 10 轮，每轮测 10 次，100 次全部命中。各轮 P95 为 1.05 至 2.05 毫秒，低于 [NFR-P6](../requirements/nonfunctional.md) 的 300 毫秒上限。这里测的是本机服务端的缓存查询，不含索引时间和桌面绘制。

### 复测命令

```sh
cargo test -p harnix-desktop --lib tests_v3::navigation -- --nocapture
cargo test -p harnix-desktop --lib lsp_
cargo test -p harnix-desktop --lib formatting_rejects
cargo test -p harnix-desktop --lib rename::tests
cargo test -p harnix-editor --test editor_invariants
cargo test -p harnixd --test m25_dogfood dogfood_real_rust -- --nocapture
cargo test -p harnixd --test m2_services lsp_ -- --nocapture
cargo test -p harnix-protocol --test protocol_proptest lsp_index_status
```

缺少 `rust-analyzer` 或 Go 工具时，相关测试会打印跳过原因。要核对输出，单看测试总数无法确认真实语言服务器是否运行。

### 2026-12-21 用 Agent 开发 Harnix

本机桌面端能从真实的 Rust 类型错误生成修复草稿，保留原有输入。服务端用一份有意写错类型的 `harnix-core` 副本，验证了从诊断、查定义和引用、悬停文档、`lsp_symbols(path)` 单文件大纲到修改、运行测试的流程。前五批 Agent 与代码智能能力均已落地：包括沙箱长命令控制、`task_plan`、重复失败与重复只读熔断、`ContextTooLong` 恢复、优雅暂停与一键继续草稿、可选自动验证护栏（含桌面端设置开关）与验证摘要、实时步数进度与 `ctx-window-pill` 上下文水位一键压缩、干净标签自动重载、`fs_find`/`fs_write`/`fs_edit` 批量原子编辑、多 hunk diff、同文件补丁叠放与按 hunk 勾选、跨文件原子批量补丁与三方合并冲突刷新、审阅冲突总览条与全选/折叠、真实 `rust-analyzer` 与真实 `gopls` 原生快速修复（`Cmd/Ctrl+.` 与诊断面板入口）、Go 离线沙箱隔离与真实 `gopls` 诊断/修复/Seatbelt `go test ./...` 闭环、`project_context`（Rust/Go/TS/JS/Python）、`lsp_navigate` 实现与调用层级、`harnixd --agent-run` 与 `harnix-replay` 四题（含 `multifile`）4/4 冒烟。工具选择由脚本回放，真实模型验收阻塞原因与能力差距清单见 [Agent 专项路线图](agent-capability-roadmap.md)，复测命令见 [Agent 自用记录](agent-self-development.md)。

### 整仓验证

2026-12-22 在 macOS x86_64 上使用 Rust 1.100.1、Go 1.27.5、`gopls` v0.25.0、Node v24.21.0、`typescript` 6.0.3、`typescript-language-server` 6.1.0 与 `pyright` 1.1.414，`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo build --bin harnixd`、`cargo test --workspace --all-features -- --nocapture`（macOS Seatbelt 用例在沙箱外执行）和 `git diff --check` 均通过。Cargo 32 个测试套汇总 **229 个通过、0 个失败、0 个忽略**（含 `harnix-agent` 38 个、`harnix-desktop` 97 个、`harnixd` 单元 7 个、`m3_remote` 3 个、`m2_services` 13 个、`m4b2b_tools_context` 10 个；受 `HARNIX_RUN_REAL_SSH_AGENT=1` 门控的真实外网 SSH 压测默认跳过并已单独实测通过）。`experiments/agent-self-development` 的 **6 项 Python 测试**（含 `feature`、`workspace` 和 `harnix-resume`）也全部通过。

跨平台与 P2 验证结论：
- **Linux Ubuntu 26.04.1 LTS x86_64 VM（`bwrap 0.11.1`，`CARGO_BUILD_JOBS=1`）**：`cargo clippy -p harnix-agent --all-targets -- -D warnings` 零警告，`harnix-agent` 单测 **37/37 通过**（含 `bwrap_enforces_workspace_rw_deny_read_offline_and_kills_descendants`、无 `rg` 下 `context_lines` 回退修复与 `mid_turn_compaction_splits_only_at_assistant_boundary`；仅跳过需额外预取 `bit-set v0.11.1` 缓存的 1 项）。
- **Windows `x86_64-pc-windows-msvc` 目标**：`cargo clippy -p harnix-agent --target x86_64-pc-windows-msvc --all-targets -- -D warnings` 零代码警告通过（尚无 Windows 真机运行时验证）。
- **多 crate 基准 `workspace`**：`harnix-replay`（`script_replay`）**1/1 通过**（`8912 ms`，5 工具/0 错误）；`deepseek/deepseek-reasoner`（`real_model`）**1/1 通过**（`115257 ms`，23 步，36 工具/0 错误，`486126/18832` Token，0 人工干预）。

真实 `rust-analyzer`、`gopls`、`typescript-language-server`、`pyright-langserver` 四类语言服务测试均已实跑通过且无跳过（含桌面端跨文件未打开本地工作区文件的原生快速修复，以及 macOS Seatbelt 沙箱下 `go test ./...`、`node --test` 与 `python3 -m unittest` 修复闭环）。2026-12-22 真实云端模型验收与进阶压测（`real_model`）：
- 四道基础题：`deepseek/deepseek-chat` Round 2 为 **3/4**（`55593 ms`），补齐轮内 `reasoning_content` 回传后 `deepseek/deepseek-reasoner` 为 **4/4**（`110330 ms`），Codex CLI（`0.178.0`，本机默认模型）为 **4/4**（`258060 ms`）。
- 三类进阶压测（`deepseek/deepseek-reasoner`）：较大跨文件需求 `feature` **通过**（`16396 ms`，0 工具失败）；跨进程长会话中断恢复 `harnix-resume` **通过**（`52435 ms`，续接同一 `session_id` 完成）；真实 SSH 单隧道远端修复 **通过**（`connect_ms=195.88`，`11722 ms`，0 工具失败）。并修复了 `m3_remote` 并发临时目录碰撞问题。详情见 [Agent 自用记录](agent-self-development.md)。

### 还要验证

macOS、Linux（Ubuntu 26.04.1 LTS `bwrap`）、Rust / Go / TS / Python 四类真实语言服务及多 crate `workspace` / 32 步单轮自动压缩均已实测通过；后续待补 Windows 真机沙箱运行时验证与更多真实日常开发任务样本。

### 2026-12-24 升级 `rune` 并增强桌面端 UI（v0.3.0）

已将工作区 `rune` 依赖从 `ae4d6ab` 升级至 `fe9b5cf`，移除新版 `rune` 已退役的旧依赖补丁（`wgpu-hal`、`naga`、`winit`、`sctk-adwaita`、`parley_engine`），并同步开启 `retained-paint`、`partial-damage`、`layer-effects`、`uber-shaders`、`virtual-list`、`text-edit`、`text-selection`、`icons`、`desktop-shell` 和 `native-file-dialog` 等特性。

桌面端 UI 同步落地五项改进：
- 启用跨帧保留绘制复用与局部脏区更新，降低滚动和交互重绘开销。
- 在渲染器允许时，为设置弹窗、命令面板、通用弹窗、文件弹窗、SSH 弹窗背景遮罩和内联 AI 改写浮卡添加毛玻璃景深（系统开启“降低透明度”时自动跳过），并为内联改写浮卡补充立体阴影。
- 为 Agent 回复区域（标题、正文、列表、任务项、引用、代码块、表格）与内联改写 Diff 启用划选复制；引用块改为左侧强调竖线。
- 左侧栏、对话顶栏和右侧抽屉顶栏改用防误触阈值拖拽，空白区可拖动窗口而不干扰按钮点击。
- 为中间 Agent 对话区、右侧抽屉和设置弹窗添加视图级异常隔离，单个面板渲染出错时只显示“重新加载面板”卡片，不影响其余工作区操作。

### 2026-12-24 多供应商模型目录、全界面切换与自动模式（v0.3.1）

将原先“只能选一个默认供应商和静态推荐模型”的规则升级为与主流编程 Agent 一致的多供应商模式：
- **每个供应商独立配置**：API 密钥和自定义接口地址按供应商分开保存，配置或编辑第二个供应商时不会覆盖当前对话正在使用的模型，并支持清除已保存的本机密钥。
- **自动拉取可用模型列表**：服务端并发请求所有已配置供应商的模型接口（OpenAI 兼容 `GET /models` 与 Anthropic `GET /v1/models`，过滤非对话模型，遵守本机零外发策略并在失败时回退推荐列表），带 5 分钟缓存和手动一键刷新。
- **自动模式（Auto）**：按任务自动择优——带图片任务优先多模态模型，规划/审查/诊断任务优先推理模型，内联改写优先低延迟代码模型，并自动从其他已配置供应商组成跨供应商备用链。
- **全界面统一切换**：对话输入框底栏、编辑器内联 AI 改写浮卡、设置-模型与隐私默认区、设置-角色分工下拉菜单和命令面板（`切换 Agent 模型` / `刷新可用模型列表`）都支持搜索、切换任意已配置供应商模型或启用自动模式。
