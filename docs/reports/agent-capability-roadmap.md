# Agent 专项开发计划与能力差距清单

更新时间：2026-12-21。基线提交：`0884db9`、`b0d8d76`、`a757129`、`bd9ac4a`、`783af11`（已完成第五批：本机安装 Go 1.27.5 / `gopls` v0.25.0 并跑通真实 Go 闭环、实时步数与上下文窗口水位、`require_verification_before_finish` 设置开关、`fs_write` 与 TS/JS、Python `project_context`）。

本文按真实开发任务效果梳理 Harnix Agent 的现状、差距和改进顺序，目标是在日常开发 Harnix 自身时直接替代或接近主流编程 Agent（Codex CLI、Claude Code、Cursor Agent）的实际体验。没有真实模型实测数据时，绝不宣称已达到其他 Agent 的水平。

## 1. 现有 Agent 能力源码核验

| 能力 | 当前状态 | 核验依据 |
| --- | --- | --- |
| OpenAI 兼容 / Anthropic 原生适配器 | 已落地且实测 | `crates/harnix-agent/src/provider.rs`，双类协议一致性测试通过 |
| 多轮会话与流式输出 | 已落地且实测 | `runtime.rs` `start_session_turn`、`text_delta`/`reasoning_delta` 事件 |
| Advisor / Execute 双模式 | 已落地且实测 | 普通文件直改前拍外部快照；触发器和脏缓冲强制转待审 |
| 文件读取、搜索、目录浏览、编辑、删除 | 已有底座/需补全 | 缺文件通配查找（`fs_find`）、`fs_search` 精简/上下文模式、单文件批量 `edits` |
| Git 状态、差异和历史查询 | 已落地且实测 | `tool_git_status` / `tool_git_diff` / `tool_git_log` 只读执行并清洗危险环境变量 |
| 系统沙箱、命令权限和审批 | 已有底座/需补全 | macOS Seatbelt / Linux `bwrap` 隔离、六层权限、HMAC 审批隔离；但长命令缺超时、真正中断（kill）和实时输出 |
| 修改前快照、补丁审阅和回滚 | 已有底座/需补全 | 外部 `GIT_DIR` 快照可用；`build_simple_unified_diff` 原为单区间，多处修改会大段误标红绿 |
| MCP 工具管理 | 已落地且实测 | `crates/harnix-agent/src/mcp.rs`，来源指纹锁定、显式信任、熔断与沙箱 |
| 项目指令加载 | 已落地且实测 | `instructions.rs` 分层加载 `AGENTS.md` 及额外文件名 |
| 长对话压缩、历史检索和会话分叉 | 已有底座/需补全 | 支持两阶段压缩、索引检索、fork/rewind；缺 `ContextTooLong` 自动紧急压缩重试 |
| 多角色及模型路由 | 已落地且实测 | 四层覆盖链与备用模型自动回退；但 `task_completed` 曾上报 `prepared.model_binding` 而非回退后的真实模型 |
| LSP 诊断、定义、引用、悬停、符号 | 已有底座/需补全 | 磁盘独立检查可用；`lsp_symbols` 不支持单文件大纲（`documentSymbol`） |
| 离线 Cargo 构建与只读依赖缓存 | 已落地且实测 | `sandbox/policy.rs` `isolated_cargo_home`，macOS 实测跑通 `harnix-core` 全量测试 |
| 停止任务跳过未执行工具与恢复 | 已有底座/需补全 | 取消后跳过同批未执行工具；但遗留 `status == "running"` 的中断会话加载时未修正为 `interrupted` |
| 任务规划与循环保护 | 尚未实现 | 缺结构化 `task_plan` 工具/进度条，缺重复失败检测与熔断 |
| 桌面端实时状态展示 | 已有底座/需补全 | 主舞台缺实时 Token `usage` 更新、回退后真实模型展示、计划步骤条与工具实时输出预览 |

## 2. 真实模型验收现状与环境检查

2026-12-21 只读检查本机环境（未打印任何密钥明文，未向外部服务发送任何代码）：

| 检查项 | 结果 | 说明 |
| --- | --- | --- |
| Harnix 用户配置 | 存在 | `~/Library/Application Support/harnix/config.toml` 配置 `deepseek` / `deepseek-chat` / `cloud_direct` |
| Harnix 凭据文件 | 不存在 | 未找到 `credentials.json`，环境变量中也未设置 `DEEPSEEK_API_KEY` / `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` |
| 本机推理服务 | 未运行 | `11434` / `8080` / `1234` / `8000` / `11435` 端口均无监听，未找到 `ollama` / `llama-server` / `.gguf` 模型 |
| Codex CLI 对照工具 | 已安装 | `/usr/local/bin/codex`（`codex-cli 0.178.0`），本机已有登录态配置 `gpt-6.3-astra`；因未获显式外发授权，本次未发起外部请求 |

**结论**：当前本机尚无可用的本地真实模型或已授权的 Harnix 云端凭据，因此本轮 **不能也不声称完成真实模型验收**。本轮已完成的所有联调结果均明确标为 `mock_http` / `script_replay`（验证运行时、沙箱、LSP 和桌面 UI 机制），真实模型三题成绩待用户提供本地模型端点或显式配置密钥并授权外发后执行。

配套评测与汇总脚本已落地在 [eval_harnix.py](../../experiments/agent-self-development/eval_harnix.py)（附单元测试 [test_eval_harnix.py](../../experiments/agent-self-development/test_eval_harnix.py)），严格区分 `real_model`、`mock_http`、`script_replay` 三种模式，未传 `--allow-external` 时拒绝向非本机端点发送对照题代码。

待环境就绪后可用下面命令跑检查和对照（请勿在未授权时加 `--allow-external`）：

```sh
# 1. 检查本机环境变量与配置文件是否存在（不打印密钥）
python3 experiments/agent-self-development/eval_harnix.py --runner check-env

# 2. 跑评测脚本自身单元测试
python3 -B -m unittest discover -s experiments/agent-self-development -v

# 3. 获授权后用 Codex CLI 跑三道公开 harnix-core 独立副本做同题对照
python3 experiments/agent-self-development/eval_harnix.py \
  --runner codex --cases type utf16 crlf --allow-external \
  --out-json /tmp/codex-bench.json
```

## 3. 核心能力差距清单（按开发效率影响排序）

| 优先级 | 编号 | 差距描述 | 影响 |
| --- | --- | --- | --- |
| P0 | GAP-1 | 长命令缺超时、真正中断（kill 子进程）、实时输出推送和回填输出头尾限流 | 一条卡住的测试或编译命令就能挂死整个任务，用户点停止也停不下来，大输出直接撑爆上下文 |
| P0 | GAP-2 | 缺结构化任务计划（`task_plan`）与分阶段进度展示 | 多文件/复杂任务容易中途跑偏，用户也看不清当前做到第几步 |
| P0 | GAP-3 | 缺重复失败检测（循环熔断）与 `ContextTooLong` 自动压缩重试 | 真实模型碰到顽固错误时容易反复用同一失败参数重试耗光步数；超长上下文直接任务失败 |
| P0 | GAP-4 | 项目级代码理解缺 `fs_find`、`lsp_symbols(path)` 单文件大纲、`fs_search` 的 `files_only`/`context_lines` | 大仓库里模型定位文件和大文件结构效率低、Token 浪费严重 |
| P0 | GAP-5 | 多处编辑能力弱：`fs_edit` 不支持单文件批量 `edits`、失败缺候选行上下文、`build_simple_unified_diff` 单 hunk | 修改同一文件多处时反复调用和拍快照，且 diff 视图把未改动的中间行全标成删增 |
| P0 | GAP-6 | 桌面端缺实时 `usage` Token 累加、回退后真实模型显示、计划步骤条、工具实时输出预览和中断会话恢复提示 | 用户无法判断任务卡没卡住、实际用了哪个模型、花了多少 Token、会话是不是上次意外中断的 |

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
- 最新整仓回归（`cargo test --workspace --all-features -- --nocapture`，不设 `HARNIX_RUN_REAL_SSH_AGENT`）：32 个测试套汇总 **220 通过、0 失败、0 忽略**（仅受环境变量门控的真实外网 SSH 压测按预期跳过并已单独实测通过）。详情见 [Agent 自用记录](agent-self-development.md)。

### 后续推进（按用户优先级）

1. **本地模型支持按用户要求向后放，当前不做**；继续优先提升真实开发任务完成效果。
2. 真实 Go/`gopls` 闭环及三类真实压测均已通过，下一步推进 TypeScript/JavaScript 与 Python 代码智能（LSP）实测验收。
3. 根据真实模型失败样本继续优化工具提示词、跨文件自动打开快速修复与多文件任务调度体验。
