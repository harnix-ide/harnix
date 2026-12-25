# Agent 专项开发计划与能力差距清单

2026-12-24 的[能力对照与可靠性审查](agent-reliability-review.md)记录了后续发现的缺陷、复现条件和修复顺序。

> 历史记录：以下内容描述当时版本；文中提到的任务步数/Token 上限、预算告警与 `harnix-resume` 入口已按 D70（2026-12-24）取消。

更新时间：2026-12-25。已完成五批核心能力建设、四项 P0 边界加固、两项 P1 闭环（TS/JS 与 Python 真实 LSP + 沙箱测试闭环、桌面端原生跨文件快速修复）、两项 P2 收口（3-crate 多包基准 `workspace`、32 步单轮自动压缩压测、Linux `bwrap` 真机回归与 Windows 交叉编译校验）、**第 2 轮能力差距与性能实测修复**（Prompt Caching 全链路与缓存命中统计、连续只读工具并发执行、异步非阻塞快照、跨文件原子编辑 `fs_multi_edit`、只读探索子代理 `subagent_explore`、无头工作区符号查询 `lsp_symbols(query)`、`fs_search(path)` 与 `proc_exec(cwd)`）、**`v0.2.2` 三项 P2 收口**（原生 Rust HTTP/HTTPS 长连接池、多模态图片输入端到端接线、后台沙箱长运行进程 `proc_start`/`proc_poll`/`proc_stop`）、**第 3 轮日常工作流与扩展能力补齐**（运行中插话/排队与 `ask_user`、`lsp_rename`/`lsp_code_actions` 与后台进程面板、截图粘贴/拖拽/SSH 远端内联传图、自定义斜杠命令与沙箱化 `PostToolUse` 钩子）、**第 4 轮规划/思考深度/记忆/完整钩子与 `deepseek-flash` 视觉验收**，以及 **第 5 轮日常高频缺口收口**（受控联网 `web_fetch`/`web_search`、Git 提交与 PR 草案辅助、独立代码审查与 Worktree 隔离子代理、编辑器内联 AI 改写 `Cmd/Ctrl+I`），并补充 **Windows 真机沙箱回归补测**（原生 AppContainer 后端，见第 11 节）。

本文按真实开发任务效果梳理 Harnix Agent 的现状、差距和改进顺序，目标是在日常开发 Harnix 自身时直接替代或接近主流编程 Agent（Codex CLI、Claude Code、Cursor Agent）的实际体验。

## 1. 现有 Agent 能力源码核验（2026-12-22）

| 能力 | 当前状态 | 核验依据 |
| --- | --- | --- |
| OpenAI 兼容 / Anthropic 原生适配器 | 已落地且实测 | `crates/harnix-agent/src/provider.rs`，双类协议一致性测试通过；已修正 DeepSeek 默认地址为 `https://api.deepseek.com`，并补齐推理模型轮内 `reasoning_content` 回传 |
| 多轮会话与流式输出 | 已落地且实测 | `runtime.rs` `start_session_turn`、`text_delta`/`reasoning_delta`/`step_progress` 事件，支持 `--session-id` 跨进程续跑 |
| Advisor / Execute 双模式 | 已落地且实测 | 普通文件直改前拍外部快照；触发器和脏缓冲强制转待审；已新增专用 `fs_write`（保留 `fs_propose_patch` 兼容） |
| 文件读取、查找、搜索、编辑、删除 | 已落地且实测 | `fs_find` 通配查找、`fs_search` 支持 `files_only`/`context_lines`、`fs_edit` 批量原子 `edits` 与候选行提示、CRLF 文件兼容 LF 多行替换并保留 `\r\n`、`fs_write` 创建/整文件写入 |
| Git 状态、差异和历史查询 | 已落地且实测 | `tool_git_status` / `tool_git_diff` / `tool_git_log` 只读执行并清洗危险环境变量；非 Git 目录返回友好提示而非工具错误 |
| 系统沙箱、命令权限和审批 | 已落地且实测 | macOS Seatbelt / Linux `bwrap` / Windows AppContainer（`windows-appcontainer`）三平台原生隔离、六层权限、HMAC 审批隔离；支持 `timeout_secs`、取消信号、子进程树终止（`kill_process_tree`）、读取线程限时排空、实时 `tool_output_delta` 和 24 KiB 头尾截断；Windows 真机回归见第 11 节 |
| 修改前快照、补丁审阅和回滚 | 已落地且实测 | 外部 `GIT_DIR` 快照、LCS 多 hunk unified diff、顾问模式同文件补丁叠放与 `reverted`、按 hunk 勾选部分应用、跨文件原子批量补丁、三方合并冲突刷新与一键撤销 |
| MCP 工具管理 | 已落地且实测 | `crates/harnix-agent/src/mcp.rs`，来源指纹锁定、显式信任、熔断与沙箱 |
| 项目指令加载 | 已落地且实测 | `instructions.rs` 分层加载 `AGENTS.md` 及额外文件名 |
| 长对话压缩、历史检索和会话分叉 | 已落地且实测 | 两阶段压缩、索引检索、fork/rewind、Token 用量校准、旧 `fs_read` 无损折叠、`ContextTooLong` 紧急压缩与单轮超大 `ToolResult` 临时裁剪重试 |
| 多角色及模型路由 | 已落地且实测 | 四层覆盖链、备用模型自动回退、`task_completed` 上报回退后的真实生效模型 |
| LSP 诊断、导航、大纲与快速修复 | 已落地且实测 | 磁盘独立检查、`lsp_symbols(path)` 单文件大纲、`implementation`/`incoming_calls`/`outgoing_calls`、`project_context`（Rust/Go/TS/JS/Python）；Rust/Go/TS/Python 四类语言均已通过真实语言服务实测（含 `rust-analyzer`、`gopls`、`typescript-language-server` 快速修复与 `pyright-langserver` 类型诊断），桌面端支持跨文件未打开本地工作区快速修复（两阶段校验、不自动写盘、逐文件单步撤销） |
| 离线构建与只读依赖缓存 | 已落地且实测 | `sandbox/policy.rs` `isolated_cargo_home` 与 `isolated_go_env`，macOS Seatbelt 下均实测跑通离线测试；Windows AppContainer 下也已实测跑通隔离 Cargo/Go 构建（见第 11 节） |
| 暂停、停止跳过未执行工具与恢复 | 已落地且实测 | 取消跳过同批未执行工具、`pause_after_step` 优雅暂停、`interrupted` 遗留状态自动修正、桌面端“继续未完成任务”仅填草稿 |
| 任务规划、循环保护与验证护栏 | 已落地且实测 | `task_plan` 持久化（兼容 `title`/`content`/`description`/`name`）、重复失败与重复只读熔断、`require_verification_before_finish` 全链路设置开关 |
| 桌面端实时状态展示 | 已落地且实测 | 实时 Token `usage`、实际生效模型（含回退）、`agent-plan-card`、`agent-live-tool-output`、`步骤 X/Y`、`ctx-window-pill` 一键压缩、`turn-interrupted` 恢复提示和 `turn-verify-summary` |

## 2. 真实模型验收与同题对照现状（2026-12-22）

本机环境：macOS x86_64，Rust `1.100.1`，`rust-analyzer 1.100.1`，Go `1.27.5`，`gopls v0.25.0`，Node `v24.21.0`（nvm），`typescript 6.0.3`，`typescript-language-server 6.1.0`，`pyright 1.1.414`，Codex CLI `0.178.0`。已通过桌面端保存 DeepSeek 凭据（`0600` 权限，未打印任何密钥明文）；**本地模型支持按用户要求向后放、当前不做**。

| 场景 / 组合（均为 `real_model`） | 通过/总数 | 总耗时(ms) | 工具调用(失败) | Token(入/出) | 备注 |
| --- | ---: | ---: | ---: | ---: | --- |
| Harnix + `deepseek/deepseek-chat`（Round 2，四题） | 3/4 (75.0%) | 55593 | 39 (3) | 151005 / 5410 | `crlf` 失败于额外回归测试的独立末尾 `\r` 边界；运行时零故障 |
| Harnix + `deepseek/deepseek-reasoner`（四题） | **4/4 (100.0%)** | 110330 | 48 (6) | 224327 / 11081 | 补齐轮内 `reasoning_content` 回传后一次全过；`multifile` 中触发一次循环保护并自愈 |
| Codex CLI（`0.178.0`，本机默认模型，四题） | **4/4 (100.0%)** | 258060 | 35 (10) | 773527 / 5551 | 不同底层模型组合对照，不直接横向比较“步数” |
| 进阶：较大跨文件需求 `feature`（`deepseek-reasoner`） | **通过** | 16396 | 7 (0) | 43065 / 2981 | 新建 `src/range.rs` + 扩展 `LineMap` |
| 进阶：跨进程长会话恢复 `harnix-resume`（`deepseek-reasoner`） | **通过** | 52435 | 23 (1) | 209196 / 9443 | Turn 1 `max_steps_reached` 中断，Turn 2 新进程续接同一 `session_id` 完成 |
| 进阶：真实 SSH 单隧道远端修复（`deepseek-reasoner`） | **通过** | 11722 | 6 (0) | 16429 / 892 | 建连 `195.88 ms`，修复远端 `utf16` 并通过远端 `cargo test --offline` |

详细逐题明细与 `eval_harnix.py` 复测命令见 [Agent 自用记录](agent-self-development.md)。

## 3. 核心能力差距清单（P0、P1 与 P2 已全部收口）

### P0 差距（已全部完成并实测）

| 优先级 | 编号 | 差距描述 | 状态与闭环说明 |
| --- | --- | --- | --- |
| P0 | GAP-1 | 长命令超时、真正中断（kill 子进程树）、实时输出推送和输出头尾限流 | **已完成并加固**：macOS Seatbelt / Linux `bwrap` 流式 `spawn`、`timeout_secs`、取消信号、`kill_process_tree` 清理孙进程、读取线程限时排空防挂死、实时 `tool_output_delta`、24 KiB 头尾截断 |
| P0 | GAP-2 | 结构化任务计划（`task_plan`）与分阶段进度展示 | **已完成并加固**：持久化进会话、`plan_updated` 同步桌面计划卡片，兼容 `title`/`content`/`description`/`name` 别名 |
| P0 | GAP-3 | 重复失败检测（循环熔断）与 `ContextTooLong` 自动压缩重试 | **已完成并加固**：连续失败第 2 次提示、第 3 次 `loop_guard_triggered` 短路拦截；重复只读熔断；`ContextTooLong` 先尝试紧急压缩，历史无可压缩时再临时裁剪单轮超大 `ToolResult` 重试 |
| P0 | GAP-4 | 项目级代码理解（`fs_find`、`lsp_symbols(path)`、`fs_search` 高级模式） | **已完成并实测**：补齐 `fs_find`、`fs_search(files_only/context_lines)`、`lsp_symbols(path)`、`project_context`（Rust/Go/TS/JS/Python）与调用层级查询 |
| P0 | GAP-5 | 多处编辑能力、失败候选行提示、多 hunk unified diff | **已完成并加固**：`fs_edit` 支持单文件批量 `edits` 原子应用与候选行提示、CRLF 文件自动兼容 LF 多行片段并保持 `\r\n` 行尾、`fs_write` 独立写入、LCS 多 hunk diff |
| P0 | GAP-6 | 桌面端实时 Token、回退后真实模型、计划步骤条、实时输出与中断恢复提示 | **已完成并实测**：主舞台展示 `步骤 X/Y`、`ctx-window-pill` 一键压缩、实时 Token、回退模型、计划卡片、实时输出预览、验证摘要与中断恢复草稿 |

### P1 差距（已全部完成并实测）

| 优先级 | 编号 | 差距描述 | 状态与闭环说明 |
| --- | --- | --- | --- |
| P1 | GAP-7 | TypeScript / JavaScript 与 Python 真实 LSP 诊断、导航与快速修复验收 | **已完成并实测**：本机安装 `typescript@6.0.3`、`typescript-language-server@6.1.0`、`pyright@1.1.414` 并软链到 `/usr/local/bin`；补齐 `mts`/`cts`/`mjs`/`cjs`/`pyi`、按扩展名 `languageId`、`default_ts_server_path`/`default_python_server_path`、`_typescript.applyWorkspaceEdit`、沙箱默认安全命令 `node` 及 `tsserver 6.x` 无版本号诊断安全适配（`didClose` 后消费空诊断清理通知，Pyright/Rust/Go 继续严格核对版本号）。真实 `m2_services` 与 `m4b2b_tools_context`（macOS Seatbelt 下 `node --test` 与 `python3 -m unittest`）全部实跑通过 |
| P1 | GAP-8 | 跨文件未打开目标的原生快速修复自动打开与审阅 | **已完成并实测**：`accept_code_action` 升级为两阶段原子预检与应用，支持已打开标签与未打开的本地常规非符号链接工作区文件（拦截工作区外、`.git`、只读、超 2 MiB、冲突/保存中及重叠区间）；不自动写盘、保持原焦点、逐文件单步撤销；远端模式仍提示先打开或交给 Agent |

### P2 差距（已完成 / 跨平台真机说明）

| 优先级 | 编号 | 差距描述 | 状态与闭环说明 |
| --- | --- | --- | --- |
| P2 | GAP-9 | 更大规模多 crate 重构任务与长对话（>30 步）压测基准 | **已完成并实测**：`bench.py` 新增 3-crate 离线 Cargo 工作区基准题 `workspace`（`ws-core`/`ws-edit`/`ws-lsp`），`harnix-replay` **1/1 通过**（`8912 ms`，5 工具/0 错误，标为 `script_replay`），`deepseek/deepseek-reasoner` **1/1 通过**（`115257 ms`，23 步，36 工具/0 错误，`486126/18832` Token，0 人工干预，标为 `real_model`）。新增 `long_session_over_30_steps_with_compaction_and_recovery` 并修复单轮超长任务无法触发自动压缩的盲区（新增 `find_safe_mid_turn_tail_start` 在 `Assistant` 边界安全切分） |
| P2 | GAP-10 | Windows / Linux 沙箱与 `kill_process_tree` 跨平台真机回归 | **Linux 与 Windows 真机均已通过**：`kill_process_tree` 改为 Unix `ps -eo pid=,ppid=`（自动探测 `ps`/`kill` 路径）与 Windows 零 `unsafe` `taskkill /PID /T /F`，`default_for_workspace` 兼容 `USERPROFILE`；修复无 `rg` 环境下 `collect_search_hits_filtered` 缺失 `context_lines` 的问题。在 **Ubuntu 26.04.1 LTS x86_64 VM（`bwrap 0.11.1`）** 实测 `clippy -D warnings` 零警告、`harnix-agent` **37/37 通过**（含 `bwrap` 隔离/断网/杀进程树，仅跳过需预取 `bit-set v0.11.1` 的 1 项）；**Windows 11 真机（`x86_64-pc-windows-msvc`，Rust 1.100.1）** 默认沙箱后端为原生 AppContainer（`windows-appcontainer`），`cargo fmt`、`clippy -D warnings` 通过，全工作区 **396 通过、0 失败、0 忽略**（含 `harnix-win-sandbox` 7/7、`harnix-agent` 129/129 与 `harnixd` 全部单元/集成测试）；修复 ConPTY 初始化光标查询应答与 `\\?\` 工作目录规范化后，3 个 PTY 联动用例已恢复并通过，详见第 11 节 |

## 4. 分批交付计划

### 第一批（已完成并实测）

1. **沙箱长命令控制**：`CommandRunOptions`、`CommandOutput`（`timed_out`/`cancelled`）、macOS Seatbelt / Linux `bwrap` 流式 `spawn` + `try_wait` + `kill`、实时 `tool_output_delta`、回填 24 KiB 头尾智能截断、`proc_exec` 可选 `timeout_secs`、遗留 `running` 会话加载修正为 `interrupted`。已通过超时终止、取消中断、实时流式输出与 UTF-8 安全截断单元测试。
2. **自主执行控制**：`task_plan` 内置工具与持久化、`plan_updated` 事件、重复失败检测（第 2 次纠偏提示，第 3 次短路拦截并触发 `loop_guard_triggered`）、`ContextTooLong` 紧急压缩自动重试 1 次、`max_tokens` 8192、默认 `task_max_steps` 24（同步 `harnix-workspace` 配置默认值）、修复 `task_completed` 上报回退后的真实模型。已通过模拟接口端到端单测。
3. **代码理解与编辑**：新增 `fs_find`；`fs_search` 支持 `files_only` 和 `context_lines`；`lsp_symbols` 传 `path` 查询单文件 `documentSymbol` 大纲（已通过真实 `rust-analyzer` 实测返回 `harnix-core` 结构体、字段、方法与行号范围）；`fs_edit` 支持单文件批量 `edits`（原子应用、一次快照、任一失败整批取消）与失败候选行提示；`build_simple_unified_diff` 升级为公共前后缀裁剪 + LCS 多 hunk 行级 diff。
4. **桌面端同步**：渲染任务计划步骤卡片（`agent-plan-card`）、工具运行中实时输出预览（`agent-live-tool-output`）、实时 Token 用量、实际生效模型（含回退）和 `interrupted` 会话恢复提示（`turn-interrupted`），已覆盖 390px 与 1280px 渲染测试。

**本批验证结果（2026-12-21，macOS x86_64，Rust 1.100.1）**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check` 均通过；整仓测试 **195 通过、0 失败、0 忽略**（含 `harnix-agent` 28 项、`harnix-desktop` 87 项，真实 macOS Seatbelt 与 `rust-analyzer` 均实际运行）；`experiments/agent-self-development` **5 项 Python 单测通过**。未调用真实云端模型，不声称已完成真实模型验收。

### 第二批（已完成并实测）

1. **顾问模式同文件补丁叠放、按 hunk 勾选和一键撤销**：
   - 顾问模式下同一任务对同一文件连续编辑时，合并进同一个待审补丁（保留最初 `base_sha256`；抵消回磁盘原文时消耗旧令牌并标记 `reverted`；其余合并因 `new_sha256` 变更让旧 HMAC 令牌自然失效，并签发新令牌）。`fs_read` 对已有待审补丁的文件返回 `[待审预览 ...]` 视图。
   - `AgentPatchDecisionReq` 新增 proto3 字段 `accepted_hunks`（空数组仍表示整份应用）；`apply_selected_hunks` 保留 CRLF 与无尾换行；部分应用标记为 `partially_applied` 并写入审计。
   - 桌面审阅面板在多 hunk 时于 `@@` 标题提供勾选框（`hunk-{id}-{idx}`），并新增“撤销最近改动”（`review-undo-last-btn`）打开最近快照回滚确认框。
2. **项目级代码理解**：新增只读工具 `project_context`（识别 Cargo 工作区成员、入口、内部/反向依赖、`tests/*.rs` 和推荐离线测试命令，并探测 `go.mod` / `package.json` / `pyproject.toml`）；`lsp_navigate` 扩展支持 `implementation`、`incoming_calls` 和 `outgoing_calls`（服务端已通过真实 `rust-analyzer` 实测）。
3. **Token 预算校准与无损去重**：新增 `estimate_message_tokens` / `estimate_messages_tokens`，压缩前取上次服务端真实 `input_tokens` 与本地估算的较大值（压缩后重置）；`build_active_context_messages` 折叠被后续写入或覆盖范围读取取代的大体积旧 `fs_read` 输出（不改写持久化 `all_messages`）。
4. **无头评测入口与回放冒烟**：`harnixd` 新增 `--agent-run` CLI 模式（接真实 `LspManager`、`AgentManager` 与 OS 沙箱，遵守 D60 `egress_mode`，仅从环境变量读密钥并输出 `TaskProvenance` JSON）。`eval_harnix.py` 默认调用 `target/debug/harnixd`，并新增 `--runner harnix-replay`（严格标为 `script_replay`，不代表真实模型）。

**本批验证结果（2026-12-21，macOS x86_64，Rust 1.100.1）**：`cargo test --workspace --all-features`（macOS Seatbelt 用例在沙箱外执行）32 个测试套汇总 **199 通过、0 失败、0 忽略**（含 `harnix-agent` 30 项、`harnix-desktop` 88 项；`lsp_implementation_and_call_hierarchy_and_headless_run` 单独 `--nocapture` 确认真实 `rust-analyzer` 执行通过且无跳过）。`experiments/agent-self-development` **6 项 Python 单测通过**；`eval_harnix.py --runner harnix-replay --cases type utf16 crlf` 端到端冒烟 **3/3 通过**（9 次工具调用 0 失败，耗时 10170 ms，严格标为 `script_replay`）。本批修复了 2 个实测暴露的问题：`tool_propose_patch` 叠放时提前按 `(task_id, patch_id)` 占消费位导致新令牌被拦，以及 `harnix-replay` 的 `crlf` 回放替换串不唯一。未调用真实云端模型，不声称已完成真实模型验收。

### 第三批（已完成并实测）

1. **跨文件原子批量补丁与冲突恢复**：
   - `harnix-protocol` 新增 `AgentPendingPatch.disk_conflicted` / `conflict_reason`、`AgentPatchBatchItem`、`AgentPatchBatchDecisionReq/Resp`、`AgentPatchRebaseReq/Resp`（`ControlEnvelope.payload` tags `92..=95`）。
   - `harnix-agent` 新增 `PendingPatch.base_content`、纯函数 `three_way_merge_text`（保留 CRLF 与无尾换行）、`patch_disk_conflict`、`rebase_pending_patch`（刷新 HMAC 令牌，抵消时标 `reverted`）和 `decide_patches_batch`（两阶段校验、单次外部快照、中途写入失败自动回滚）。
   - `harnixd` 将两条新 RPC 纳入工作区写控制权（`write_permission`）；`handle_status` 上报磁盘冲突状态。
   - 桌面审阅面板选中 `>=2` 个补丁时走单次批量原子 RPC，新增“全选/取消全选”（`review-select-all-btn`）、“全部折叠/展开”（`review-collapse-all-btn`）、顶部冲突总览条（`review-conflict-banner`）、单卡“磁盘已变化”/“编辑器未保存”徽标和“三方合并刷新”按钮（`review-rebase-{id}`）。
2. **Rust / Go 原生快速修复**：
   - `harnix-protocol` 新增 `LspCodeAction` 与 `LspQueryResp.code_actions`。
   - `harnixd` 缓存原始诊断 `raw_diagnostics`，声明 `codeAction` 能力，请求时传入当前行相交诊断，按 `isPreferred` 与 `quickfix` 优先排序，必要时调用 `codeAction/resolve`（最多 20 条），兼容 `changes` / `documentChanges` 并拦截越界、`.git`、文件资源操作和超限编辑。
   - `harnix-workspace` 与 `harnix-desktop` 新增 `lsp.quick_fix` 命令与 `Cmd/Ctrl+.` 快捷键、`quickfix-menu`（单步撤销、不自动写盘、拒绝跨文件未打开目标），并在诊断面板新增“快速修复”按钮（`diag-quickfix-{idx}`）。
3. **Go 诊断、沙箱隔离与 Agent 修复**：
   - `harnixd/src/lsp.rs` 新增 `default_gopls_path`（依次查 `GOBIN`、`GOPATH/bin`、`~/go/bin` 与系统常见目录）。
   - `sandbox/policy.rs` 新增 `isolated_go_command` / `isolated_go_env`：对 `go test`/`build`/`vet`/`list` 隔离 `GOCACHE`、`GOTMPDIR`、`GOENV`、`GOPROXY=off`、`GOSUMDB=off`、`GOTELEMETRY=off`，存在宿主 `GOMODCACHE` 时仅只读挂载。
   - `project_context` 支持解析 `go.mod` 模块名、`*_test.go` 并推荐离线 `go test ./...`；新增模拟 `gopls` 端到端测试跑通 `.go` 诊断、快速修复和 Agent 修复闭环。

**本批验证结果（2026-12-21，macOS x86_64，Rust 1.100.1）**：`cargo test --workspace --all-features`（macOS Seatbelt 用例在沙箱外执行）32 个测试套汇总 **208 通过、0 失败、0 忽略**（含 `harnix-agent` 32 项、`harnix-desktop` 92 项、`m2_services` 10 项、`m4b2b_tools_context` 6 项）。`lsp_real_rust_analyzer_quick_fix` 与桌面端 `rust_quick_fix_live_applies_and_undoes` 均确认真实 `rust-analyzer` 执行通过且无跳过。本机未安装 Go/`gopls`，Go 诊断、快速修复和 Agent 修复通过 **模拟 `gopls`** 与沙箱隔离单测验证（真实 `gopls` 用例按约定跳过，待装 Go 或 Linux 环境复测）。本批修复了 1 个关键协议问题（`ControlEnvelope.payload` 的 `tags` 漏列 `92..=95`）。`experiments/agent-self-development` **6 项 Python 单测通过**。未调用真实云端模型，不声称已完成真实模型验收。

### 第四批（已完成并实测）

1. **优雅暂停与一键继续（不强杀命令、不自动重跑）**：
   - `AgentCancelReq` 新增 `pause_after_step`（tag `3`）；`AgentRuntime` 新增 `pause_flags`、`pause_task` 与 `finish_paused`，在当前工具批次完成后落盘 `status = "paused"`、写审计并推送 `task_paused`（含剩余待办步数）。
   - 桌面端运行中显示“暂停”按钮（`agent-pause-btn`），收到 `task_paused`（或已执行工具后中断/取消）时显示“继续未完成任务”（`turn-resume-btn`），点击仅把未完成计划步骤填入输入框草稿，绝不自动发送。
2. **重复只读循环保护与验证护栏**：
   - 同一只读工具与相同归一化参数在工作区无写入/`proc_exec` 期间连续成功第 3 次时拦截，避免原地反复读取浪费步数与 Token（写操作或命令执行后重置）。
   - `TaskProvenance` 新增 `modified_files`、`verification_status`（`none`/`verified`/`unverified`/`failed`）、`last_verification_command`；`AgentRuntimeConfig.require_verification_before_finish`（及无头 `--require-verification`，默认关闭以兼容既有回放测试）开启时，Execute 模式改完代码未验证即结束会触发 1 次自动验证提醒。
3. **干净标签自动重载与改动验证摘要**：
   - 补丁批准、批量批准、快照回滚以及 `task_completed`/`task_paused` 后自动调用 `reload_clean_open_tabs` 重载未修改且无冲突的本机已打开标签，保持脏/冲突标签原样不覆盖。
   - 桌面端助手消息下方新增 `turn-verify-summary-{idx}`，展示验证状态徽标、改动文件数、可点击打开的文件按钮和最近验证命令。
4. **多文件重构对照题扩展**：
   - `experiments/agent-self-development/bench.py` 新增第 4 题 `multifile`（拆分到 `src/cursor.rs` 与 `src/lib.rs` 的双处关联缺陷），`eval_harnix.py` 接入 `multifile` 的 `harnix-replay` 回放序列（严格标为 `script_replay`）。

**本批验证结果（2026-12-21，macOS x86_64，Rust 1.100.1）**：`cargo test --workspace --all-features`（macOS Seatbelt 用例在沙箱外执行）32 个测试套汇总 **212 通过、0 失败、0 忽略**（含 `harnix-agent` 33 项、`harnix-desktop` 94 项、`m4b2b_tools_context` 7 项）。`experiments/agent-self-development` **6 项 Python 单测通过**（含 `multifile` 故障必败与双文件修复必过）；`eval_harnix.py --runner harnix-replay --cases type utf16 crlf multifile` 端到端冒烟 **4/4 通过**（14 次工具调用 0 失败，耗时 15456 ms，严格标为 `script_replay`）。未调用真实云端模型，不声称已完成真实模型验收。

### 第五批（已完成并实测）

1. **本机安装 Go 与真实 `gopls` 闭环实测**：
   - 使用官方 darwin-amd64 预编译包安装 `go 1.27.5` 到 `/Users/xdo/.local/go`，通过 `go install golang.org/x/tools/gopls@latest` 安装 `gopls v0.25.0`，均已软链到 `/usr/local/bin`（`default_gopls_path()` 自动发现）。
   - 既有 `lsp_real_gopls_cross_file_navigation` 实际运行通过且无跳过；新增 `lsp_real_gopls_quick_fix`（真实 `gopls` 返回 `Organize Imports`，应用后移除未使用 `"fmt"` 并确认诊断归零）与 `go_real_gopls_diagnostics_and_sandbox_go_test_agent_repair`（真实 `gopls` 诊断 -> `fs_edit` 修复 -> 复检 -> 真实 macOS Seatbelt 沙箱内 `go test ./...` 退出码 0，标记 `verified`）。
2. **实时步数进度、上下文窗口水位与一键压缩**：
   - `AgentRuntime::run_turn_core` 在每步模型调用前与收到真实 `usage.input_tokens` 后推送 `step_progress` 事件（含 `step`、`max_steps`、`active_context_tokens`、`context_window_tokens`）。
   - 桌面端运行态横幅显示 `步骤 X/Y`，顶部新增 `ctx-window-pill`（按 `<65%` / `65%-84%` / `>=85%` 着色），任务空闲时点击直接触发会话压缩，收到 `context_compacted` 时重置占用。
3. **验证护栏全链路配置与桌面设置开关**：
   - `require_verification_before_finish`（默认 `false`）已打通 `harnix-workspace` `AgentConfig` 与 JSON Schema、`harnix-protocol` `AgentProviderConfigReq/Resp`、`harnixd` `handle_provider_config`/`map_agent_config` 及桌面端设置页开关（`settings-require-verification-toggle`）。
4. **专用 `fs_write` 工具与多语言 `project_context`**：
   - 新增专用 `fs_write`（`path` / `content` / `summary`，保留 `fs_propose_patch` 向下兼容），复用 `apply_or_propose_write` 完整保留 Advisor 补丁叠放、Execute 外部快照、脏缓冲保护、工作区越界拦截与 `modified_files` 追踪；桌面工具卡片同步高亮。
   - `project_context` 新增 TS/JS（`package.json` 脚本、lockfile 包管理器、`workspaces`、`*.test.*`/`*.spec.*`）和 Python（`pyproject.toml` 项目名、`test_*.py`/`*_test.py`、`pytest` 或 `unittest` 命令）识别。

**本批验证结果（2026-12-21，macOS x86_64，Rust 1.100.1，Go 1.27.5，`gopls` v0.25.0）**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check` 均通过；`cargo test --workspace --all-features -- --nocapture`（macOS Seatbelt 用例在沙箱外执行）32 个测试套汇总 **217 通过、0 失败、0 忽略**（零跳过；含 `harnix-agent` 34 项、`harnix-desktop` 96 项、`harnix-workspace` 7 项、`m2_services` 11 项、`m4b2b_tools_context` 8 项）。`lsp_real_gopls_cross_file_navigation`、`lsp_real_gopls_quick_fix`、`go_real_gopls_diagnostics_and_sandbox_go_test_agent_repair` 均实跑通过且无跳过。`experiments/agent-self-development` **6 项 Python 单测通过**；`eval_harnix.py --runner harnix-replay --cases type utf16 crlf multifile` 端到端冒烟 **4/4 通过**（14 次工具调用 0 失败，耗时 28134 ms，严格标为 `script_replay`）。

### 首次真实云端模型验收（2026-12-22，DeepSeek `deepseek-chat`，`real_model`）

- 已完成 `3c86e99`（DeepSeek 默认地址修正为 `https://api.deepseek.com`、`harnixd --agent-run` 支持 `--use-saved-credentials`）以及非 Git 目录 `git_status` 友好提示、评测脚本 `--save-dir` 与 `tool_errors_by_name`。
- 两轮真实 `deepseek/deepseek-chat` 验收均为 **3/4（75.0%）** 通过（`type`/`utf16`/`multifile` 均 0 人工干预独立通过，`crlf` 均失败于额外回归测试 `editor_position_regression` 的独立末尾 `\r` 边界）。Round 2 总耗时从 72704 ms 降至 **55593 ms**，工具错误从 8 次降至 **3 次**（全部为有意复现故障的 `cargo build/test` exit 101，运行时/协议/沙箱零故障），Token 从 `179971/6156` 降至 **`151005/5410`**。
- 同日用本机 Codex CLI（`0.178.0`，本机默认模型）完成四题横向对照：**4/4（100.0%）** 通过，总耗时 `258060 ms`，工具调用 `35 (10 失败)`，Token `773527/5551`，人工干预 `0` 次。
- 同日排查发现 `build_openai_payload` 未在轮内回传 `reasoning_content`，补齐后（仅保留当前用户轮次内的 `reasoning_content`，跨轮自动省略）实测 **`deepseek/deepseek-reasoner`**：**4/4（100.0%）** 独立通过，总耗时 `110330 ms`，工具调用 `48 (6 失败，全为 proc_exec)`，Token `224327/11081`，人工干预 `0` 次（`multifile` 中实际触发一次重复失败循环保护并自愈通过）。
- 同日完成三类进阶真实压测（`deepseek/deepseek-reasoner`，并新增 `harnixd --agent-run --session-id`、`bench.py` 第 5 题 `feature`、`harnix-resume` 和 `m3_remote` SSH Agent 测试）：
  - 较大跨文件需求 `feature`：**通过**（`16396 ms`，6 步，7 次工具调用 0 失败，Token `43065/2981`；初跑因题目未说明禁改原 `mod tests` 触发 `scope_violation`，补充范围说明后重跑通过）。
  - 跨进程长会话中断恢复 `harnix-resume`：**通过**（`52435 ms`，Turn 1 `max_steps_reached` 落盘，Turn 2 新进程续接同一 `session_id` 完成，共 21 步，23 次工具调用 1 失败，Token `209196/9443`）。
  - 真实 SSH 单隧道断线重连（`SSH_AGENT_RECONNECT_MS=177.26 reused=true`）与真实 `deepseek-reasoner` 经真实 SSH 隧道修复远端工作区（`connect_ms=195.88`，`11722 ms`，6 次工具调用 0 失败，Token `16429/892`）：**均通过**。
- 最新整仓回归（`cargo test --workspace --all-features -- --nocapture`，不设 `HARNIX_RUN_REAL_SSH_AGENT`）：32 个测试套汇总 **229 通过、0 失败、0 忽略**（含 P0 边界加固、P1 TS/Python 真实 LSP 与桌面跨文件快速修复、P2 单轮内安全压缩切分与 32 步自动压缩压测、`tsserver` `syntaxDiag -> semanticDiag` 500ms 静默防抖修复；`rust-analyzer`/`gopls`/`typescript-language-server`/`pyright-langserver` 四类真实语言服务均实际执行且零跳过；受环境变量门控的真实外网 SSH 压测默认跳过并已单独实测通过）。详情见 [Agent 自用记录](agent-self-development.md)。

### P1 闭环（2026-12-22，GAP-7 & GAP-8）

1. **TS/JS 与 Python 真实语言服务及沙箱测试闭环（GAP-7）**：
   - 安装 `typescript@6.0.3`（注：`typescript@7.1.2` 不含 `lib/tsserver.js`，因此选用 `typescript-language-server@6.1.0` 依赖的 6.0.3）、`typescript-language-server@6.1.0` 与 `pyright@1.1.414` 并软链至 `/usr/local/bin`。
   - 补齐 `.mts`/`.cts`/`.mjs`/`.cjs`/`.pyi` 语言识别、按扩展名区分 `languageId`（`typescriptreact`/`javascript`/`javascriptreact`）、用户目录自动发现（`default_ts_server_path`/`default_python_server_path`）、`_typescript.applyWorkspaceEdit` 兼容提取与 `permissions.rs` 沙箱默认安全命令 `"node"`。
   - 实测发现 `pyright-langserver 1.1.414` 正常携带精确 `version`，而 `typescript-language-server 6.1.0` 不支持 pull 诊断且始终省略 `version`，并在 `didClose` 后补发一条无版本号空诊断清理通知；据此在 `crates/harnixd/src/lsp/inspect.rs` 增加 `close_inspected_doc`（持有 `serial` 锁时消费该清理通知）并仅对 TypeScript 允许 `version == None`，Rust/Go/Python 仍严格匹配版本号。
   - 通过 `lsp_real_typescript_navigation_diagnostics_and_quick_fix`（返回 `Remove unused declaration for: 'unusedVal' (1 edits)` 并归零）、`lsp_real_python_navigation_and_diagnostics` 及 `ts_and_python_real_lsp_diagnostics_and_agent_repair`（macOS Seatbelt 下 `node --test math.test.ts` 与 `python3 -m unittest` 均退出码 0）。
2. **桌面端原生跨文件快速修复（GAP-8）**：
   - `crates/harnix-desktop/src/ui/assist.rs` 的 `accept_code_action` 改为两阶段原子预检与应用，支持同时修改已打开标签和未打开的本地常规非符号链接工作区文件；拦截工作区外、`.git`、符号链接、只读、超 2 MiB、保存中/冲突与重叠区间；不自动写盘、保持原标签焦点、逐文件单步撤销；远端模式仍提示先打开或交给 Agent。
   - 通过 `quick_fix_menu_applies_edits_with_single_undo_and_rejects_unopened_file` 与 `quick_fix_applies_cross_file_unopened_workspace_file_with_single_undo_and_rejects_unsafe_targets`。

### P2 收口（2026-12-22，GAP-9 & GAP-10）

1. **多 crate 基准与 >30 步长对话自动压缩（GAP-9）**：
   - `experiments/agent-self-development/bench.py` 新增第 6 题 `workspace`（3-crate 离线 Cargo 工作区 `ws-core`/`ws-edit`/`ws-lsp`），`eval_harnix.py` 新增 `--max-steps` 与 `workspace` 回放序列；`test_bench.py` 验证初始必败、三包修复后必过（6/6 Python 单测通过）。
   - `workspace` 实测：`harnix-replay`（`script_replay`）**1/1 通过**（`8912 ms`，6 步，5 工具/0 错误）；`deepseek/deepseek-reasoner`（`real_model`）**1/1 通过**（`115257 ms`，23 步，36 工具/0 错误，`486126/18832` Token，0 人工干预）。
   - `crates/harnixd/tests/m4b2b_tools_context.rs` 新增 `long_session_over_30_steps_with_compaction_and_recovery`，实测挖出 `find_safe_tail_start` 仅在 `ChatRole::User` 边界切分导致单轮 >30 步无法触发自动压缩的盲区；新增 `find_safe_mid_turn_tail_start` 在 `Assistant` 边界安全切分（不拆散工具调用对），并确保 `maybe_compact_before_step` 返回 `true` 时无条件清零 `last_prompt_tokens`。
   - 并发全仓回归中发现 `typescript-language-server 6.1.0` 会先推 `syntaxDiag` 空诊断再推 `semanticDiag` 造成偶发竞态；在 `crates/harnixd/src/lsp/inspect.rs` 为 TypeScript 增加最多 `500ms` 静默防抖窗口后，一次性全仓 **229/229 通过**。
2. **跨平台沙箱加固与 Linux `bwrap` 真机验证（GAP-10）**：
   - `crates/harnix-agent/src/sandbox/policy.rs`：`kill_process_tree` 改用 Unix `ps -eo pid=,ppid=`（自动选择 `/bin/ps` / `/usr/bin/ps` / `ps` 与 `kill`）和 Windows 零 `unsafe` `taskkill /PID /T /F`；`default_for_workspace` 兼容 `USERPROFILE`；`isolated_go_command` 等补齐 `#[cfg(unix)]`。
   - 在真实 **Ubuntu 26.04.1 LTS x86_64 VM（`bwrap 0.11.1`）** 发现无 `rg` 时 `collect_search_hits_filtered` 忽略 `context_lines`，修复后 `CARGO_BUILD_JOBS=1` 下 `clippy -D warnings` 零警告、`harnix-agent` **37/37 通过**（含新增 `bwrap_enforces_workspace_rw_deny_read_offline_and_kills_descendants`；仅跳过需额外预取 `bit-set v0.11.1` 缓存的 1 项）。
   - **Windows `x86_64-pc-windows-msvc`**：2026-12-22 仅完成 `cargo clippy -p harnix-agent --target x86_64-pc-windows-msvc --all-targets -- -D warnings` 零代码警告通过（仅 manifest 提示 `tempfile` 在 Windows 下未用）；**2026-12-25 已补做 Windows 11 真机运行时验证并改为原生 AppContainer 后端，见第 11 节**。
   - **Windows 真机补记（2026-12-25）**：默认后端改为 `WindowsAppContainerBackend`（`windows-appcontainer`），AppContainer 隔离、离线 Cargo/Go 构建、MCP stdio、PostToolUse 钩子、后台进程、LSP、六层权限、沙箱拒绝诊断与授权画像升级等真机通过；详见第 11 节。

### 后续推进（按用户优先级）

1. **本地模型支持按用户要求向后放，当前不做**；继续优先提升真实开发任务完成效果。
2. P0、P1 及第 2 轮高优先级性能/能力修复已收口，详见下文第 5 节。
3. 后续待条件具备时继续推进的 P2 项：原生 HTTPS 连接池（替代按次启动 `curl`）、多模态图片输入端到端接线、后台长驻命令与状态轮询/停止及更大规模多任务多次重复评测；Windows 真机沙箱运行时验证已于 2026-12-25 补测完成（见第 11 节）。

## 5. 第 2 轮能力差距与性能实测及修复（2026-12-23）

### 5.1 实测基线与对照（均为单次样本，严格区分 `real_model` 与 `script_replay`）

本轮补测了 Codex CLI（`0.178.0`，本机默认模型）在两道较难公开基准题上的成绩，并在 Harnix 8-crate 仓库本身做了微基准：

- **Codex CLI `feature`（`real_model`）**：通过，`101,493 ms`，17 工具（2 失败），Token `265,301 / 3,371`，0 人工干预。
- **Codex CLI `workspace`（`real_model`）**：通过，`112,850 ms`，17 工具（3 失败），Token `312,893 / 3,422`，0 人工干预。
- **原 Harnix `deepseek-reasoner` `workspace`（`real_model`）**：通过，`115,257 ms`，23 步，36 工具（0 失败），Token `486,126 / 18,832`（工具调用次数是 Codex CLI 的 2.1 倍、输入 Token 是 1.55 倍）。
- **本仓微基准（8 个 crate）**：外部 `GIT_DIR` 快照 `ShadowSnapshotManager::capture()` 冷启动 **598.3 ms**、热态 **51.4 ms/次**（原在异步线程中同步阻塞调用）；`rg` 全仓搜索 **27.6 ms**。

### 5.2 本轮发现并已修复的 P0/P1 差距

| 优先级 | 差距项 | 修复方式 |
| --- | --- | --- |
| P0-1 | Prompt Caching 断点不全、流式漏读 `cache_creation_input_tokens` / `prompt_cache_hit_tokens`、低水位折叠 `fs_read` 打穿缓存前缀 | `provider.rs` 补齐 Anthropic 三段 `cache_control` 断点（`system` 末块、`tools` 末项、最后一条 `user` 消息末块）与流式缓存写入 Token 读取；OpenAI 兼容层（非 Ollama）流式请求带 `stream_options.include_usage = true` 并兼容 DeepSeek `prompt_cache_hit_tokens`；`runtime.rs` 低水位（`<55%` 且未压缩）保留历史前缀不折叠，高水位/压缩后才折叠；`TaskProvenance`/`AgentSession`/`eval_harnix.py` 新增并展示缓存命中率 |
| P0-2 | 同轮多个只读工具串行执行；外部快照阻塞异步调度 | `runtime.rs` 新增零 `unsafe` `join_all_boxed` 与 `execute_readonly_agent_tool`，同轮连续纯只读调用并发执行（严格按原序输出、保留取消与同批 `duplicate_readonly` 熔断）；快照 `capture`/`restore` 全部改为 `spawn_blocking` 异步封装 |
| P0-3 | 缺少跨多文件原子批量编辑工具 | 新增 `fs_multi_edit`（最多 20 文件，禁止同批重复路径），先全量内存预检（失败零写盘零快照零补丁），Execute 下干净普通文件仅拍 **1 次外部快照**并原子落盘（失败整批回滚），Advisor 或命中触发器/脏缓冲时整批安全降级待审且不泄露令牌；桌面端 `turn.rs` 同步识别 `fs_multi_edit` 待审批状态与摘要标题 |
| P0-4 | 缺少隔离上下文的只读探索子代理 | 新增 `subagent_explore`（`query`/`scope`/`max_steps 2..=8`），仅开放只读工具子集（物理隔离写工具/`proc_exec`/`mcp__*`/嵌套子代理），内部同样并发只读工具、继承出境与取消信号、上限控制 Token 预算并把用量准确累加到父任务与会话总账，发出 `subagent_started`/`subagent_completed` 事件与审计 |
| P1-1 | 无头或未打开编辑器时 `lsp_symbols(query)` 不可用 | `crates/harnixd/src/lsp/inspect.rs` 新增 `inspect_workspace_symbols`，`DaemonLspBridge::query_symbols` 优先走独立磁盘实例查询，已通过真实 `rust-analyzer` 无头实测 |
| P1-2 | `fs_search` 不能限定子目录或单文件 | `tool_fs_search_advanced_in` 新增可选 `path`，通过 `ensure_inside_workspace` 严格拦截越界与 `.git`，`rg` 与无 `rg` 回退同步支持 |
| P1-3 | `proc_exec` 不能指定相对工作区子目录 `cwd` | `tool_proc_exec_in` 新增可选 `cwd`（严格拦截绝对路径、`..`、`.git` 与符号链接逃逸，沙箱 `workspace_root` 与读写隔离规则不变） |

### 5.3 修复后验证与前后性能对比

- **全仓验证（2026-12-23，macOS x86_64，Rust `1.100.1`）**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 均零警告通过；`cargo test --workspace --all-features -- --nocapture` **32 套、234 通过、0 失败、0 忽略**（含 `round2_parallel_readonly_prefix_cache_multi_edit_subagent_and_scopes` 及真实 `rust-analyzer` 无头 `lsp_symbols(query="helper")`、真实 `gopls`/`tsserver`/`pyright`）；Python 评测单测 **6/6 通过**。
- **6 题离线回放（`script_replay`，不代表真实模型）**：6/6 通过，总耗时 `25,730 ms` → **`23,055 ms`**（`-10.4%`，22 工具 0 失败）。
- **多 crate 真实模型复测（`workspace`，`deepseek/deepseek-reasoner`，`real_model`，单次）**：

| 指标 | 修复前 | 修复后 | 变化 |
| --- | ---: | ---: | ---: |
| 是否通过 | 通过 (`done`) | **通过 (`done`)** | 保持 |
| 总耗时 | `115,257 ms` | **`14,333 ms`** | `-87.6%` |
| 模型步数 | `23` | **`6`** | `-73.9%` |
| 工具调用（失败） | `36 (0)` | **`10 (0)`** | `-72.2%` |
| 输入 Token | `486,126` | **`54,286`** | `-88.8%` |
| 输出 Token | `18,832` | **`2,577`** | `-86.3%` |
| 缓存命中（`cache_read`） | 未采集 | **`42,240` (`77.8%`)** | 已打通 |

轨迹显示模型实际采用了并发只读批量查询（第 1 步并发 3 个 `fs_read`，第 2、3 步并发 `fs_read` + `fs_find`）、第 4 步 **1 次 `fs_multi_edit`** 原子修改 3 个 crate（仅拍 1 次快照 `snap-0001`）、第 5 步沙箱 `cargo test --workspace --offline` 一次通过。说明：上述为单次真实模型样本对比，不同运行会有推理随机性，且与 Codex CLI 底层模型不同，不据此声称已全面超越其他 Agent。

### 5.4 第 2 轮 P2 收口（2026-12-23，`v0.2.2`）

| 编号 | 事项 | 完成内容与边界 |
| --- | --- | --- |
| P2-1 | 原生 Rust HTTP/HTTPS 连接池 | `provider.rs` 用 `reqwest 0.12`（`rustls-tls-webpki-roots` + `http2` + `stream`）全局复用长连接池（`connect_timeout=20s`、`timeout=300s`、`pool_idle_timeout=90s`、`pool_max_idle_per_host=8`），移除按次启动的 `curl` 子进程和临时请求体文件。`native_http_pool_reuses_keepalive_connection_for_bytes_and_sse` 验证整包和 SSE 流式请求复用 1 条 TCP 连接，429 `Retry-After` 与 413 `ContextTooLong` 映射保持一致 |
| P2-2 | 多模态图片输入端到端 | `provider.rs` 补齐 OpenAI（`image_url` data URL）与 Anthropic（`base64` image source）编码及 `supports_vision=false` 降级提示；`runtime.rs` 支持 `image_paths` 与 `@image.png` 引用（单张 ≤4 MiB、最多 4 张、总计 ≤10 MiB、工作区边界与 PNG/JPEG/GIF/WebP 魔数校验），`sessions/*.json` 与 `provenance/*.json` 落盘时剥离 base64（改为 `[附件图片: <mime>]`），`audit.jsonl` 不写图片原文；桌面端 `conversation.rs`/`ui.rs` 增加“添加图片”按钮、预览条与逐项移除 |
| P2-3 | 后台沙箱长运行进程 | 新增 `proc_start` / `proc_poll` / `proc_stop`，复用 `prepare_sandbox_command_policy` 的 OS 沙箱、六层权限与离线构建缓存隔离（最多同时 4 个活跃进程，单进程输出上限 2 MiB，保留最多 16 条已退出记录，`shutdown()` 自动终止全部后台进程）；macOS Seatbelt、Linux `bwrap` 与 Windows AppContainer 均已补齐 `spawn_background` 实现，桌面端 `turn.rs` 同步展示工具卡片标题 |

- **验证结果（2026-12-23，macOS x86_64，Rust `1.100.1`）**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 零警告通过；`cargo test --workspace --all-features -- --nocapture` **32 套、239 通过、0 失败、0 忽略**（新增 5 项 P2 测试全部通过）；Python 评测单测 **6/6 通过**。
- **真实 HTTPS 冒烟（`utf16`，`deepseek/deepseek-reasoner`，`real_model`，原生 `reqwest` + `rustls` 连接池，无 `curl`）**：**1/1 通过**（`done`），耗时 **`20,525 ms`**，5 步，8 工具（1 失败，预期的复现测试），Token **`41,730 / 1,621`**，缓存命中 **`32,384`（`77.6%`）**，人工干预 `0`。
- **仍待补测或暂缓项**：
  - **Linux 虚拟机 `bwrap::spawn_background` 复测**：已同步修改 `linux_bwrap.rs` 并成功拉取 `reqwest` 依赖，但 Lima VM 内 `CARGO_BUILD_JOBS=1` 编译 `harnix-agent` 时超 6 分钟无输出已中止，本轮未完成 VM 复测（先前 `bwrap 0.11.1` 37/37 回归仍为上一轮记录）。
  - **Windows 真机沙箱回归**：2026-12-23 时仅完成 `x86_64-pc-windows-msvc` 交叉编译与 `clippy` 零代码警告检查；**2026-12-25 已在 Windows 11 真机补测通过（见第 11 节）**。
  - **本地模型支持 / Ollama 专项调优**：按用户要求继续向后放，当前不做。

## 6. 第 3 轮日常工作流与扩展能力补齐（2026-12-23）

在 `v0.2.2`（`ea521fe`）之后按顺序完成了 4 个阶段的本地实现、验证与提交（暂未推送远端或打新 tag）：

| 阶段 | 提交 | 主要改动 |
| --- | --- | --- |
| 1 | `b911474` | 运行中插话纠偏（Steering）、队列追问（Follow-up Queue）与 `ask_user` 结构化澄清卡片（`AgentSteerReq`/`AgentQuestionAnswerReq`，无头模式自动回退默认选项） |
| 2 | `cb88612` | 新增 `lsp_rename` 与 `lsp_code_actions` 工具（复用原子批量写入与顾问模式降级，已通过真实 `rust-analyzer` 跨文件重命名 E2E）及桌面端后台进程管理面板（`agent-bg-procs-bar` 与一键停止） |
| 3 | `c9abfb5` | 支持剪贴板截图 `Cmd/Ctrl+V` 粘贴、拖拽传图与 SSH 远端内联图片上传（`AgentSessionTurnReq.inline_images`，单张 ≤4 MiB、最多 4 张、总计 ≤10 MiB、魔数校验，落盘时剥离 base64） |
| 4 | 当前提交 | 新增用户级/项目级 `.harnix/commands/*.md` 自定义斜杠命令（禁止覆盖内置命令、跳过符号链接、`$ARGUMENTS` 替换，通过 `AgentStatusResp.custom_commands` 下发）与默认关闭、沙箱化执行且严格遵守六层权限的 `PostToolUse` 钩子（`.harnix/hooks.json`、`enable_project_hooks` 设置开关） |

- **全仓验证结果（2026-12-23，macOS x86_64，Rust `1.100.1`）**：
  - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check` 均通过。
  - `cargo test --workspace --all-features -- --nocapture`：**32 套、253 通过、0 失败、0 忽略**（含第 4 阶段新增的 4 项测试：`glob_matching_handles_single_and_double_star`、`custom_slash_commands_load_render_and_skip_builtin_collisions`、`post_tool_use_hook_runs_in_sandbox_only_when_enabled_and_blocks_hard_denied`、`custom_slash_commands_suggest_render_and_project_hooks_toggle_works`）。
  - `python3 -B -m unittest discover -s experiments/agent-self-development -v`：**6/6 通过**。
- **诚实说明（仍待补测或暂缓）**：
  - 本机已保存的凭据只有 `deepseek`（纯文本模型，不支持视觉输入），因此**多模态图片/截图粘贴尚未跑过真实视觉模型的在线端到端实测**，目前仅通过协议/魔数/脱敏/模拟接口/桌面端单测验证。
  - **本地模型支持 / Ollama 专项调优**仍按计划暂缓；**Windows 真机沙箱回归**已于 2026-12-25 在 Windows 11 真机补测通过（见第 11 节）。

## 7. 第 4 轮规划模式、思考深度、长期记忆与完整钩子闭环（2026-12-23）

在第 3 轮（`c6801f3`）之后继续按顺序完成 4 个阶段的本地实现、验证与提交（暂未推送远端或打新 tag）：

| 阶段 | 提交 | 主要改动 |
| --- | --- | --- |
| 1 | `47ff89b` | 新增只读规划模式 `ExecutionMode::Plan`（工具白名单 + 运行时硬拦截 + 跳过 MCP）、`/plan` 与 `/mode plan`、3 项模式选择器及计划卡片下方“按方案执行 / 生成待审补丁”一键按钮 |
| 2 | `a60d664` | 新增思考深度控制 `ReasoningEffort`（`auto`/`low`/`medium`/`high`）：Anthropic 映射为 `thinking.budget_tokens` 并自动抬高 `max_tokens`、去掉 `temperature`；OpenAI 兼容层跳过 DeepSeek 与 Ollama 防 400；打通配置、协议、服务端、设置项和 `/effort` |
| 3 | `c9bd812` | 新增跨会话长期记忆（`.harnix/memory.md` 与用户目录 `memory.md`）：`memory_read` / `memory_write` 工具、系统提示词自动注入、符号链接与疑似密钥拦截、`AgentStatusResp.memory_summary`、`/memory` 与记忆弹窗 |
| 4 | 当前提交 | 在 `.harnix/hooks.json` 补齐 `pre_tool_use`（工具前非零拦截）与 `stop`（结束门禁非零最多重试 1 次），与 `post_tool_use` 一样默认关闭、执行前先做只读六层权限预检并在 OS 沙箱内运行 |

- **全仓验证结果（2026-12-23，macOS x86_64，Rust `1.100.1`）**：
  - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check` 均通过。
  - `cargo test --workspace --all-features -- --nocapture`：**32 套、260 通过、0 失败、0 忽略**（新增测试全部通过，含 `plan_mode_exposes_readonly_tools_and_blocks_mutations`、`plan_mode_picker_slash_plan_and_approve_execute_button`、`reasoning_effort_maps_anthropic_thinking_and_openai_safely`、`reasoning_effort_settings_slash_and_turn_forwarding`、`persistent_memory_tools_inject_sanitize_and_block_secrets`、`slash_memory_displays_saved_memory_summary`、`pre_tool_use_blocks_on_nonzero_and_stop_hook_retries_once`）。
  - `python3 -B -m unittest discover -s experiments/agent-self-development -v`：**6/6 通过**。
- **诚实说明（仍待补测或暂缓）**：
  - **`deepseek/deepseek-flash` 真实多模态验收已完成（2026-12-23，`real_model`）**：新增 `model_supports_vision`（保持 `deepseek-chat` 纯文本，`deepseek-flash` 自动开启视觉）与 `harnixd --agent-run --image`，用独立生成的像素字体 PNG（内容 `CODE: 4729`，答案不在源码/提示词/文件名中）实测两项：
    - 纯视觉识别（`Plan` 模式 + `--image clue.png`）：通过，`2,316 ms`，`2,728 / 487` Token，`degradations: []`，准确读出 `4729`、黑字白底。
    - 看图改代码闭环（`Execute` 模式 + `@clue.png`）：通过，`3,783 ms`，5 步 6 工具（0 失败），`25,878 / 532` Token，缓存命中 **`20,352`（`78.6%`）**，`verification_status: verified`，把 `src/lib.rs` 的 `target_code()` 改为 `4729` 并通过 Seatbelt 沙箱 `cargo check --offline`（exit 0）；复核 `sessions/*.json`、`provenance/*.json` 与 `audit.jsonl` 均无 base64 图片残留。
    - 尚未实测 Anthropic/OpenAI/Gemini 真实视觉端点及桌面端真实剪贴板交互回传。
  - Linux `bwrap` 虚拟机复测（`reqwest` + `spawn_background`）待补测；Windows 真机沙箱回归已于 2026-12-25 补测通过（见第 11 节）。
  - 本地模型支持 / Ollama 专项调优继续按计划暂缓。

## 8. 第 5 轮日常高频缺口收口（2026-12-24）

在 `7b11639` 之后按顺序完成了 4 个阶段的本地实现、验证与 `-s` 签名提交（暂未推送远端或打新 tag）：

| 阶段 | 提交 | 主要改动 |
| --- | --- | --- |
| 1 | `ca90995` | 受控联网工具 `web_fetch` / `web_search`：遵守 D60 数据出境门禁、禁用自动重定向并逐跳校验 DNS/IP SSRF 黑名单、限制 1 MiB 流与类型白名单并提取 HTML 正文 |
| 2 | `82821af` | Git 变更摘要、提交草稿与 PR 草案辅助：`git_prepare_commit`、`AgentGitDraftReq/Resp`（tags `102`/`103`）、`/commit`、Git 面板“AI 生成草稿”与 PR 草案卡片，失败时回退本地确定性草案，绝不自动提交/推送 |
| 3 | `c3b86db` | 独立代码审查子代理 `subagent_review`（reviewer 角色路由、纯只读子集）与 Git Worktree 隔离可写子代理 `subagent_worktree`（detached worktree + `Drop` 自动清理，改动经 `tool_propose_patch` 汇入待审补丁且不向模型泄露 HMAC 令牌） |
| 4 | 当前提交 | 编辑器内联 AI 改写（`Cmd/Ctrl+I`）：`AgentInlineEditReq/Resp`（tags `104`/`105`）、`run_inline_edit`（遵守 D60 出境、前后 4 KiB UTF-8 安全上下文、30 秒超时、剥离外层代码围栏、记审计不写盘）、命令 `agent.inline_edit` 与编辑区浮层卡片（diff 预览、应用前核对原文、单次 Undo 还原且不自动写盘） |

- **全仓验证结果（2026-12-24，macOS x86_64，Rust `1.100.1`）**：
  - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check` 均零警告通过。
  - `cargo test --workspace --all-features -- --nocapture`：**32 套、267 通过、0 失败、0 忽略**（含 `web_tools_enforce_egress_ssrf_redirects_and_extract_readable_text`、`git_draft_generation_and_prepare_commit_tool_never_auto_commits`、`git_panel_ai_draft_button_fills_commit_input_without_committing`、`subagent_review_and_worktree_isolate_edits_into_pending_patches`、`inline_edit_rpc_strips_fences_and_returns_diff`、`editor_inline_edit_opens_previews_applies_with_single_undo_and_cancels`）。
  - `python3 -B -m unittest discover -s experiments/agent-self-development -v`：**6/6 通过**。
- **诚实说明（仍待补测或暂缓）**：
  - Anthropic / OpenAI / Gemini 真实视觉端点及桌面端真实剪贴板截图粘贴交互联调尚未实测。
  - Linux `bwrap` 虚拟机复测（`reqwest` + `spawn_background`）待补测；Windows 真机沙箱回归已于 2026-12-25 补测通过（见第 11 节）。
  - 本地模型支持 / Ollama 专项调优继续按计划暂缓。

## 9. 大仓库持久化索引与 MCP 完整协议补全（2026-12-24）

在 `105879c` 之后按两阶段完成本地实现、全量验证与 `-s` 签名提交（暂未推送远端或打新 tag）：

| 阶段 | 提交 | 主要改动 |
| --- | --- | --- |
| A | `2600ffe` | 大仓库持久化增量代码与符号索引（`crates/harnix-agent/src/index.rs`）：离线复用 `tree-sitter-rust`/`tree-sitter-go` + TS/JS/Python 提取，存入 `<state_dir>/code_index.json`，按 `(size_bytes, mtime_ms)` 增量复用与原子写盘；新增只读工具 `code_index_query`（`symbols`/`search`/`repo_map`/`stats`/`refresh`）与 `AgentStatusResp.code_index_summary`（tag `15`） |
| B | 当前提交 | MCP 完整协议能力：升级为 `stdio` 双向 JSON-RPC + `Streamable HTTP/SSE` 双传输，补齐 `resources`/`resources/templates`/`prompts`/`roots/list`/`sampling/createMessage`/`logging`/`list_changed`、`nextCursor` 自动分页（上限 20 页）、指纹纳入 `transport`/`url`/`headers`、HTTP SSRF/D60 出境校验、能力门禁、4 个只读工具（`mcp_list_resources`/`mcp_read_resource`/`mcp_list_prompts`/`mcp_get_prompt`）、daemon RPC（tags `106..=109`）及设置弹窗“本地程序 / 远程地址”表单与资源/模板展示 |

- **全仓验证结果（2026-12-24，macOS x86_64，Rust `1.100.1`）**：
  - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check` 均零警告通过。
  - `cargo test --workspace --all-features -- --nocapture`：**32 套、273 通过、0 失败、0 忽略**（阶段 A 新增 `incremental_multilang_index_persists_reuses_updates_and_ranks`、`code_index_query_runs_in_plan_mode_and_blocks_escape`；阶段 B 新增 `mcp_full_stdio_protocol_resources_prompts_roots_sampling_pagination_and_notifications`、`mcp_streamable_http_and_sse_transport_with_egress_and_fingerprint_lock`、`m4b2_mcp_resources_prompts_and_http_transport_e2e`、`mcp_settings_supports_http_transport_and_displays_resources_and_prompts`）。
  - `python3 -B -m unittest discover -s experiments/agent-self-development -v`：**6/6 通过**。
- **诚实说明（仍待补测或暂缓）**：
  - 大型真实外部仓库（万级文件）索引冷启动/热启动基准耗时尚未实测。
  - 真实公网 HTTPS Streamable HTTP MCP 端点尚未在线联调（目前由本机 loopback HTTP+SSE 服务与 daemon RPC E2E 验证）。
  - Anthropic / OpenAI / Gemini 真实视觉端点、桌面真实剪贴板粘贴联调、Linux VM `bwrap` 复测待补测；Windows 真机沙箱回归已于 2026-12-25 补测通过（见第 11 节）；本地 Ollama 暂缓。

## 10. 第 6 轮交互闭环与多任务并行补齐（2026-12-24）

在 `e5b3adf` 之后按 3 个阶段完成本地实现、全量验证与 `-s` 签名提交（暂未推送远端或打新 tag）：

| 阶段 | 提交 | 主要改动 |
| --- | --- | --- |
| 1 | `419e385` | 输入框 `@mcp:<server>:<uri>` 资源引用与 `/mcp:<server>:<prompt>` 模板快捷调用（服务端自动展开、去重限 4 条/单条 64 KiB、标注外部数据非指令、遵守信任与能力门禁，桌面端自动拉取扩展列表并补全） |
| 2 | `1590e6a` | 对话级一键回退闭环：`AgentSessionBranchResp` 追加 `pre_rewind_snapshot_id`（tag `6`）与 `rewound_prompt`（tag `7`），对话流新增“撤回本轮改动”按钮、脏文件弹窗与“先保存全部文件”，回退后自动重载干净标签页并回填原提问草稿 |
| 3 | 当前提交 | 工作区级多任务并行面板：`AgentRuntime` 追踪 `active_tasks`（RAII 自动清理）并加 `snapshot_io_lock` 防并发快照 `index.lock` 冲突；`AgentStatusResp.active_tasks`（tag `16`）与事件流实时驱动桌面端 `agent-parallel-tasks-bar`（卡片切换、“+ 并行任务”、单任务独立停止） |

- **全仓验证结果（2026-12-24，macOS x86_64，Rust `1.100.1`）**：
  - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check` 均零警告通过。
  - `cargo test --workspace --all-features -- --nocapture`：**32 套、278 通过、0 失败、0 忽略**（新增测试均通过：`mcp_slash_prompt_and_at_resource_mentions_expand_in_turn`、`composer_suggests_and_inserts_mcp_resources_and_prompts`、`turn_quick_rewind_reloads_clean_tab_prefills_prompt_and_guards_dirty_tabs`、`parallel_sessions_track_active_tasks_and_serialize_snapshots`、`workspace_parallel_tasks_bar_switches_starts_new_and_stops_specific_task`）。
  - `python3 -B -m unittest discover -s experiments/agent-self-development -v`：**6/6 通过**。
- **诚实说明（仍待补测或暂缓）**：
  - 万级文件真实大仓库索引耗时、真实公网 HTTP MCP 端点、Anthropic/OpenAI/Gemini 真实视觉端、桌面真机剪贴板粘贴联调、Linux VM `bwrap` 复测待补测；Windows 真机沙箱回归已于 2026-12-25 补测通过（见第 11 节）；本地 Ollama 暂缓。

## 11. Windows 真机沙箱回归补记（2026-12-25）

在 Windows 11 专业版（`10.0.26300`，`x86_64-pc-windows-msvc`，Rust `1.100.1`）真机上补齐并验证了原生 AppContainer 沙箱：

- **默认后端**：`default_sandbox_backend()` 在 Windows 下返回 `WindowsAppContainerBackend`（`windows-appcontainer`），不再落到 `windows-unsupported-tier1`；支持工作区读写、越界路径拒绝、只读 hooks、只读/禁读路径 ACL、离线 Cargo 与 Go 隔离构建（toolchain/MSVC/SDK 环境注入、临时 `CARGO_HOME`/`GOCACHE`）、后台进程、MCP stdio、PostToolUse 钩子、LSP 与六层权限。
- **离线依赖缓存复用**：Windows 上不再直接把宿主 `~/.cargo` 或 `GOPATH/pkg/mod` 整树加入 ACL 授权（避免对几万个文件做递归 ACL 传播）。改为先在 `%LOCALAPPDATA%\Harnix\sandbox-cache\<工作区哈希>` 建立已带继承只读 ACE 的空共享根（只授权当前工作区 AppContainer SID，不同工作区的私有依赖互不可见），再由宿主进程按大小与修改时间增量复制：Cargo 只复制 `registry/index` 与 `registry/cache`（`Cargo.lock` 含 git 依赖时才复制 `git`），临时 `CARGO_HOME` 通过 junction 挂载只读索引与下载缓存、`src` 留可写目录供解压；Go 按工作区 `go.mod`/`go.sum` 选择性复制所需模块与下载元数据（有依赖但缺 `go.sum` 时回退整树复制，纯标准库项目不复制），缓存目录设为 `GOMODCACHE`。缓存目录名使用固定 FNV-1a 工作区路径哈希，`cargo check --offline` 与 `go test ./...` 的真实 AppContainer 端到端用例已跑通。
- **输出解码与工具链权限**：子进程管道先按 UTF-8 解析，失败时按系统 OEM 代码页（中文 Windows 为 GBK）解码；Rust、Go、Git 工具链目录在系统目录、PATH 或 `GOROOT` 受信时只做增量只读共享授权，不再重建受保护 DACL 剥离其他工作区 SID；Rust 命令额外注入 `PATH`/`RUSTC`/`RUSTDOC`、只读共享的 `~/.rustup/settings.toml`、实际工具链 `bin`/`lib` 以及当前 MSVC/SDK 的 include/lib/bin 目录（注入 `PATH`/`LIB`/`INCLUDE` 与 VS/SDK 变量），MSVC 与 Rust 工具链发现结果按进程缓存。
- **沙箱拒绝诊断与授权画像升级**：Windows 真机验证 `m4b2e_sandbox_denial_diagnosis_grant_upgrade_and_budget_e2e`，覆盖真实 `cmd.exe` 写入被 AppContainer 拒绝、FR-F32 诊断、HMAC 审批、`test_scratch` 画像注入与同类命令复用、单任务授权预算上限；诊断同时识别英文与中文 Windows 拒绝文案。
- **测试适配**：跨平台测试里的 shell/mock LSP/MCP/后台进程/重命名等改用 Windows 可用的 PowerShell、`.cmd` 包装与 `taskkill`；工作区相对路径统一 `/`；`go.mod` 版本按宿主 `go version` 选 `1.22` 或 `1.20`。
- **Windows 真实 PTY 修复（2026-12-25）**：
  - 根因一：`portable-pty 0.9.0` 在 Windows 上用 `PSEUDOCONSOLE_INHERIT_CURSOR` 打开 ConPTY，ConPTY 先发 `ESC[6n` 等宿主在输入管回复光标位置，`harnixd` 未应答导致 shell 卡在启动阶段、没有输出。现在 `crates/harnixd/src/pty.rs` 新增仅在 Windows 启用的初始化查询状态机：只截留会话开头这一次 `ESC[6n`，内部回复 `ESC[1;1R`，不转发给客户端；支持分片输入，握手完成或看到普通输出后停止拦截，后续应用自己的 `ESC[6n` 仍原样透传，非 Windows 行为不变。并补充 9 项 pty 单元测试。读线程的输出处理和收尾抽成 `PtyOutputPump` 与 `finish_reader_session`，单测通过故障注入覆盖退出时冲刷未完成前缀、握手应答写失败后记录退出码 1 并广播 `Exited(1)`；读线程退出时会把未凑完整查询的前缀冲刷到正常输出路径；自动应答写失败会终止会话并在 stderr 记错误；握手完成后直接借用原始读缓冲，避免输出热路径额外拷贝；三个集成测试也断言客户端输出与 scrollback 不含初始化查询。
  - 根因二：Windows `canonicalize` 生成的 `\\?\F:\...` 路径传给 `CMD.EXE` 会被当成 UNC 路径而回退到 `C:\Windows`，导致 PTY 里的命令找不到工作区。现在传给 shell 前还原为普通路径（含 `\\?\UNC\` 转 `\\`），会话记录仍保留规范路径用于工作区归属校验。
  - 之前记录的 `CreatePseudoConsole` 返回 `0x80070006` 是当前代理命令行被 Doubao Local 沙箱注入（`aiep_sbox.dll`）拦截所致；在未注入的普通 Windows 进程中 `CreatePseudoConsole` 正常成功，不是 Harnix 或 Windows 的缺陷，也没有绕过该沙箱。
  - 三个 Windows PTY 联动用例已移除 `ignore` 并全部通过：`pty_persists_across_detach_and_filters_osc52`（`m2_services` 12/12）、`dogfood_pty_builds_and_tests_harnix_core`（`m25_dogfood` 3/3）、`stream_priority_prevents_control_head_of_line_blocking`（`m3_services` 5/5；Windows 刷屏命令改用 `cmd.exe` 的 `for /L`，并断言输出中确实出现 `FLOOD_LINE_200`）。
- **验证结果（2026-12-25）**：
  - `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets -- -D warnings` 通过（零警告）。
  - 在未注入 Doubao Local 沙箱的普通 Windows 进程中执行 `cargo test --workspace --all-features -- --test-threads=1`：**396 通过、0 失败、0 忽略**（退出码 0）。其中 `harnix-win-sandbox` 7/7、`harnix-agent` 129/129、`harnix-desktop` 140/140、`harnixd` 单元测试 24/24，`harnixd` 集成测试全部通过（含 `m2_services` 12/12、`m25_dogfood` 3/3、`m3_services` 5/5、`m4a_agent` 5/5、`m4b2_mcp` 2/2、`m4b2b_tools_context` 13/13、`m4b2c_session_ops` 1/1、`m4b2d_role_routing` 2/2、`m4b2e_diff_and_grant_upgrade` 1/1）；`harnix-agent` 的 `windows_env_tests` 10 项覆盖 Cargo/Go 缓存复用、按工作区隔离、Go 模块选择、MSVC/SDK 环境注入与离线构建策略。
- **边界说明**：
  - 去掉 `\\?\` 前缀只解决 `CMD.EXE` 把规范路径当 UNC 路径的问题，不扩大工作区路径长度支持：实测工作目录长度 291 时，普通路径和 `\\?\` 路径在 Windows `CreateProcessW` 启动阶段都返回 267（目录名无效），因此不是本次规范化引入的回归。
  - Windows AppContainer 默认禁止访问 127.0.0.1 环回地址，`windows-appcontainer` 后端不授予 `internetClient` 等通用联网能力（会绕过只读缓存代理白名单），因此 `build_network` 画像对应的本机只读缓存代理在当前 Windows 后端不可达；`cargo test/check/build/clippy` 仍统一走离线复用宿主缓存，`cargo fetch` 等需要代理联网的命令在 Windows 上暂不可用，未伪造联网通过。
