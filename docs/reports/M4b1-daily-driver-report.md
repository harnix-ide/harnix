# Harnix M4b-1 日常可用版验收报告

日期：2026-12-16
工作区基线：`main`（在 M4a 验收提交 `ad4f050` 基础上推进）

## 1. 本阶段目标与取舍

按「先出日用版、边用边迭代」的策略，M4b 拆分为两步：

- **M4b-1（本次交付）**：聚焦单机或 SSH 远端日常开发中最常用的功能，打通云端模型开箱即用体验、持久化多轮会话、`Advisor / Execute` 双模式、`fs_list / fs_edit` 精确局部改码、异步非阻塞控制与即时停止。
- **M4b-2（后期按需迭代）**：本机 Ollama 调优、MCP 工具托管（FR-B11~B15）、Web/PWA 手机端审批与只读看屏、自签名/自动更新器，以及 DAP 调试器接入。

## 2. 交付内容

### 2.1 云端优先服务商、密钥与代理兼容（`crates/harnix-agent` + `crates/harnix-workspace`）

- 预设服务商顺序调整为云端/国内常用接口优先：**DeepSeek、Anthropic (Claude)、OpenAI、Qwen、GLM、Kimi、MiniMax、Doubao、Custom（自定义 OpenAI 兼容端点）**，本机 Ollama/vLLM/LM Studio 后置。
- 新增凭据解析链与落盘保存（`resolve_api_key` / `credential_status` / `save_provider_credential`）：优先级为**本次手动输入 > 环境变量（如 `DEEPSEEK_API_KEY`、`ANTHROPIC_API_KEY`、`OPENAI_API_KEY` 等）> 用户目录下 `0600` 权限的 `credentials.json`**；协议回包只返回「是否有密钥与来源」，绝不返回明文。
- 新增 `save_user_agent_config(user_dir, &AgentConfig)`，支持从界面一键把默认服务商、模型名、Base URL 和 D60 出境模式写入用户级 `config.toml`。
- 修复 HTTP 代理连接下 `curl -i` 先输出 `HTTP/1.1 200 Connection established` 再输出真实状态头导致误判的问题，并给 `curl` 加上 `--connect-timeout 20 --max-time 300` 防长期挂死。

### 2.2 异步多轮会话、`Execute` 模式与 `fs_list / fs_edit`（`crates/harnix-agent`）

- **异步多轮会话**：新增 `AgentSession` / `AgentSessionSummary` 与 `<state_dir>/sessions/<session_id>.json` 读写/列表/删除。`start_session_turn` 在 `tokio::spawn` 中运行，**立刻返回 `(session_id, task_id)`**，不再阻塞控制通道；取消任务时通过 `AtomicBool + Notify` 立即唤醒并中止 `curl` 或在途推理。
- **工作模式（`ExecutionMode`）**：
  - `advisor`：所有写入统一进待审补丁队列，人工确认后建外部 `GIT_DIR` 快照并落地；
  - `execute`：普通源码写入前自动拍摄外部 `GIT_DIR` 影子快照并原子落盘，随时可在「审批/快照」抽屉一键回滚；一旦命中高危人类执行触发器（如 `.cargo/config.toml`、`build.rs`、`Cargo.toml`、GitHub Workflow 等）或编辑器里有未保存的脏修改（`dirty_files`），**仍强制退回待审补丁队列**。
- **局部工具增强**：新增 `fs_list`（目录结构浏览）与 `fs_edit`（唯一精确文本片段替换，未匹配或多次匹配均报错拒绝误改）。

### 2.3 协议与 `harnixd` 后端（`crates/harnix-protocol` + `crates/harnixd`）

- `ControlEnvelope` 末尾追加标签 `68..=77`（保持既有 `10..=67` 不变）：
  - `AgentSessionListReq / Resp`
  - `AgentSessionGetReq / Resp`
  - `AgentSessionTurnReq / Resp`
  - `AgentProviderConfigReq / Resp`
  - `AgentSessionDeleteReq / Resp`
- `harnixd` 的 `AgentManager` 按自身 `runtime_dir` 上级目录定位用户配置与凭据文件，既与真实用户环境一致，也保证端到端测试彼此隔离。

### 2.4 桌面日用界面（`crates/harnix-desktop`）

- 左侧栏新增顶部 `[会话] | [文件]` 切换：会话视图支持 `+ 新建会话`、点击历史会话恢复上下文、点击 `×` 删除会话。
- 中间 Agent 时间线：助手回复复用 `harnix_editor::parse_markdown` 渲染标题、列表、表格、引用与代码块；工具调用输出与自动写盘 Diff 以可折叠摘要卡片展示。
- 底部 Composer：支持 `[顾问模式 · 补丁待审]` / `[执行模式 · 快照直写]` 一键切换、云端预设快捷胶囊（`DeepSeek` / `Claude` / `OpenAI` / `Qwen` / `GLM` / `Kimi` / `自定义`）、可折叠 `[配置/密钥]` 面板与 `[保存为默认]` 按钮，任务运行中显示红色 `[停止]` 按钮即时中断。
- 桌面端建立连接后自动向 `harnixd` 拉取当前默认配置与历史会话列表。

## 3. 验证结果（2026-12-16 实跑）

以下三项 CI 命令均在本地环境实际跑通，全部零警告、零失败：

| 检查项 | 命令 | 结果 |
| --- | --- | --- |
| 代码格式检查 | `cargo fmt --all -- --check` | 通过（退出码 0） |
| 静态检查 | `cargo clippy --offline --workspace --all-targets -- -D warnings` | 通过（0 警告） |
| 全量测试套件 | `cargo test --offline --workspace --all-features -- --nocapture` | **83 passed; 0 failed** |

新增与关键回归用例说明：

- `harnix-agent`（11 passed）：包含新增单测 `provider::tests::curl_proxy_connection_established_and_credential_storage`（代理双响应头解析 + 0600 凭据存储 + 环境变量/显式覆盖优先级）与 `runtime::tests::execute_mode_fs_list_fs_edit_and_trigger_downgrade`。
- `harnixd` `m4b1_daily_driver`（2 passed）：
  - `m4b1_gate1_multi_turn_session_and_async_cancel`：验证两轮对话上下文续传、会话列表/详情/删除、以及 Mock 服务挂起 15 秒时控制流不阻塞（`<1s` 响应 `PingReq`）且 `AgentCancelReq` 秒级中止。
  - `m4b1_gate2_execute_mode_and_provider_config_credentials`：验证 `AgentProviderConfigReq` 保存 DeepSeek 与 `0600` 密钥且响应不含明文、`Execute` 模式下 `fs_list` + `fs_edit` 自动快照与回滚、以及 `dirty_files` 与 `.cargo/config.toml` 强制降级入待审队列。
- `harnix-desktop`（12 单元 + 1 远端集成全通过）：扩展了无头渲染测试 `ui::tests::headless_runtime_renders_editor_palette_markdown_and_ime`，覆盖左侧 `[会话]/[文件]` 切换、`Execute` 模式切换、云端预设切换、配置面板、Markdown 回复与折叠工具卡渲染。

## 4. 后续迭代（M4b-2）

日常使用过程中按实际需要再逐项补齐：

1. 本机 Ollama / LM Studio 模型探测与参数调优。
2. MCP 工具宿主接入（FR-B11~B15）与沙箱内工具边界。
3. Web/PWA 移动审批与只读看屏客户端。
4. 客户端带签名自动更新与 DAP 调试器接入。
