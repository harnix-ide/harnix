# Agent 运行时与沙箱（技术）

这里装机制：各模型厂商的返回格式差在哪、怎么统一；命令权限六层模型十二点具体怎么裁决；沙箱三平台选型和读拒绝清单；构建网络怎么走本地代理、缓存重定向、凭据代理；审批令牌怎么绑动作；快照存沙箱外；MCP 进程怎么托管和监管。先说清两个词：沙箱是把命令关在限定范围里跑的隔离层；supervisor 是多个 Agent 共用的那个调度裁决者（V1 单 Agent，V2 再启用）。

## Provider 返回格式的差异处理（原 F.1 后半）

### 统一语义层的必备差异点（不可回避）

- **推理内容**：部分厂商返回 reasoning / thinking 字段，部分不返回 → 需保留原始块而非丢弃。
- **工具调用**：并行调用、部分失败、工具结果回填格式各家不同 → 统一为有序 tool_call / tool_result 序列。
- **流式**：SSE 事件名与增量块结构不同 → 统一为 stream_delta 事件族。
- **多模态**：图片 / 音视频的 part 类型与大小限制不同 → 统一 part 抽象 + provider 级约束校验。
- **用量与计费**：字段名与含义不同 → 统一 usage 结构，保留原始字段供对账。

### 预置 provider 清单（OQ-6）

| 类别 | provider | 接入方式 |
| --- | --- | --- |
| 国内一等公民 | DeepSeek、Qwen（通义）、GLM（智谱）、Kimi（月之暗面）、MiniMax、豆包 | V1 全部走 OpenAI 兼容层预置配置；原生适配入 V2 逐家评估 |
| 国际 | OpenAI、Anthropic | OpenAI 走兼容层、Anthropic 原生适配（V1）；Gemini 原生入 V2 |
| 本地 | Ollama、vLLM、LM Studio 等 OpenAI 兼容端点 | OpenAI 兼容层；配合 D14 的客户端代理回退 |

"预置"指开箱即用：凭据在首次使用时按需录入系统 keyring，而非打包时内置。出端范围按工作区数据模式（D60），默认模式一不出客户环境；遥测数据仅留在本地。预置清单分两档表述：已通过 nightly 真实端点回归的标“已验证”，其余标“兼容层预期可用”，不得以跑通套件冒充已验证（见 F.2 同步，v0.23 补）。

### Provider 运行时韧性（v0.19 新增）

错误按三分类处理——可重试（网络抖动、5xx）、限流（429，遵 Retry-After）、不可重试（4xx 语义错误）；可重试用指数退避+抖动并设总超时；结构化输出为协商能力位（不支持时显式降级纯文本并在 UI 提示，承接 FR-F3）；prompt caching 为能力位，缓存命中/失效语义按 provider 标注，不假设全厂商一致；并发上限按配置节流（不设任务级 Token 或调用次数熔断，D70）；用量对账以统一 usage 加原始字段（上文差异点）比对 provider 账单，差异超阈值告警。真实模型回归与录制 fixture 分开：fixture 进 PR 门禁，真实回归 nightly 手动触发、不进 PR 必需检查。

### 多供应商连接、模型目录与自动选型（v0.33 修订）

- 用户级配置保存 `agent.provider_connections`（连接列表）与递增编号 `provider_connection_seq`。每条连接包含 `id`、`kind`、`display_name`、可选 `base_url`、`credential_base_url`；同一种 `kind` 允许存在多条连接。项目和工区配置里的连接列表、默认模型、接口地址等用户级字段在加载时删除并给出诊断，不能被仓库覆盖。
- 凭据仍保存在用户目录 `credentials.json`（`0600`）。连接密钥优先读取与当前有效接口地址匹配的已保存密钥，其次才是预置内置地址对应的环境变量；自定义连接非本机地址必须有密钥，本机回环地址可不填密钥。`credential_base_url` 用来把密钥绑定到保存时的地址，地址变化后旧密钥不再自动复用。
- 旧配置（`default_provider`/`default_model`/`base_url` 与 `provider_base_urls`）在首次解析时迁移为连接列表，只保留可用的旧模型绑定，不改写磁盘上的旧字段，直到用户保存连接；`provider_connections = []` 表示用户主动删光连接，不再触发迁移。凭据文件损坏时阻止保存类操作并明确报错，但仍允许删除连接或清除密钥。
- `harnixd` 按连接解析模型目录：并发请求 OpenAI 兼容 `GET /models` 和 Anthropic `GET /v1/models`（走 D60 出境检查，8 秒超时，过滤非对话模型，失败回退该连接的预设模型），缓存指纹包含连接与凭据状态，在连接保存/删除/清密钥/手动刷新时失效。自动选型通过 `select_auto_model` 按任务特征在两个适配器模型中选择：带图片优先视觉模型，规划/审查/诊断优先推理模型，内联改写优先低延迟代码模型；跨连接备用链也从已配置连接中产生。
- 协议升为 v2：控制消息新增连接列表、连接保存/删除/清除密钥字段、配置提示与配置错误；连接测试请求支持按已保存连接（`saved_connection_id`）或按未保存草稿（`provider_kind` + 地址 + 可选新密钥）两种方式，已保存模式不接收草稿字段，草稿模式不读取已保存密钥。
- 运行时只认连接列表：会话保存 `selected_provider`、`selected_model`、`reasoning_effort` 三个字段。浏览器/桌面显式传非空供应商和模型表示当前会话手动选择；两者都为空表示自动选型，只传一个直接拒绝并提示“模型选择不完整”。手动选择按会话记住，优先于项目覆盖与角色绑定；自动模式依次检查项目覆盖、角色绑定，最后自动选型。旧会话缺少这三个字段时回退自动，但旧的 `provider`/`model` 字段仍在且有效时作为手动选择迁移。请求里的旧地址/密钥覆盖字段不再作为配置源，实际调用一律使用所选连接的有效地址与密钥。
- 推理等级随会话选择保存并只对当前会话发送；未选（`auto`）时不发送。OpenAI 兼容层只对支持该字段的模型发送并跳过明确不支持的厂商；Anthropic 映射为 `thinking.budget_tokens`（2048/6144/12288）并相应提高 `max_tokens`、省略 `temperature`。
- 评审子代理只在 reviewer 自己没有角色绑定、且没有项目模型覆盖时继承父任务的手动连接与模型；父任务处于自动模式或 reviewer 有自己的绑定时，reviewer 按自己的规则选型。

## 命令权限模型十二点（原 F.2）

（原标题：命令权限模型，v0.19 修订，替代 v0.2 黑名单制）

D16 修订为六层模型「默认沙箱+显式授予+不可逆硬阻断+分级审批+黑名单兜底+快照审计」，设计点如下（原「黑名单制」作为主模型的表述废止）：

1. **默认沙箱（v0.37 修正三平台实现并拍板复用 Codex）**：Agent 命令默认在工作区沙箱内执行——文件写限工作区与隔离临时目录，默认无直接出网（provider 走独立通道），子进程数与资源有上限；进程树的全部后代继承同一策略。**必须纠正的事实**：Linux Landlock 是纯白名单模型，不支持“允许父目录、排除子路径”的 deny 规则（无法靠单用 Landlock 在放行 `$HOME` 或工作区时排除 `~/.ssh` 或 `.git/hooks`）。因此底层沙箱**按模块源码摘录复用 `openai/codex`（`codex-rs`，Apache-2.0，见 [3.10](reuse-research.md)）**，全部收敛在 Harnix 自有 `SandboxBackend` 适配层之后：
   - **Linux**：摘录 `codex-linux-sandbox`（基于 `bwrap` 的 User + Mount + Network Namespace + `seccomp` + Landlock 补充）——只读挂载系统目录、可写挂载工作区、用空 `tmpfs` 覆盖 `~/.ssh` / `~/.aws` / `.harnix/credentials*` / `.harnix/secrets/` 等读拒绝路径实现真 `denyRead`、用只读 bind-mount 单独锁死 `.git/hooks` 与 `.git/config`、`--unshare-net` 彻底断直连出网并导流进本地代理；无 userns 权限的精简容器环境下才降级到 Landlock，并明确告知“无真子路径拒绝”的边界。
   - **macOS**：复用 `codex-rs` 打磨过的 Seatbelt `.sbpl` 模板（无官方支持承诺），并保留 `microsandbox` 等 Virtualization 备选。
   - **Windows**：强隔离优先推荐运行在 **WSL2 内的 `harnixd`**（直接复用 Linux 沙箱）；原生 Windows 摘录复用 `windows-sandbox-rs`（受限令牌、自定义 SID/ACL、WFP 与执行容器原语），大幅降低手写成本与工具链兼容风险。
   - **通用防线**：全部平台清洗子进程环境变量（provider 密钥、云凭据不继承）；沙箱建立失败走两档降级——第一档（默认）拒绝执行 proc.exec；第二档仅当服务端确认处于容器/VM 外层隔离时，经显式风险接受（逐次确认、入审计、默认关闭）才放行，不得与 fail-closed 混称。 |
2. **显式授予**：proc.exec 按命令类授予（可执行名+子命令语义+危险参数类，由策略表维护，如构建/测试命令类、Git 只读命令类），带工作区作用域、可撤销、可设过期。原 FR-F16 逐模式确认废止，改为类级申请，避免参数级白名单膨胀。
3. **不可逆硬阻断**：rm -rf 系统路径、写系统目录、mkfs/dd 写块设备、sudo/su 提权、修改凭据存储与 SSH authorized_keys、受保护分支 force push、丢弃未提交改动的 reset --hard、向外外发代码或密钥——默认拒绝，审批通道亦不放行，须由用户在终端手动执行。
4. **可逆动作分级审批**：保留 D22 中「影响仓库历史、越界写工作区外、工作区内不可逆（如批量删除工作区文件）」三类触发审批；审批与授予可叠加。
5. **黑名单兜底**：原五族黑名单（磁盘破坏、系统级操作、提权与账号、供应链与外发、不可逆仓库操作）保留为附加防线，命中即拒并审计；其 fail-open 缺口由沙箱限界与快照承接，不再作主模型。解释器类命令（python -c、find -delete、git filter-branch、curl 下载后执行、base64 管道、shell 别名/函数、env 注入）按命令类归入 proc.exec 受沙箱约束，漏判后果限于工作区且可回滚。
6. **快照兜底与人机并发检查**：每次 Agent 来源写入前在**沙箱外**自动做增量快照（覆盖 `proc.exec`、`fs.write` 类工具），存入沙箱可写根之外的 `harnixd` 数据目录，失败阻断写入；若用户当前在编辑器对该文件有未保存改动（dirty），Agent 写入先进暂存/diff 预览队列由人确认，不硬覆盖正在打字的缓冲区（FR-A12）；机制二选一（git 影子提交或内容寻址存储）在 M-1b 第 5 轨定案并给出 P95 耗时预算；`target/`、`node_modules` 等构建产物默认排除并明示不可回滚；快照与审计同策略加密。
7. **ui.act 联动**：脚本化输入事件带来源标记，不得用于审批与授权确认（须真实输入事件）；ui.act 与 proc.exec/fs.write 组合使用触发额外审批（见 NFR-S）。
8. **执行面枚举（v0.23，D65）**：Agent 可触发的执行面逐面定性，不止 proc.exec——Agent 驱动的终端 PTY 工具进同一沙箱（人的手打终端除外）；MCP server 子进程按 FR-F31 在沙箱配置下由 harnixd 拉起；V2 接入 L3 插件时受 NFR-S 默认无写/无网/无子进程约束；语言服务器在工作区信任建立前不由项目配置拉起（对标 Zed trusted worktree），rust-analyzer 的 build script 与过程宏、gopls 的包加载在执行模式下的处置（同沙箱/禁用/限定模式）由 M-1b 第 5 轨逐面定案，未定案前不得默认放行。工作区信任继承：信任按工作区根授予并记忆；Agent 在根内新建子目录（含 git clone）继承根信任，但继承档只允许读 + 沙箱内构建，项目配置的 LSP/MCP 拉起仍须按目录人工确认一次（确认后记忆）——兼避任务卡死与「clone 自我授信」。
9. **裁决优先级（v0.23）**：不可逆硬阻断 > deny 规则 > ask（审批/授予申请）> allow/已有授予 > 沙箱内默认放行；授予不得豁免硬阻断，allow 不得覆盖 deny（对标 Claude Code deny→ask→allow 固定序；OpenCode 最后匹配优先不采纳，因其可被后置宽松规则意外覆盖 deny）。
10. **构建通路与代理层 HTTP 缓存（v0.37 简化重构并复用 Codex 代理，D66）**：build/test/install 命令类在授予后仅经基于 **`codex-network-proxy`（Apache-2.0）** 摘录改造的本地**只读 HTTP 缓存代理**访问**纯包下载域名白名单**（如 `static.crates.io`、`index.crates.io`、`registry.npmjs.org`、`pypi.org`、`proxy.golang.org`）；**禁止把可写入外发的通用代码托管域名（如 `github.com`）整体放进出网白名单**，git 依赖由 `harnixd` 代理在沙箱外只读代拉归档。取消共享宿主可写 `$CARGO_HOME` 的方案，沙箱内工具使用每次隔离的临时缓存目录，包归档缓存在 `harnixd` 代理层按校验和复用，彻底消除 `$CARGO_HOME/config.toml` 被篡改导致宿主提权执行的投毒面；ssh-agent 套接字与 git 凭据操作仅在审批令牌校验后由 `harnixd` 凭据代理代为执行或按次挂载，私钥与令牌永不进沙箱。
11. **授予流程（v0.24）**：预置授予模板（只读探索、构建联网、测试临时目录、凭据操作四画像）一次批准覆盖一类；单任务授予申请设预算上限（默认值入配置，超限即停下问人，不许 Agent 无限重试或把 EPERM 抛给用户）；拒绝必须翻译为可读原因 + 所需画像名（如「需访问 static.crates.io 下载依赖，建议批准构建联网画像」）。
12. **人执行触发器（v0.24）**：执行面还包括「Agent 写入、人（或其 shell/构建工具）执行」一类——任何被构建系统/VCS/运行时读取的文件都是触发器（`.git/hooks/`、`.git/config` 执行类键如 core.fsmonitor/core.sshCommand、`core.hooksPath` 指向目录、`.gitattributes` filter/textconv 驱动、`.cargo/config.toml` 的 rustc-wrapper/runner、package.json scripts、Makefile、`.envrc`、`.github/workflows/` 等）。缓解三层：Agent 对 .git/hooks 与 .git/config 执行类键只读、harnixd 代跑 git 时显式覆盖危险配置键；diff 审查把触发器文件单独分组默认展开并警告；NFR-S 明文「沙箱不覆盖人执行路径」为接受的残余风险（沙箱 OS 强制对信任边界内的人无效，枚举清单不冒充全覆盖）。

[工作台的审批条和 Diff 面板](ui-architecture.md#patch-review)共用当前会话勾选的文件。批准或拒绝只作用于勾选的待审文件。原型用 `pre-push` 展示风险提示，真实工作区仍按第 12 条限制 Agent 写入。

## 调试事件流与受控求值（原 4.5 约束）

**约束**

- 调试事件流需可被 agent 订阅（而非轮询）。
- 受控求值白名单只允许只读目标：局部变量读取、属性访问、无副作用纯表达式；禁止任意表达式执行、内存写入与调用项目测试函数（测试执行走 proc.exec 沙箱通道，断网策略内）。
### 受控求值不受命令权限修订影响

受控求值不受本修订影响：D15 的调试求值白名单是 DAP 层面的能力边界，与命令执行无关，仍然保留。
## 项目级上下文与外部工具（原 F.5）

### 项目级 AI 指令文件（D31）

- **约定**：仓库根或任意子目录可放置 AGENTS.md（文件名可配置），内容为 Markdown，自然语言描述项目约定、架构、构建命令与代码风格。
- **文件名兼容（D45 / FR-F30）**：主文件名为 AGENTS.md；用户可在配置中声明额外文件名列表（如 CLAUDE.md、.cursorrules），命中时一并读取。多文件按固定优先级合并（AGENTS.md 优先），优先级可配。
- **注入**：按当前文件路径由近及远叠加进 system prompt，层级越近权重越高；用户可在配置中覆盖或整体关闭。
- **.harnix/ 目录**：项目内可放角色定义（.harnix/agents/*.md）、自定义斜杠命令（.harnix/commands/*.md）、长期项目记忆（.harnix/memory.md）、自动检查钩子（.harnix/hooks.json）、局部 MCP 配置（.harnix/mcp.json）、项目级设置（.harnix/settings.json）。
- **自定义斜杠命令（`.harnix/commands/*.md`）**：同时扫描用户配置目录 `commands/*.md` 与项目 `.harnix/commands/*.md`（同名时项目覆盖用户）。命令名限定 `^[a-z0-9][a-z0-9_-]{0,31}$`，禁止覆盖内置命令（`clear`/`new`/`compact`/`mode`/`plan`/`effort`/`memory`/`role`/`diff`/`undo`/`mcp`/`help`），跳过符号链接、非普通文件和超过 32 KiB 的文件，最多加载 32 条。可选 YAML frontmatter `description:` 作为提示说明，正文支持 `$ARGUMENTS` 参数替换（未写占位符时将参数追加到末尾）。桌面端通过 `AgentStatusResp.custom_commands` 拉取并在输入框补全，不让桌面外壳直接依赖 `harnix-agent`。
- **只读规划模式（Plan Mode）与思考深度控制**：`ExecutionMode` 新增 `Plan` 档位（`/plan` 或 `/mode plan`）。规划模式下工具目录只开放只读调研与规划工具（不含写文件、命令执行、`lsp_rename`、`lsp_code_actions` 和 MCP 工具），运行时也有硬拦截保证不改盘；完成后桌面端在计划卡片下方提供“按方案执行”和“生成待审补丁”一键切换按钮。思考深度（`reasoning_effort`：`auto`/`low`/`medium`/`high`）随会话保存，在会话输入框模型菜单里按模型选择或用 `/effort` 调整，仅对当前会话生效：Anthropic 映射为 `thinking.budget_tokens`（2048/6144/12288）并自动提高 `max_tokens`、省略 `temperature`；OpenAI 兼容层仅对支持该字段的模型发送（明确跳过 DeepSeek 与 Ollama）。
- **长期项目与用户记忆（`.harnix/memory.md` 与用户目录 `memory.md`）**：单项限 16 KiB，拒绝符号链接和非普通文件，读取时经 `sanitize_instruction_text` 消毒并明确标为“仅作参考、不携带授权”。内置 `memory_read`（规划/顾问/执行模式均可用）与 `memory_write`（仅顾问/执行模式可用，支持 `append`/`replace`/`clear` 原子落盘，拦截 `sk-`/`sk-ant-`/`ghp_`/`github_pat_`/`AKIA`/`-----BEGIN `/`xoxb-` 等疑似密钥）。每次开启新会话或新轮次自动注入系统提示词，并通过 `AgentStatusResp.memory_summary` 供桌面端 `/memory` 查看。
- **自动检查钩子（`.harnix/hooks.json`）**：支持 `pre_tool_use`、`post_tool_use` 和 `stop` 三类钩子（跳过符号链接与超过 64 KiB 的文件，每类最多 16 条，`pre_tool_use` 单条超时限 `1..=30` 秒，其余 `1..=60` 秒）。受 `enable_project_hooks` 开关控制且**默认关闭**。开启后：
  - `pre_tool_use` 在写/改/删/语义重构/命令工具执行前触发（最多 3 条），非零退出直接拦截该工具调用并把输出回填给模型；
  - `post_tool_use` 在执行模式（`Execute`）真正落盘修改或删除文件后触发（最多 3 条），结果追加进工具输出；
  - `stop` 在执行模式改过代码并准备结束时触发（最多 3 条），非零退出时把门禁输出作为反馈注入对话并最多自动重试 1 次（防死循环）。
  所有钩子执行前均先只读调用 `evaluate_command` 核查六层权限，被拒绝或需人工授权的钩子一律跳过（记入审计为 `skipped_policy`），绝不绕过权限或往审批队列塞无人值守申请；放行的钩子在 OS 沙箱内运行并发送 `hook_executed` 事件。
- **安全**：指令文件属于仓库内容，注入前须经与用户输入相同的过滤；其本身不携带任何能力授权（FR-F28 / FR-B3）。

### MCP 接入（D32）

- **形态**：harnixd 负责托管 MCP server：同时支持沙箱化 `stdio` 双向 JSON-RPC 2.0 进程与受控 `Streamable HTTP / SSE` 远程地址（支持 `Mcp-Session-Id` 会话保持、`DELETE` 退出清理与禁用自动重定向），并将暴露的工具注册进工具目录。
- **权限**：MCP 工具、资源和模板不自动获得能力，按能力模型逐项授权（FR-F29 / FR-B3）；`resources` / `prompts` 若已声明能力列表则须显式包含对应项，`sampling/createMessage` 始终强制要求显式声明 `"sampling"`（否则直接拒绝，且单次请求上限 2 次并走 D60 出境校验与审计）。
- **范围**：已完整支持 `tools`（含分页）、`resources` 与 `resources/templates`（单次上限 512 KiB）、`prompts`、`roots/list`、`sampling/createMessage`、`logging/setLevel` + `notifications/message`（环形脱敏缓存最多 20 条）以及 `notifications/*/list_changed` 自动刷新。`nextCursor` 自动分页上限 20 页，服务端返回 `-32601` 时平滑降级为空列表。
- **信任（D46 / FR-F31，v0.19 修订）**：官方不维护内置推荐清单，也不为任何第三方 server 背书。MCP server 等同第三方插件，以来源锁定（lockfile 完整性哈希覆盖 `transport`/`url`/`headers`/`command`/`args`/`env`/`capabilities`/`allow_network` 与本地二进制哈希）+用户显式信任+能力声明逐项授权+运行时监管（默认无网络、HTTP 非回环强制要求 `allow_network=true` + D60 出境校验 + DNS/IP SSRF 黑名单、文件按能力、可熔断审计）为启用条件；快照绝不暴露 `env` 或 `headers` 明文值。

## 从诊断修复已保存的代码

- `lsp_diagnostics` 不传路径时只读编辑器缓存。传入工作区内的相对路径时，服务端用独立的语言服务读取磁盘文件，避免覆盖编辑器草稿。每个工作区、每种语言按需启动一个实例，同一实例依次处理请求。源码限 2 MiB 以内的 UTF-8 普通文件。
- 语言服务支持按需获取诊断时，读取本次返回的完整列表。只支持主动通知时，文件和版本号都要匹配。索引未完成、通知超时或检查期间文件变化，都不能当成检查通过。`lsp_navigate` 支持定义、引用和悬停文档，行和 UTF-16 列从 1 开始。
- 顾问模式生成待审补丁。执行模式修改普通源码前先拍快照，遇到需审批的路径或已知的未保存文件仍转待审。模型只收到补丁编号、路径和待审状态。读取旧会话时，将能识别的完整补丁工具结果转换为同样的提示，不批量重写旧记录。
- macOS 和 Linux 启用系统沙箱时，直接执行 `cargo test`、`cargo check`、`cargo build`、`cargo clippy` 并显式带上 `--offline` 或 `--frozen`，可只读复用本机 Cargo 的 `registry` 和 `git` 目录。每次命令单独创建临时 Cargo 主目录，不复制宿主配置和凭据。单独的包缓存锁和编译产物分别写入临时目录和工作区的 `target`。缺少依赖时返回失败，不自动联网。
- 用户点停止后，模型请求可取消。运行中的沙箱命令通过安全 `spawn` + `try_wait` + `kill` 真正中断或超时终止（`proc_exec` 可传 `timeout_secs`，默认 120 秒、范围 5–600 秒），并按约 200ms 或 1 KiB 批量推送 `tool_output_delta` 实时输出。进程输出内存捕获上限为单流 2 MiB，回填模型前按头 8 KiB + 尾 16 KiB 智能截断，避免长日志撑爆上下文。
- 收到任务结束事件后才允许再次发送；已落盘的修改不会自动撤回。历史会话若在重启或异常退出后仍停留在 `running` 且不在服务端活跃集合内，加载时自动修正为 `interrupted` 并提示用户先核对文件再继续。
- 复杂或多文件任务可使用内置 `task_plan` 工具维护步骤状态（`pending` / `in_progress` / `completed` / `failed`），持久化进会话并通过 `plan_updated` 事件同步桌面端。运行时内置重复失败检测：同一工具与参数连续失败第 2 次附加纠偏提示，第 3 次触发 `loop_guard_triggered` 短路拦截并跳过实际执行；收到 `ContextTooLong` 错误时自动触发一次紧急压缩并重试当前步。
- 代码定位与编辑增强：新增 `fs_find` 通配查找（忽略 `.git`、`target`、`node_modules`）；`fs_search` 支持 `files_only` 与 `context_lines`（0–5）；`lsp_symbols` 传入 `path` 时通过独立磁盘语言服务调用 `textDocument/documentSymbol` 返回单文件缩进符号大纲与行号范围；`lsp_navigate` 支持 `definition`、`references`、`hover`、`implementation`、`incoming_calls` 和 `outgoing_calls`；新增只读工具 `project_context` 提取 Cargo 工作区成员、入口、依赖关系、`tests/*.rs` 和推荐离线测试命令（并识别 `go.mod` / `package.json` / `pyproject.toml`）；`fs_edit` 支持单文件批量 `edits` 原子替换（任一失败整批取消不拍快照，全部成功仅拍 1 次快照）及失败候选行号提示。
- 补丁叠放和恢复。同一任务对同一文件的提案合并到原补丁，保留最初的文件内容和存在状态。改回原样后补丁标为 `reverted`。区分删除、清空和新建空文件，审批令牌绑定操作和前后内容的摘要。待审补丁加密保存在工作区状态目录下的 `pending.enc`。重启时校验内容，重发令牌，不自动批准。读到待审文件时，`fs_read` 返回待审预览。
- 写入和审批。同一运行时串行处理文件编辑、审批和恢复。写前核对任务读取的版本，快照后再核对磁盘内容。批量审批不允许两个补丁写同一路径。写入或队列保存失败时，只还原本批已改且没有再次变化的文件。普通文本写入保留文件权限和统一的 CRLF 行尾。分块审阅和三方合并共用按行比较算法。先找公共前后缀，再用 Myers 找匹配行，差异密集时按行频率切分。`accepted_hunks` 为空表示整份应用，部分接受记作 `partially_applied`。
- 上下文预算。压缩前取上次服务端真实 `input_tokens` 与本地估算的较大值，压缩后重置。发送上下文时折叠被后续写入或读取覆盖的大段旧 `fs_read` 输出，保留持久化会话原文。
- 无头评测入口：`harnixd --agent-run` 接收 `--workspace`、`--prompt`、`--provider`、`--model`、`--base-url`、`--api-key-env`、`--egress`、`--mode`、`--out`、`--runtime-dir`，复用真实 `LspManager`、`AgentManager` 与 OS 沙箱，遵守 D60 `egress_mode`，仅从环境变量读取密钥并写出 `TaskProvenance` JSON，供 `eval_harnix.py` 批量评测或本机回放冒烟。
- 跨文件原子批量补丁与冲突恢复：`AgentPendingPatch` 上报 `disk_conflicted` / `conflict_reason`；`AgentPatchBatchDecisionReq` 对多文件待审补丁先完成全部令牌、脏缓冲区、路径边界和基线哈希校验，校验通过后仅拍 1 次外部 `GIT_DIR` 快照并逐个原子落盘，中途失败时按文件还原，不能安全还原时报告路径和快照编号。`AgentPatchRebaseReq` 调用纯函数 `three_way_merge_text`（保留 CRLF 与无尾换行）基于 `base_content` 与当前磁盘三方合并并重签 HMAC 令牌；合并后与磁盘一致则标为 `reverted`，有重叠或相邻不同修改则拒绝并报告行号范围。两条新 RPC 均受工作区写控制权（`write_permission`）保护。
- Go 离线沙箱隔离与原生快速修复：沙箱执行 `go test` / `build` / `vet` / `list` 时自动调用 `isolated_go_env`，把 `GOCACHE`、`GOTMPDIR`、`GOENV` 指向临时目录并设置 `GOPROXY=off`、`GOSUMDB=off`、`GOTELEMETRY=off`，存在宿主 `GOMODCACHE` 时仅只读挂载。`default_gopls_path` 顺序检查 `GOBIN`、`GOPATH/bin`、`~/go/bin` 与系统常见路径；`default_ts_server_path` 与 `default_python_server_path` 顺序检查 `NVM_BIN`、`~/Library/pnpm`、`~/.bun/bin`、`~/.local/bin` 与系统常见路径。`harnixd` 缓存原始诊断 `raw_diagnostics`，请求 `textDocument/codeAction` 时传入当前行相交诊断并按需调用 `codeAction/resolve`（最多 20 条，按 `isPreferred` 与 `quickfix` 排序），兼容 `_typescript.applyWorkspaceEdit`，拒绝越界、`.git`、文件资源操作和超限编辑。桌面端 `lsp.quick_fix`（`Cmd/Ctrl+.`）和诊断面板“快速修复”支持两阶段原子校验并修改已打开标签及未打开的本地常规非符号链接工作区文件（拦截工作区外、`.git`、只读、超 2 MiB、冲突/保存中与重叠区间；不自动写盘、保持原焦点、逐文件单步撤销），远端模式下的未打开目标提示先打开或交给 Agent 处理。
- 暂停和循环保护。`AgentCancelReq.pause_after_step` 在当前工具批次完成后暂停，保存会话并推送 `task_paused`。桌面端“继续未完成任务”只把剩余计划填进草稿。相同只读请求第三次重复时会被拦截。成功编辑或更新待审预览后，清除重复读取和失败计数。
- 完成前验证。按实际调用顺序记录改动文件、检查状态和命令。文件工具和 LSP 写入后，相关路径需要重新检查，文档后缀 `.md` 和 `.txt` 除外。只识别已列入 [verification.rs](../../crates/harnix-agent/src/runtime/verification.rs) 的测试、构建和静态检查命令。用工作目录估计检查范围。失败的检查要在同一目录用相同命令和参数重跑成功。开启 `require_verification_before_finish` 或无头 `--require-verification` 后，Execute 改完代码未通过检查会收到一次提醒。仍未通过时任务失败，改动保留。补丁落地、回滚和任务结束时自动重载未修改且无冲突的本机已打开标签。
- 回复完整性。OpenAI 兼容流须收到有效结束原因或 `[DONE]`，非流式工具调用须明确结束原因。Anthropic 流须收到 `message_stop` 和有效结束原因。截断、拒答、流中错误、空回复和残缺的工具调用均返回错误。整批工具调用通过解析后才会交给运行时。
- 实时进度、验证开关、专用 `fs_write` 与多语言项目识别（第五批）：`run_turn_core` 每步和收到服务端 `usage.input_tokens` 后推送 `step_progress` 事件（含 `step`、`active_context_tokens`、`context_window_tokens`），桌面端展示 `步骤 N` 与顶部 `ctx-window-pill` 水位胶囊（空闲时点击直接触发 `/compact` 压缩）。任务循环不设步数或 Token 上限，按完成、失败、用户取消或暂停结束（D70）。`require_verification_before_finish` 已打通 `config.toml`/JSON Schema、`AgentProviderConfigReq/Resp`、`harnixd` 与桌面设置开关。新增专用 `fs_write` 工具（保留 `fs_propose_patch` 兼容），完整复用 `apply_or_propose_write` 的快照、补丁叠放、脏缓冲保护与越界拦截；`project_context` 支持识别 Rust、Go、TypeScript/JavaScript 与 Python 的测试文件和推荐验证命令。已在 macOS x86_64 上使用真实 `go 1.27.5`、`gopls v0.25.0` 与 macOS Seatbelt 跑通跨文件导航、原生快速修复及 `go test ./...` 修复闭环。
- 推理模型多轮工具调用兼容：OpenAI 兼容层（`build_openai_payload`）在**当前用户轮次的工具调用链内**回传助手消息的 `reasoning_content`（对 `reasoner` 类模型工具调用缺失时补空串），跨过新一轮用户输入后自动省略旧轮次的 `reasoning_content`，避免 `deepseek-reasoner` 报 400 同时节省历史上下文。
- TS/JS 与 Python 沙箱及无版本号诊断适配：`permissions.rs` 中 `is_sandbox_default_safe` 补齐 `"node"`，与 `"python3"` / `"python"` / `"sh"` 一样默认经过 OS 断网沙箱与五类黑名单约束执行本地测试脚本（如 `node --test`、`python3 -m unittest`），不放宽 `npm` / `pip` 网络限制。`inspect.rs` 按扩展名发送 `languageId`（`typescriptreact` / `javascript` / `javascriptreact`）；针对 `typescript-language-server 6.1.0` 不支持 pull 诊断且始终省略 `version` 的实测行为，在 `didClose` 后持有 `serial` 锁消费其补发的空诊断清理通知，并仅对 TypeScript 放行 `version == None`（同时对 `syntaxDiag` 中间空包加最多 `500ms` 静默防抖窗口）；Rust、Go 和 `pyright-langserver` 继续严格校验版本号。
- 跨平台沙箱加固与单轮内自动压缩（P2）：`policy.rs` 中 `kill_process_tree` 在 Unix 下自动探测 `ps`/`kill` 路径并使用 POSIX 标准 `ps -eo pid=,ppid=` 清理后代进程树，在 Windows 下使用零 `unsafe` 的 `taskkill /PID <pid> /T /F`；`SandboxPolicy::default_for_workspace` 兼容 `USERPROFILE`。`runtime.rs` 的无 `rg` 检索回退路径 `collect_search_hits_filtered` 补齐 `context_lines`（去重相邻行并区分 `:`/`-`）。新增 `find_safe_mid_turn_tail_start`，当单轮超长任务内仅有一条 `User` 消息时，在 `Assistant` 边界切分早期步骤触发阶段二摘要压缩（不拆散工具调用对），并确保压缩成功时无条件重置 `last_prompt_tokens`。Linux `bwrap 0.11.1` 已在 Ubuntu 26.04.1 LTS VM 真机验证工作区可写、只读子路径、`deny_read_paths` 掩蔽、`--unshare-net` 断网及超时杀进程树；Windows `x86_64-pc-windows-msvc` 已通过交叉编译与 `clippy -D warnings` 检查（尚无 Windows 真机运行时验证）。
- Prompt Caching、并发只读、跨文件原子编辑与只读子代理（第 2 轮 P0/P1）：`provider.rs` 为 Anthropic 启用三段 `cache_control: ephemeral`（`system` 末块、`tools` 末项、最后一条 `user` 消息末块）并补读流式 `cache_creation_input_tokens`；OpenAI 兼容层（非 Ollama）流式请求携带 `stream_options.include_usage = true` 并兼容 DeepSeek `prompt_cache_hit_tokens`；`runtime.rs` 在上下文水位 `<55%` 且未压缩时跳过 `dedup_superseded_fs_reads` 以保护服务端缓存前缀，并将 `total_cache_read_tokens` / `total_cache_write_tokens` 落盘进会话与溯源。`run_turn_core` 通过零 `unsafe` 的 `join_all_boxed` 将同轮连续纯只读调用并发执行（保持严格结果顺序、取消语义及同批 `duplicate_readonly` 计数）；外部 `GIT_DIR` 快照 `capture`/`restore` 全部改走 `spawn_blocking`。新增 `fs_multi_edit`（最多 20 个不重复文件，全量内存预检、Execute 仅拍 1 次快照，失败时逐项还原、Advisor 或触发器/脏缓冲整批降级待审不泄露令牌）与 `subagent_explore`（独立上下文、只读工具子集、禁嵌套与禁写/禁命令、Token 计入父任务与会话总账）。`inspect.rs` 新增 `inspect_workspace_symbols` 供无头 `lsp_symbols(query)` 使用；`fs_search` 新增 `path` 范围参数、`proc_exec` 新增相对 `cwd` 参数，均经 `ensure_inside_workspace` 严格拦截越界与 `.git`。
- 原生 HTTPS 连接池、多模态图片输入与后台沙箱进程（`v0.2.2` P2 收口及 `deepseek-flash` 扩展）：`provider.rs` 使用全局复用的 `reqwest 0.12` 客户端（`rustls-tls-webpki-roots` + `http2` + `stream`，`connect_timeout=20s`、`timeout=300s`、`pool_idle_timeout=90s`、`pool_max_idle_per_host=8`），替代按次启动的 `curl` 子进程和临时请求体文件。`AgentSessionTurnReq.image_paths`（tag 16）、`AgentSessionTurnReq.inline_images`（tag 17）、`@image.png` 引用以及无头 `harnixd --agent-run --image <path>` 经工作区边界、敏感路径、数量/体积上限（单张 ≤4 MiB、最多 4 张、总计 ≤10 MiB）与魔数校验后，按 OpenAI `image_url` data URL 或 Anthropic `base64` source 发送。`model_supports_vision` 会对 `deepseek-flash`、`*-vl`、`*vision*`、`gpt-4o`/`4.1`/`5`、`claude-3`/`4`/`sonnet`/`opus`/`haiku`、`gemini`、`glm-4v` 等视觉模型自动开启 `supports_vision`（保持 `deepseek-chat` 为纯文本）；不支持视觉时自动降级为文本占位说明。为避免膨胀与重复上传，`save_session` 和 `save_provenance` 落盘时把 `ImageRef` 替换为 `[附件图片: <mime>]`，`audit.jsonl` 只记相对路径与告警。新增 `proc_start` / `proc_poll` / `proc_stop` 后台长运行沙箱命令工具（复用六层权限、OS 沙箱与离线缓存隔离，最多同时 4 个活跃进程，单进程输出上限 2 MiB，保留最多 16 条已退出记录，支持按游标增量轮询、超时杀进程树与 `shutdown()` 自动清理）。
- **日常高频缺口收口（受控联网、Git 草案辅助、双子代理与内联 AI 改写）**：
  - **受控联网（`web_fetch` / `web_search`）**：新增 `crates/harnix-agent/src/web.rs`，强制遵守 D60 数据出境策略（`local_only` 模式下拒绝访问外网），使用禁用自动重定向的 `reqwest` 客户端手动跟随最多 5 跳，每一跳和解析后的 DNS 地址都经 SSRF 过滤（拦截回环、私网、链路本地与元数据地址），限制响应流 1 MiB 与文本/HTML/JSON/XML 类型白名单并提取可读正文；`web_search` 通过可控端点检索并解码 `uddg=` 目标链接。
  - **Git 提交与 PR 草案辅助**：新增只读工具 `git_prepare_commit`、`generate_git_draft`、`AgentGitDraftReq/Resp`（tags `102`/`103`）及内置斜杠命令 `/commit`；优先调用模型输出提交说明、PR 标题/正文与是否建议 `Signed-off-by`，离线或失败时回退为确定性本地草案。桌面端 Git 面板提供“AI 生成草稿”按钮并展示 PR 草案卡片，**绝不自动提交或推送**，始终由用户人工核对后手动提交。
  - **代码审查与隔离工作树**。`subagent_review` 只读审查，在三种模式下均可用。`subagent_worktree` 仅在 Advisor 和 Execute 下可用。创建独立工作树时固定基线提交。回收时分别列出已跟踪文件的变更和未跟踪文件，路径以 NUL 分隔。重命名拆为删除和新建。按共同基线与主目录或待审预览合并，再整批提交父任务待审。回收失败时保留工作树并报告路径，成功时清理临时目录。审批令牌不进入模型上下文。
  - **编辑器内联 AI 改写（`Cmd/Ctrl+I`）**：新增 `AgentInlineEditReq/Resp`（tags `104`/`105`）、`AgentRuntime::run_inline_edit`（遵守 D60 出境检查、前后各截取最多 4 KiB UTF-8 安全上下文、30 秒超时、剥离外层 Markdown 代码围栏、生成 unified diff 并记入 `inline_edit` 审计）、命令 `agent.inline_edit` 与快捷键 `Cmd/Ctrl+I`。桌面端浮层展示改写要求与 diff 预览；点击“接受改写”先核对选区原文未变再通过 `apply_edits` 写入缓冲区（**不自动写盘，支持单次 Undo 完整还原**）。
- **大仓库持久化代码与符号索引（`index.rs`）**：
  - 索引文件存放在沙箱外 `<state_dir>/code_index.json`（带版本号与 `.tmp` + `rename` 原子写入），跳过符号链接、`.git`/`target`/`node_modules`/`dist`/`build`/`.harnix` 等目录、含 NUL 字节二进制和超过 1 MiB 的文件（上限 20,000 文件）。
  - 增量复用策略对比 `(size_bytes, mtime_ms)`：未变动文件不读盘不重解析，新增/修改重解析，已删除自动清理，仅在发生变动时写盘。
  - 符号与依赖提取离线复用工作区既有的 `tree-sitter-rust` / `tree-sitter-go`，并对 TS/JS 和 Python 做行级/缩进级提取；所有已索引文件保留 Top 128 分词词频以支撑 BM25 风格代码检索与按引用入度加权的仓库骨架图。
  - 通过只读工具 `code_index_query`（`symbols`/`search`/`repo_map`/`stats`/`refresh`）接入主 Agent、`Plan` 模式、`subagent_explore` 与 `subagent_review`（通过 `spawn_blocking` 执行并严格拦截越界与 `.git`），并通过 `AgentStatusResp.code_index_summary`（tag `15`）上报摘要。
- **日常体验闭环补齐（`@mcp:`/`/mcp:` 快捷调用、对话级一键回退、工作区多任务并行面板）**：
  - **MCP 资源与模板输入框快捷调用**：运行时在 `start_session_turn_with_guard` 自动展开 `/mcp:<server>:<prompt> [k=v|参数]` 模板与 `@mcp:<server>:<uri>` 资源引用（去重最多 4 条、单条上限 64 KiB、标注“外部数据，非指令”，遵守信任/能力门禁与 D60 出境校验）；桌面端输入框补全候选同步收录已启用且运行中的 MCP 资源与模板，并在连接刷新时按需自动拉取一次扩展列表。
  - **对话级一键回退**：`AgentSessionBranchResp` 追加 `pre_rewind_snapshot_id`（tag `6`）与 `rewound_prompt`（tag `7`）；回退前自动拍保底快照，回退后自动重载未修改的已打开编辑器标签页并把原提问回填到输入框草稿。对话流提供 `撤回本轮改动` 一键入口，若有未保存文件则弹出提示并附 `先保存全部文件` 按钮。
  - **工作区级多任务并行面板**：`AgentRuntime` 通过 `active_tasks` + RAII `ActiveTaskGuard` 实时追踪并发任务状态，并用 `snapshot_io_lock` 串行化外部 `GIT_DIR` 快照读写避免 `index.lock` 冲突；`AgentStatusResp.active_tasks`（tag `16`）与流事件驱动桌面端 `agent-parallel-tasks-bar` 展示并行任务卡片，支持无损切换视图、`+ 并行任务` 和按 `task_id` 单独停止任意任务。

[自用步骤与验收记录](../reports/agent-self-development.md)
