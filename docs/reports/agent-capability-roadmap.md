# Agent 专项开发计划与能力差距清单

更新时间：2026-12-21。基线提交：`0884db9`、`b0d8d76`（本批补齐第二批 Agent 实质性能力并完成实测）。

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

### 后续推进（按用户优先级）

1. **本地模型支持按用户要求向后放，当前不做**；优先推进不依赖本机推理服务的实质性 Agent 能力与云端真实模型验收。
2. 在用户配置云端密钥并显式授权 `--allow-external` 后，用 `eval_harnix.py --runner harnix` 跑完 `type`、`utf16`、`crlf` 并补跨文件重构、长会话中断恢复和 SSH 远端任务三类新题。
3. 根据真实模型失败样本继续优化工具提示词、跨文件批量补丁预览和多文件冲突恢复。
4. 在桌面端完成 Go 诊断与 Agent 修复、Rust/Go 原生快速修复以及 TS/JS/Python 代码智能验收。
