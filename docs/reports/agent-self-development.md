# 用 Harnix 的 Agent 开发 Harnix

> 历史记录：以下内容描述当时版本；文中提到的任务步数/Token 上限、预算告警与 `harnix-resume` 入口已按 D70（2026-12-24）取消。

2026-12-21 在 macOS x86_64 上实测，使用 Rust 和 rust-analyzer 1.100.1。对应[发布计划](../requirements/desktop-release.md)第二阶段第 9 项和第 12 项。当前已验证工具能配合完成一次 Rust 修复，真实模型独立完成率和其他 Agent 的同题成绩还没有数据。

## 从源码启动

在仓库根目录运行下面两条命令。若已有旧版服务端在运行，请先保存工作并关闭旧会话，避免桌面端复用旧进程。

```sh
cargo build -p harnix-desktop -p harnixd
./target/debug/harnix --full --server-bin "$PWD/target/debug/harnixd" .
```

## 从报错开始

1. 在完整工作台打开 Harnix，保存要检查的源码。在命令面板搜索“诊断列表”。首次打开项目要等索引结束，再点“刷新诊断”。
2. 在报错旁点“交给 Agent 修复”。文件、行列、报错和复测要求会加到输入框末尾。现有草稿和模式保留。检查内容后再发送。文件未保存、有冲突或正在保存时，先处理文件。
3. 想先看改动就用顾问模式。批准后再发一条消息要求复测。想让 Agent 直接改普通源码并继续复测，可以先选执行模式。看见待审批提示时，补丁还没写入磁盘。
4. 展开工具记录核对命令、退出码和输出。修改 `harnix-core` 时，可以要求运行 `cargo test --offline --locked -p harnix-core --lib`。看最后一次写入之后的结果。测试失败时，把具体报错作为下一步修复依据。
5. 点停止后，已经启动的命令会继续到退出。当前回复中剩下的工具会标为“未执行”。重新打开会话可以查看执行记录。已写入的文件要单独审阅或恢复。

按文件检查使用独立的语言服务，首次查询可能增加内存占用和等待时间。工作区诊断只列出编辑器已经收到的结果。没有诊断记录时仍要运行项目检查。离线构建需要本机已有依赖，具体隔离方式见[实现说明](../design/agent.md#从诊断修复已保存的代码)。

## 这次测了什么

| 操作 | 结果 |
| --- | --- |
| 桌面端打开有类型错误的临时 Rust 项目 | 真正的语言服务报告 `src/main.rs` 第 2 行错误。刷新、生成草稿、拦住未保存和冲突文件均通过。另用模拟诊断检查 390 和 1280 像素窗口、已有草稿和工作区外路径。 |
| 在 `harnix-core` 独立副本里把 `column` 的初始值改成字符串 | 通过本机模拟模型接口回放工具选择。服务端实际读取诊断、查询 `LineMap::line_range` 定义、引用、悬停文档和 `lsp_symbols(path)` 单文件符号大纲（共 9 个工具调用）。沙箱中的 Cargo 复现 `E0308`，退出码 101。执行模式创建快照并精确替换后，源码与原版一致，诊断不再报错，5 项单元测试通过，退出码 0。 |
| 桌面默认包代理开启时离线复测 | 使用完整的工作区清单、锁文件和 `harnix-core` 源码，其他成员只放空的库入口。Agent 在系统沙箱里跑通 6 项测试，含需要 proptest 的属性测试。另外在完整源码副本中用 macOS 沙箱禁止联网和写宿主缓存，独立复测也通过。 |
| 检查待审补丁 | 核对模拟模型接口收到的实际请求，后续消息保留补丁编号，未包含审批令牌。读到旧会话中能识别的完整补丁时会过滤工具返回值。历史文件没有批量改写，已发出的请求无法撤回。 |
| 在一条命令运行时点停止 | 测试用可暂停的沙箱替身控制时序。停止后同一批的下一次编辑未执行，文件保持原样，没有创建快照。重新打开会话仍能查看工具结果。 |

| 第一批自主能力增强（2026-12-21） | 已验证沙箱命令超时终止、取消信号 `kill` 中断、实时输出回调与 24 KiB 头尾截断；`task_plan` 计划持久化与 `plan_updated`；重复失败第 2 次提示、第 3 次 `loop_guard_triggered` 熔断；`ContextTooLong` 紧急压缩自动重试；`fs_find`、`fs_search` 的 `files_only`/`context_lines`、`fs_edit` 批量原子 `edits` 与候选行提示、LCS 多 hunk diff；遗留 `running` 会话修正为 `interrupted`；桌面端 390px/1280px 渲染计划卡片、实时输出、实时 Token 与回退模型。细节见 [Agent 能力差距清单与路线图](agent-capability-roadmap.md)。 |
| 第二批核心能力与无头回放（2026-12-21） | 已验证顾问模式同文件补丁叠放与 `reverted`、`fs_read` 待审预览、按 hunk 勾选并部分应用（保留 CRLF 与无尾换行）、审阅面板一键撤销最近改动；`project_context` 项目结构工具与 `lsp_navigate` 的 `implementation` / `incoming_calls` / `outgoing_calls`（真实 `rust-analyzer` 实测通过）；Token 真实用量校准与过期大体积 `fs_read` 无损折叠；`harnixd --agent-run` 无头入口与 `eval_harnix.py --runner harnix-replay --cases type utf16 crlf` 三题端到端冒烟 **3/3 通过**（9 次工具调用 0 失败，耗时 10170 ms，严格标为 `script_replay`）。 |
| 第三批批量补丁、快速修复与 Go 闭环（2026-12-21） | 已验证跨文件原子批量补丁审批（单次快照与整批回滚）、三方合并冲突刷新与审阅面板冲突总览/全选/折叠；真实 `rust-analyzer` 原生快速修复（服务端 `lsp_real_rust_analyzer_quick_fix` 与桌面端 `rust_quick_fix_live_applies_and_undoes` 均通过且无跳过，单步撤销不自动写盘）；Go 离线沙箱缓存隔离、`project_context` Go 解析与模拟 `gopls` 诊断/快速修复/Agent 修复闭环。 |
| 第四批暂停继续、验证护栏与多文件题（2026-12-21） | 已验证 `pause_after_step` 安全暂停与 `task_paused` 持久化、桌面端“暂停”与“继续未完成任务”草稿（不自动重跑）、重复只读第 3 次 `duplicate_readonly` 拦截、Execute 模式改动追踪与可选自动验证提醒（`--require-verification`）、干净标签自动重载不覆盖脏草稿、消息卡片验证摘要；新增 `multifile` 双文件对照题，`eval_harnix.py --runner harnix-replay --cases type utf16 crlf multifile` 冒烟 **4/4 通过**（14 次工具调用 0 失败，耗时 15456 ms，严格标为 `script_replay`）。 |
| 第五批真实 Go/`gopls` 验收与核心体验补齐（2026-12-21） | 本机已通过官方预编译包安装 `go 1.27.5` 与 `gopls v0.25.0`（软链至 `/usr/local/bin`），真实 `gopls` 三项测试全部通过且零跳过：跨文件导航、原生快速修复（`Organize Imports` 移除未用 `"fmt"` 并诊断归零）、以及 `gopls` 诊断 + `fs_edit` 修复 + macOS Seatbelt 沙箱 `go test ./...` 闭环（退出码 0，`verified`）。同步落地 `step_progress` 实时步数与 `ctx-window-pill` 一键压缩、`require_verification_before_finish` 全链路设置开关、专用 `fs_write` 工具与 TS/JS、Python `project_context`。`harnix-replay` 四题冒烟 **4/4 通过**（14 次工具调用 0 失败，耗时 28134 ms，严格标为 `script_replay`）。 |
| P1 TS/Python 真实 LSP 与跨文件快速修复（2026-12-22） | 本机安装并软链 `typescript@6.0.3`、`typescript-language-server@6.1.0`、`pyright@1.1.414` 到 `/usr/local/bin`；补齐扩展名 `languageId`、`_typescript.applyWorkspaceEdit`、沙箱默认安全命令 `node` 及 `tsserver 6.x` 无版本号诊断安全适配（`didClose` 后消费空诊断清理通知）。`m2_services` 实测 TS（跨文件跳转/引用/悬停/诊断/快速修复 `Remove unused declaration for: 'unusedVal'`）与 Python（跨文件跳转/悬停/类型诊断/归零）均通过；`m4b2b_tools_context` 实测 TS + `node --test` 与 Python + `python3 -m unittest` 在 macOS Seatbelt 下闭环通过。桌面端 `accept_code_action` 支持两阶段安全修改未打开的本地工作区文件（不自动写盘、逐文件单步撤销）。整仓 32 套 **227/227 通过、0 忽略**。 |
| 第 3 轮日常工作流与扩展能力补齐（2026-12-23） | 依次落地 4 个阶段并本地提交（未推送/未打 tag）：(1) `b911474` 运行中插话纠偏、队列追问与 `ask_user` 结构化澄清；(2) `cb88612` `lsp_rename` / `lsp_code_actions` 工具（真实 `rust-analyzer` 跨文件重命名 E2E 通过）与桌面后台进程面板；(3) `c9abfb5` 剪贴板截图 `Cmd/Ctrl+V` 粘贴、拖拽传图与 SSH 远端 `inline_images` 上传（落盘剥离 base64）；(4) `c6801f3` `.harnix/commands/*.md` 自定义斜杠命令与默认关闭、沙箱化且遵守六层权限的 `PostToolUse` 钩子（`.harnix/hooks.json`）。全仓 `fmt`、`clippy -D warnings`、`git diff --check` 通过；`cargo test --workspace --all-features` **32 套、253 通过、0 失败、0 忽略**；Python 评测单测 **6/6 通过**。注：本机凭据仅配置了 `deepseek`（纯文本模型），暂未用真实视觉模型实测图片/截图链路。 |
| 第 4 轮规划模式、思考深度、长期记忆与完整钩子（2026-12-23） | 依次落地 4 个阶段并本地提交（未推送/未打 tag）：(1) `47ff89b` 只读规划模式 `ExecutionMode::Plan`、`/plan` 与一键批准切换执行/补丁；(2) `a60d664` 思考深度控制 `ReasoningEffort`（Anthropic `thinking.budget_tokens`、OpenAI 安全转发并跳过 DeepSeek/Ollama、设置项与 `/effort`）；(3) `c9bd812` 跨会话长期项目与用户记忆（`memory_read`/`memory_write`、系统提示词注入、符号链接与疑似密钥拦截、`/memory` 弹窗）；(4) `597d0e3` 补齐 `PreToolUse`（工具前非零拦截）与 `Stop`（结束门禁最多重试 1 次）沙箱钩子。全仓 `fmt`、`clippy -D warnings`、`git diff --check` 通过；`cargo test --workspace --all-features` **32 套、260 通过、0 失败、0 忽略**；Python 评测单测 **6/6 通过**。 |
| `deepseek-flash` 真实多模态验收（2026-12-23，`real_model`） | 新增 `model_supports_vision`（将 `deepseek-flash` 加入预设并自动开启 `supports_vision`，保持 `deepseek-chat` 纯文本）与 `harnixd --agent-run --image`。使用独立生成的 `800×164` 像素字体图 `clue.png`（`CODE: 4729`，源码与提示词不含答案）实测：(1) `Plan` 模式 + `--image clue.png` 纯识别通过，`2,316 ms`，`2,728 / 487` Token，`degradations: []`，准确读出 `4729` 与黑字白底；(2) `Execute` 模式 + `@clue.png` 看图改代码通过，`3,783 ms`，5 步 6 工具（0 失败），`25,878 / 532` Token，缓存命中 `20,352`（`78.6%`），成功将 `src/lib.rs` 的 `target_code()` 改为 `4729` 并通过 Seatbelt 沙箱 `cargo check --offline`（exit 0）；落盘的会话/溯源/审计文件零 base64 残留。注：Linux 虚拟机复测与 Windows 真机沙箱回归待补，Ollama 暂缓。 |

修复联调用的独立副本没有引入外部测试依赖，因此只有 5 项单元测试。另一次离线复测使用原工作区依赖，才包含第 6 项。按用户最新指示，**本地模型支持向后放、当前不做**。

## 真实云端模型四题验收（2026-12-22，DeepSeek `deepseek-chat`，`real_model`）

用户通过桌面端配置并授权复用已保存的 DeepSeek 凭据（`--use-saved-credentials --allow-external`，未读取或打印任何密钥），在独立 `harnix-core` 副本上完成了两轮真实云端模型验收（与 `script_replay` 严格分开）：

| 轮次 | 通过/总数 | 总耗时(ms) | 工具调用(失败) | Token(入/出) | 人工干预 | 关键改动与现象 |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Round 1 | **3/4** (75.0%) | 72704 | 44 (8) | 179971 / 6156 | 0 | `type`/`utf16`/`multifile` 通过；`crlf` 失败于额外回归测试 `editor_position_regression`；每题多出 1 次非 Git 临时目录调用 `git_status` 报错。 |
| Round 2 | **3/4** (75.0%) | 55593 | 39 (3) | 151005 / 5410 | 0 | 优化非 Git 目录 `git_status` 友好提示、系统提示词边界核对提醒及 `eval_harnix.py` `--save-dir`/`tool_errors_by_name` 后，**运行时/协议/沙箱零故障**（3 次工具错误全是有意复现故障的 `cargo build/test` exit 101，`utf16` 为 0 错误），总耗时下降 23.5%、Token 省 16%。 |

Round 2 单题明细（`real_model`）：

| 题目 | 通过 | 阶段 | 耗时(ms) | 步数 | 工具(失败) | Token(入/出) | 失败原因 |
| --- | --- | --- | ---: | ---: | ---: | ---: | --- |
| `type` | 通过 | `done` | 17358 | 7 | 9 (1, `proc_exec`) | 32174 / 969 | - |
| `utf16` | 通过 | `done` | 11174 | 7 | 8 (0) | 32050 / 1205 | - |
| `crlf` | 未通过 | `test` | 13472 | 9 | 11 (1, `proc_exec`) | 49942 / 1545 | `test_failed`（`editor_position_regression`: `left Some((15, 16)), right Some((15, 17))`） |
| `multifile` | 通过 | `done` | 13589 | 7 | 11 (1, `proc_exec`) | 36839 / 1691 | - |

**`crlf` 失败归因**：核对 Round 2 轨迹（`crlf.provenance.json`）确认，源码注释写明仅在 `\n` 紧跟 `\r` 时剥离 `\r`；同一模型在 `multifile` 题中写对了 `if chunk.ends_with("\r\n") { body.trim_suffix('\r') } else { body }`，但在 `crlf` 题中误改成了无条件的 `body.strip_suffix('\r').unwrap_or(body)`，导致末尾单独 `\r` 被误剥离（原 5 项单测未覆盖末尾单独 `\r`）。这是模型单次推理疏忽，不是 Harnix 工具链或沙箱故障。

## 同题横向对照：Harnix Agent vs Codex CLI（2026-12-22，`real_model`）

两组合在相同四道独立 `harnix-core` 副本上分别执行（**注：两者使用不同底层模型，属于产品+模型组合对照，不代表单变量框架对比**；Codex CLI 的 JSONL `turn.completed` 只记顶层回合数 `1`，故不直接横向比较“步数”）：

| 产品 / 模型组合 | 通过/总数 | 通过率 | 总耗时(ms) | 工具调用(失败) | Token(入/出) | 人工干预 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Harnix Agent（`deepseek/deepseek-chat`，Round 2） | **3/4** | 75.0% | 55593 | 39 (3) | 151005 / 5410 | 0 |
| Harnix Agent（`deepseek/deepseek-reasoner`） | **4/4** | 100.0% | 110330 | 48 (6) | 224327 / 11081 | 0 |
| Codex CLI（`0.178.0`，本机默认模型） | **4/4** | 100.0% | 258060 | 35 (10) | 773527 / 5551 | 0 |

`deepseek/deepseek-reasoner` 单题明细（`real_model`，已补齐 `build_openai_payload` 轮内 `reasoning_content` 回传后实测）：

| 题目 | 通过 | 耗时(ms) | 步数 | 工具(失败) | Token(入/出) |
| --- | --- | ---: | ---: | ---: | ---: |
| `type` | 通过 | 20896 | 6 | 9 (1, `proc_exec`) | 34106 / 1454 |
| `utf16` | 通过 | 24579 | 7 | 10 (1, `proc_exec`) | 39441 / 2506 |
| `crlf` | 通过 | 15179 | 6 | 8 (1, `proc_exec`) | 31978 / 2174 |
| `multifile` | 通过 | 49676 | 15 | 21 (3, `proc_exec`) | 118802 / 4947 |

Codex CLI 单题明细（`real_model`）：

| 题目 | 通过 | 耗时(ms) | 工具(失败) | Token(入/出) |
| --- | --- | ---: | ---: | ---: |
| `type` | 通过 | 61636 | 8 (2) | 170154 / 1066 |
| `utf16` | 通过 | 53600 | 6 (2) | 156499 / 1148 |
| `crlf` | 通过 | 73044 | 10 (3) | 199254 / 1783 |
| `multifile` | 通过 | 69780 | 11 (3) | 247620 / 1554 |

- **结论**：补齐轮内 `reasoning_content` 回传后，Harnix + `deepseek-reasoner` 在四道独立 `harnix-core` 小题上实现 **4/4（100.0%）** 通过（`multifile` 中实际触发一次重复失败循环保护并自愈完成，全程零 HTTP 400 或沙箱故障），总耗时 110.3s（约 Codex CLI 的 43%）。但与 Codex CLI 底层模型不同，不据此夸大已超越其他编程 Agent。

## 进阶真实压测：跨文件需求、长会话中断恢复与 SSH 远端任务（2026-12-22，`deepseek/deepseek-reasoner`）

在 `bench.py` / `eval_harnix.py` 新增第 5 题 `feature`（跨文件新增 `src/range.rs` 的 `TextRange` 并扩展 `LineMap::byte_range_of` / `slice_range`）、跨进程续跑模式 `harnix-resume`（基于 `harnixd --agent-run --session-id`），以及 `m3_remote.rs` 中的 SSH 远端 Agent 断线重连续跑测试和受环境变量门控（`HARNIX_RUN_REAL_SSH_AGENT=1`）的真实 SSH 压测：

| 压测场景 | 结果 | 耗时(ms) | 步数 | 工具调用(失败) | Token(入/出) | 说明 |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| 较大跨文件需求（`feature`） | **通过** (`done`) | 16396 | 6 | 7 (0) | 43065 / 2981 | 一次通过隐藏回归测试 `feature_text_range_regression`（注：初跑因题目未说明禁改 `src/lib.rs` 现有 `mod tests`，模型主动加单测触发 `scope_violation`；明确新测试写进 `src/range.rs` 后重跑一次通过，且初跑亦主动跑通 `cargo test`/`clippy`/`doc`）。 |
| 跨进程长会话中断恢复（`harnix-resume` on `feature`） | **通过** (`done`) | 52435 | 21 (3+18) | 23 (1) | 209196 / 9443 | Turn 1 在 `max_steps=3` 触发 `max_steps_reached` 落盘 `sess-1797947444673`；Turn 2 启动全新 `harnixd` 进程续接同一会话完成实现并 `verified`（唯一 1 次失败为模型自测发现自己新写单测有错并自行修复）。 |
| 真实 SSH 单隧道断线重连（模拟 SSE） | **通过** | 9530 | - | - | - | `SSH_AGENT_RECONNECT_MS=177.26 reused=true`，断开 SSH 隧道后复用远端 `harnixd` 并续接同一会话完成修复与 `cargo test --offline`。 |
| 真实 DeepSeek 经真实 SSH 单隧道操作远端工作区 | **通过** | 11722 | - | 6 (0) | 16429 / 892 | 建连 `195.88 ms`，真实 `deepseek-reasoner` 经本机真实 `sshd` 隧道修复远端 `utf16` 缺陷并跑通远端 `cargo test --offline`（默认 `cargo test` 跳过不外发）。 |
| 多 crate 工作区重构（`workspace` 回放，`script_replay`） | **通过** (`done`) | 8912 | 6 | 5 (0) | 0 / 0 | 3-crate 离线工作区（`ws-core`/`ws-edit`/`ws-lsp`）固定脚本回放冒烟，不代表真实模型。 |
| 多 crate 工作区重构（`workspace`，`real_model`） | **通过** (`done`) | 115257 | 23 | 36 (0) | 486126 / 18832 | 真实 `deepseek-reasoner` 0 人工干预、0 工具错误一次通过隐藏跨包回归测试。 |
| 32 步单轮长对话自动压缩（`long_session_over_30_steps`） | **通过** | 3420 | 32 | - | - | 实测挖出单轮无法触发自动压缩的盲区，修复 `find_safe_mid_turn_tail_start` 后在单轮内触发阶段二摘要压缩并注入后续请求。 |
| 第 2 轮对照：Codex CLI `feature`（`real_model`，`0.178.0`） | **通过** (`done`) | 101493 | - | 17 (2) | 265301 / 3371 | 底层模型不同，仅作产品组合对照。 |
| 第 2 轮对照：Codex CLI `workspace`（`real_model`，`0.178.0`） | **通过** (`done`) | 112850 | - | 17 (3) | 312893 / 3422 | 3-crate 离线工作区，0 人工干预。 |
| 第 2 轮修复后：`workspace`（`deepseek-reasoner`，`real_model`） | **通过** (`done`) | 14333 | 6 | 10 (0) | 54286 / 2577 | 并发只读 + 1 次 `fs_multi_edit`（1 快照）+ `cache_read=42240 (77.8%)`；较修复前 `115257 ms / 23 步 / 36 工具 / 486126 入 Token` 大幅下降（单次样本，含模型推理随机性）。 |
| `v0.2.2` P2 收口冒烟：`utf16`（`deepseek-reasoner`，`real_model`） | **通过** (`done`) | 20525 | 5 | 8 (1) | 41730 / 1621 | 切换为原生 `reqwest` + `rustls` 连接池（无 `curl` 子进程）后实跑通过，缓存命中 `32384 (77.6%)`，0 人工干预；全仓 32 套 **239/239 通过**，Python **6/6 通过**。Linux VM `bwrap` 复测因编译超时中止未完成，Windows 真机与本地模型继续暂缓。 |
| 第 5 轮日常缺口收口（受控联网、Git 草案、双子代理、内联 AI 改写） | - | - | - | - | - | 4 阶段全部落地（`ca90995`、`82821af`、`c3b86db` 与 `105879c`）；全仓 32 套 **267/267 通过**、Python **6/6 通过**、`fmt`/`clippy -D warnings` 零警告。Anthropic/OpenAI/Gemini 真实视觉端、桌面真实剪贴板粘贴联调、Linux VM 复测与 Windows 真机沙箱回归仍待补测，本地 Ollama 暂缓。 |
| 持久化代码/符号索引 + MCP 完整协议补全 | - | - | - | - | - | 两阶段落地（`2600ffe` 与 `e5b3adf`）：离线 Tree-sitter 增量索引 + `code_index_query`，以及 `stdio` 双向/`Streamable HTTP/SSE`/Resources/Prompts/Roots/Sampling/分页/通知；全仓 32 套 **273/273 通过**、Python **6/6 通过**、`fmt`/`clippy -D warnings` 零警告。万级文件真实大仓库耗时与真实公网 HTTP MCP 端点尚待实测。 |
| 第 6 轮交互闭环与多任务并行（`@mcp:`/`/mcp:`、一键回退、并行任务面板） | - | - | - | - | - | 3 阶段落地（`419e385`、`1590e6a` 与工作区并行任务面板提交）；全仓 32 套 **278/278 通过**、Python **6/6 通过**、`fmt`/`clippy -D warnings` 零警告。并发多任务同时写入同一文件仍依赖现有快照与脏缓冲保护，建议搭配不同分支或 Worktree 子代理使用。 |

同时修复了并发运行 `m3_remote` 测试时 `tests/support/ssh.rs` 中 `unique_test_dir` 临时目录名偶发碰撞的问题（加入 `AtomicUsize` 递增序号）。第 2 轮全部差距项与验证数据见 [Agent 能力差距清单第 5 节](agent-capability-roadmap.md#5-第-2-轮能力差距与性能实测及修复2026-12-23)。

## 复测

```sh
cargo test -p harnix-desktop --lib diagnostic -- --nocapture
cargo test -p harnixd --test m4b2b_tools_context -- --nocapture
cargo test -p harnix-agent --lib agent_runs_harnix_core_offline -- --nocapture
cargo test -p harnixd --test m4b1_daily_driver -- --nocapture
cargo build -p harnixd --bin harnixd
python3 -B -m unittest discover -s experiments/agent-self-development -v
python3 experiments/agent-self-development/eval_harnix.py --runner harnix-replay --cases type utf16 crlf multifile feature workspace
python3 experiments/agent-self-development/eval_harnix.py --runner check-env
```

`eval_harnix.py` 明确区分 `real_model`、`mock_http`、`script_replay` 三种模式，默认拒绝向非本机端点外发对照题代码（须显式传 `--allow-external`）。

缺少 rust-analyzer 或系统沙箱时，相关测试会打印跳过原因。验收时要同时检查测试输出。整仓结果见 [v0.4.0 记录](desktop-v0.4.0.md#整仓验证)。

## 和其他 Agent 做同题对照

[对照脚本](../../experiments/agent-self-development/bench.py)用本仓库的 `harnix-core` 生成独立项目。四题分别是编译错误 `type`、表情后的光标位置 `utf16`、Windows 换行 `crlf` 和双文件关联修复 `multifile`。每次准备一份新目录，只把该目录和脚本输出的任务说明交给被测 Agent。

```sh
trial=$(mktemp -d)
python3 experiments/agent-self-development/bench.py prepare utf16 "$trial/project"
```

任务结束后先审阅改动，核实只有允许的实现代码发生了变化。检查命令会在本机编译、运行候选源码。请在隔离的测试环境中检查未经信任的提交。

```sh
python3 experiments/agent-self-development/bench.py check utf16 "$trial/project"
```

脚本检查清单和原测试，另建目录编译，用原有 5 项单元测试和 1 项混合文本回归测试判分。已验证三份故障源码均失败，恢复原版后三份都通过。这个结果只说明题目和检查程序可用。

建议第一轮选择 Codex CLI、Claude Code 等作对照。固定提交、工具版本、操作系统、依赖缓存、网络权限、任务说明和时间预算。能共用模型时固定模型版本与推理参数，不能共用时单独报告产品组合。每题每个组合至少独立跑 3 次，换新会话和新副本，保留失败和超时记录。

- 记录每次首次提交是否通过、人工纠正次数、耗时、工具调用次数和模型用量。按要求进行的审批单独记录。
- 用测试结果和改动范围判定完成。未执行测试却报告通过、未经允许写文件、覆盖草稿或泄露审批令牌，都要记录并优先修复。
- 先比较相同条件下无人纠正的通过率，再比较人工介入和耗时。三道小题只覆盖单文件修复。还要补跨文件需求、长会话中断恢复和 SSH 远端任务，再评估日常开发水平。
