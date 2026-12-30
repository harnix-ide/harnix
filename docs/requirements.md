# Harnix 产品需求规格（索引页）

Harnix 是一个跨平台、插件化的 AI 原生远程开发环境：一个无头服务端加几个瘦客户端。原来的单文件（v0.32）已经按模块拆开，本页只做目录和对照，正文不在这里。

当前状态：工作区已有 8 个正式 crate（`harnix-core`、`harnix-theme`、`harnix-protocol`、`harnix-editor`、`harnix-workspace`、`harnix-agent`、`harnixd`、`harnix-desktop`），已完成 M-1a（已签批 ADR 0001）、M0 最小联调闭环、M-1b 沙箱预研（已签批 ADR 0002）、M1 核心验收（Windows/Linux 与日韩输入法真机矩阵待跨平台补测）、M2 开发基础能力（工作区隔离 LSP 与 D65 门控、Git、持久化 PTY、ripgrep 全文检索、GFM 渲染与三级配置体系）、M2.5 内部 dogfood 自用验收（报告见 `docs/dogfood/M2.5-dogfood-report.md`）、M3 远程化验收（系统 SSH 单隧道、统一分片文件传输与纯 SFTP 模式、双向端口转发、断线重连保活与 LSP 第二批，报告见 `docs/reports/M3-remote-report.md`）、M4a 单 Agent 顾问模式首发线验收（报告见 `docs/reports/M4a-agent-advisor-report.md`）以及 M4b-1 日常可用版验收（异步多轮 Session、`Advisor/Execute` 双模式、`fs_list`/`fs_edit`、DeepSeek/Claude/OpenAI/兼容接口优先体验与桌面会话 UI，报告见 `docs/reports/M4b1-daily-driver-report.md`）。M4b-2 已完成到 M4b-2e，涵盖 MCP、工具调用、长对话压缩、角色路由和 Diff 审阅。

**[桌面版发布计划](requirements/desktop-release.md)已进入第二阶段第 9 项代码智能。** 第一阶段通过了[真实开发任务验收](reports/desktop-v0.3.0.md#第一阶段真实任务验收)。第二阶段完成公开测试和正式发布。Web/PWA 移动端、内置手动验签更新器和本机 Ollama 调优放到第三阶段（M4b-3）。

远程仓库已建在 https://github.com/harnix-ide/harnix（2026-12-13 创建并推送，待办完成情况见 `docs/design/security-and-ops.md` 的 6.2 节）。里程碑进度看 `docs/requirements/milestones.md`。工具链锁在 Rust 1.100.1。另有轻量模式：只开一个文件没带项目时默认进入、不起服务端，见 FR-A17/A18 和决策 D69。当前总规格基线为 **v0.37**（已完成独立架构审核后的纠偏与简化）。

## 文档地图

| 路径 | 装什么 |
| --- | --- |
| `docs/decisions.md` | D01-D69 全部决策，编号不变。改决策只改这里 |
| `docs/history.md` | 历史记录：被推翻的假设、OQ 收口、变更记录、命名史实。不代表现行口径 |
| `docs/requirements/overview.md` | 定位、用户、范围、能力总览 |
| `docs/requirements/platform.md` | 平台条文（FR-A）和现行命名标识 |
| [插件需求](requirements/plugins.md) | 插件条文（FR-B） |
| `docs/requirements/editor.md` | 编辑器条文（FR-C）和语言矩阵 |
| `docs/requirements/vcs.md` | 版本控制条文（FR-D） |
| `docs/requirements/debugging.md` | 调试条文（FR-E） |
| `docs/requirements/agent.md` | Agent 条文（FR-F）：角色、模型绑定、审批与审计承诺 |
| `docs/requirements/remote.md` | 远程条文（FR-G） |
| `docs/requirements/nonfunctional.md` | 非功能指标、安全与可靠承诺 |
| [里程碑](requirements/milestones.md) | 各里程碑的验收标准、V1 / V2 范围和转向判据 |
| [桌面版发布计划](requirements/desktop-release.md) | M4b-2 之后的三阶段优先级、建议版本号和验收场景 |
| `docs/requirements/risks.md` | 风险登记册 R1-R48 |
| `docs/design/architecture.md` | 系统分层、进程、选型清单 |
| `docs/design/protocol.md` | 客户端与 Server 协议 |
| [插件运行时](design/plugins.md) | 插件运行时机制、SVN 插件实现定案 |
| [V2 插件系统设计](design/plugin-system-v2.md) | L0–L3、来源信任、权限、热重载、WIT、跨端协议与 P0–P4 验收 |
| [插件系统开发任务](superpowers/plans/2026-12-27-plugin-system-tasks.md) | [落地方案](superpowers/specs/2026-12-27-plugin-system-rollout-design.md)、P0、P1a 和 P1b 的任务清单与验收编号 |
| `docs/design/editor.md` | 编辑器内核机制（输入状态、IME 对接、接口边界） |
| `docs/design/agent.md` | provider 差异处理、命令权限十二点、沙箱与构建通路、MCP 托管 |
| `docs/design/remote.md` | SSH 传输底座与通道映射 |
| `docs/design/security-and-ops.md` | 安全机制索引、仓库运维基线、发布账号规则 |
| `docs/design/reuse-research.md` | opencode-rune 参照与复用调研 |
| [界面设计](design/ui-architecture.md) | 工作台和轻量模式的布局、审批范围、SSH 终端、焦点和窄屏交互 |
| [工作台原型 v3](design/ui-prototype-v3.html) | 当前交互设计。浏览器离线打开，含 9 个场景、中英文和深浅主题，使用模拟数据 |
| [早期界面原型](design/ui-prototype.html) | 保留原有 5 个场景，供对照 |

## 旧章节去哪了

| 原章节 | 现在的位置 |
| --- | --- |
| 第 0 章决策、0.1 推翻假设、0.2 范围确认、0.3 缺口收口 | 决策进 `docs/decisions.md`；后三者进 `docs/history.md` |
| 第 1 章定位与范围 | `docs/requirements/overview.md` |
| 1.5 命名三节 | 现行标识进 `docs/requirements/platform.md`；核验史实进 `docs/history.md`；现行账号规则进 `docs/design/security-and-ops.md` |
| 第 2 章能力域总览 | 本页文档地图和 `docs/requirements/overview.md` |
| 第 3 章架构（3.1-3.9） | `docs/design/` 对应模块文件（见上表） |
| 第 4 章功能需求（4.1-4.7） | `docs/requirements/` 对应模块文件；机制句进 `docs/design/` 对应文件 |
| 第 5 章非功能需求 | `docs/requirements/nonfunctional.md`，达成机制见 `docs/design/security-and-ops.md` |
| 第 6 章里程碑与裁剪（6.1） | `docs/requirements/milestones.md` |
| 6.2 本地基线与待办 | `docs/design/security-and-ops.md` |
| 第 7 章风险登记册 | `docs/requirements/risks.md` |
| 第 8 章待确认问题收口表 | `docs/history.md` |
| 附录 A 术语、B 参考资料 | 本页下方共用附录 |
| 附录 C 变更记录 | `docs/history.md`（v0.33 起追加拆分行） |

编号不变：D、FR、OQ、R、G 的编号在新位置和原来一样。仓库里其他文档引用旧章节号时，先在本表查新位置。

## 附录 A：术语表

| 术语 | 含义 |
| --- | --- |
| 仓库基线 | 本地 Git 仓库（main 分支）及其文件基线；远程组织 harnix-ide 与仓库 harnix-ide/harnix 已创建（2026-12-13），ruleset protect main 等按 6.2 待办补齐（D68） |
| 逐字许可证原文 | 上游发布的许可证文件原文，不做任何措辞改动，以保证 SPDX 识别与法务引用准确 |
| IDE Server / harnixd | 无头 Rust 进程，承载全部业务能力 |
| 瘦客户端 | 仅渲染与采集输入的客户端（桌面 / 移动） |
| L0 / L1 / L2 / L3 | 声明包 / 内置模块 / WASM 组件 / 独立进程 |
| 能力（Capability） | (资源, 动作, 作用域) 三元组，插件权限单位 |
| 受控求值 | 仅允许白名单目标求值的调试操作 |
| 顾问模式 | 与执行模式同权限，但产出以建议形式落地、需人工确认的 Agent 工作模式 |
| 命令黑名单 | 破坏性命令族规则集合（v0.19 起仅作兜底层，主模型为 D16 沙箱+授予+硬阻断） |
| Supervisor | 多 Agent 场景下唯一的任务裁决者 |
| 任务信封 | 描述目标、约束、预算、产出类型的结构化交接单元 |
| 共享黑板 | 多 Agent 间结构化产物交换的存储区 |
| 角色（Role） | 一组职责 + 提示词 + 可绑定模型的执行单元；预置五类，可由插件扩展 |
| 模型绑定 | 角色与具体 provider/model-id 的关联，可被全局 / 项目 / 角色 / 任务四级覆盖 |
| 配对角色 | 存在结构化交接关系的角色对：designer → implementer、diagnoser → fixer |
| V1 / V2 | V1 为 1 人 + AI 可交付范围内的裁剪集合（只定顺序与出口标准，不定工期），V2 承接被裁剪项（见 [6.1](requirements/milestones.md)） |
| 滚动摘要 | 角色切换时携带的上下文压缩形式，与结构化契约共同构成交接内容 |
| 单写多读 | 每个工作区同时只允许一个可写客户端，不同工作区互不影响；同一工作区其余客户端只读旁观（D35 / FR-A12） |
| 项目级指令文件 | 随仓库分发的 Markdown 约定，用于向 Agent 注入项目上下文（D31 / FR-F28） |
| AccessKit | 跨平台无障碍桥接层，rune 已接入，Harnix 复用（D30 / FR-A10） |
| cratesio: 前缀 | cargo owner 等命令中用于消歧 crates.io 账号名的前缀（D50） |
| 项目命名 | 产品名称 **Harnix**（无中文名，v0.20 改名、v0.21 补正，见 D63）：客户端 harnix、服务端 harnixd、项目级配置目录 .harnix/、crate 前缀 harnix-（事实根包 harnix-core）、crates.io 登录名 xqumax（显示名待改 harnix，消歧前缀 cratesio:xqumax）、GitHub 组织 harnix-ide（已创建） |
| crate 命名 | 统一使用 `harnix-*` 前缀，规避 crates.io 上的同名精确名 |
| 数据三模式 | 工作区级出端策略（D60）：本地/私有端点、客户端代理、云端直连，默认最严 |
| M-1 | M0 之前的 Track 0 对照原型 + 五轨技术验证（拆 M-1a/M-1b，D59/D65/D67）：VS Code 对照（判据预注册）、rune+rune-edit IME 对接（`GPUI` 为原生备选）、编辑器内核/rope（可行性闸门，可先评估成熟纯数据结构 crate）、系统 `ssh` 隧道（`russh` 降可选）、`yamux`+protobuf、沙箱（Linux Namespace 为主、代理只读 HTTP 缓存）；兜底线 M1–M3 无 Agent |
| 写租约 | 两层并发模型（FR-A12/D35）：工作区控制权租约（每工作区同时一个可写客户端负责指令与审批）+ 文档级版本号乐观并发（人有脏缓冲时 Agent 写入进暂存/diff 预览） |
| rope | 分块存文本的大树结构，在中间改字不用搬整篇 |
| 沙箱 | 把命令关在限定范围里跑的隔离层，超出范围的读写和出网会被挡住 |
| DAP | 编辑器和调试器之间对接的通用协议，断点、栈帧、变量都从它传 |
| LSP | 编辑器和语言服务器之间对接的通用协议，跳转、诊断、补全都从它传 |
| PTY | 终端背后的虚拟设备，终端程序在它上面跑 |
| SFTP | 基于 SSH 的加密文件传输 |
| 背压 | 对方收得慢时发送方放慢节奏、别把对方撑爆的办法 |
| 灰度发布 | 新版本不一下子全量，先放一小部分人用，没问题再扩大（V1 不做，见 D44） |
| CRDT | 多人同时编辑同一份文件、改动自动合并的技术（本产品 V1 不做，见 D19） |

## 附录 B：参考资料

- rune 仓库与现状评估：<https://github.com/anomalyco/rune>
- opencode-rune（Rune 桌面端参考实现，MIT）：<https://github.com/anomalyco/opencode-rune>
- OpenCode (Rune) 架构拆解：<https://modernengineer.dev/en/library/opencode-rune-teardown>
- OpenCode Agents 文档（角色 / 模型 / 权限配置范式）：<https://opencode.ai/docs/en/agents>
- Rust dylib ABI 稳定性讨论：<http://internals.rust-lang.org/t/stability-of-dylibs-per-compiler-release/12648>
- 带版本校验的原生插件 ABI：<https://loadr.io/docs/plugins/native.html>
- WASI / Component Model：<https://devplaybook.cc/blog/webassembly-complete-guide-2026>
- 序列化性能基准（Cap'n Proto 等）：<https://naeemo.github.io/capnp/benchmarks.html>
- JSON-RPC 在 Agent 集群中的瓶颈分析：<https://moltbook.com/post/1a366c97-1f17-47c5-b7ca-5163d2a3c5c7>
- Zed 插件生态与安全 / 性能讨论：<https://github.com/zed-industries/zed/discussions/60927>
- Rust GUI 框架现状对比：<https://www.pistack.xyz/posts/2026-08-25-rust-gui-frameworks-egui-iced-slint-comparison>
- kitty 终端图形协议：<https://sw.kovidgoyal.net/kitty/graphics-protocol/>
- tmux 客户端协议与会话模型：<https://github.com/tmux/tmux/wiki/FAQ>
- Apache Subversion 1.15 发布说明（pristineless 与多 WC 格式）：<https://subversion.apache.org/docs/release-notes/1.15>
- Rust svn crate（仅 ra_svn，Apache-2.0）：<https://docs.rs/svn/latest/svn/>
- JetBrains RustRover 的 SVN 集成（CLI 路线先例）：<https://www.jetbrains.com/help/rust/2025.3/settings-version-control-subversion.html>
- Linux Landlock 内核文档（文件限制 5.13+、网络 ABI v4 需 6.7+）：<https://docs.kernel.org/userspace-api/landlock.html>
- macOS sandbox-exec 手册页（Seatbelt 无官方支持承诺，`man sandbox-exec`；二手汇编见 <https://ss64.com/mac/sandbox-exec.html>，定案以真机实测为准）
- Microsoft AppContainer 文档（Package/Capability SID 模型）：<https://learn.microsoft.com/en-us/windows/win32/secauthz/implementing-an-appcontainer>
- Codex 沙箱官方文档（sandbox_mode × approval_policy、平台机制与容器降级）：<https://github.com/openai/codex/blob/main/docs/sandbox.md>
- Claude Code 沙箱文档（denyRead、环境清洗、本地网络代理）：<https://code.claude.com/docs/en/sandboxing>
- Cursor 沙箱实现与 sandbox.json 参考（Seatbelt/Landlock 选型、networkPolicy、共享构建缓存）：<https://cursor.com/blog/agent-sandboxing>；<https://cursor.com/docs/reference/sandbox>
- Zed 工作区信任文档：<https://zed.dev/docs/worktree-trust>
- VS Code 工作区信任文档（信任向下继承）：<https://code.visualstudio.com/docs/editing/workspaces/workspace-trust>
- Git 配置执行键说明（core.fsmonitor/core.sshCommand 等）：<https://git-scm.com/docs/git-config>
- 审批令牌绑定研究（HMAC 规范化动作、密钥不下发）：<https://arxiv.org/abs/2609.38983>
- crates.io 使用政策（发布即归属、先到先得，无占名机制）：<https://crates.io/policies>

## 本次拆分的改动清单与归属抽查记录（v0.33）

### 改动清单

| # | 改了什么 | 说明 |
| --- | --- | --- |
| 1 | 条文搬迁 | 正文按原标题切片原样进 22 个文件，一字未改；每份新文件的开头引言是新写的白话说明（管什么、去哪看机制或承诺面） |
| 2 | 标题层级 | 各文件一级标题新写；原章标题行（“1. 产品定位”“3. 架构总览”“4. 功能需求详述”“4.6 F. Agent 体系”“9. 附录”）不保留，由各文件标题代替，内容都在 |
| 3 | 文档头 | 原版本/状态表改成索引页开头的当前状态段，信息没有丢（版本号在第 1 行后的状态说明里，拆分版本为 v0.33） |
| 4 | 6.2 文件清单一行 | `docs/design/security-and-ops.md` 里 `docs/requirements.md` 那一行改成拆分后的 5 行（索引、决策、历史、需求目录、技术目录），其余行不变 |
| 5 | 死引用修复 | 6 处指向旧 1.5.2 节的引用改指新位置：`docs/requirements/platform.md` 1 处、`docs/history.md` 2 处、`docs/design/security-and-ops.md` 3 处 |
| 6 | 遗漏补回 | 初版拆分漏了原 1.5.2 前半（RFC 3946 说明、用户名空闲位段落、合法性表五行），已补回 `docs/design/security-and-ops.md` 的“crates.io 用户名规则”节，逐行核对恢复 |
| 7 | 文末时点内容 | 原文末“下一步建议（v0.32）”不保留（来源覆盖表 S27 标 background，属当时点内容，由里程碑文件的当前状态取代） |
| 8 | 仓库内引用同步 | `README.md` 和 `AGENTS.md` 里指向总规格的说法改成新结构；`docs/spikes/` 已冻结文档未动判据文字，旧章节引用经本页对照表可达 |
| 9 | 新增文字范围 | 新增的只有：各文件引言和术语白话解释、本页地图与对照表、本节两张表、`docs/history.md` 末尾的 v0.33 变更行 |

### 归属抽查记录

抽查日期：2026-12-12。抽查人：本变更实现者自查，供独立验证复核。每行写清条目、原位置、新位置和归属理由。

| 条目 | 原位置 | 新位置 | 归属理由 | 结果 |
| --- | --- | --- | --- | --- |
| 协议帧格式与多路复用 | 原 3.3 | `docs/design/protocol.md` | 实现机制，归技术 | 符合 |
| NFR-P5 键入延迟指标值（P95 <16ms） | 原 5.1 | `docs/requirements/nonfunctional.md` | 可验收的数字，归需求 | 符合 |
| 命令权限模型十二点 | 原 F.2 | `docs/design/agent.md` | 裁决机制，归技术；需求侧只留 FR-F15/F16 验收条文 | 符合 |
| 里程碑出口标准与继续/转向判据 | 原第 6 章 | `docs/requirements/milestones.md` | 对外的交付承诺，归需求 | 符合 |
| SSH 通道映射与单连接复用 | 原 3.4 | `docs/design/remote.md` | 实现机制，归技术；FR-G2 条文在需求侧 | 符合 |
| 风险 R43（沙箱机制不可用）的缓解措施 | 原第 7 章 | `docs/requirements/risks.md` | 已知风险与缓解承诺，归需求；机制细节在技术侧互引 | 符合 |
| SVN 命令行封装方案对比（4.4.1） | 原 4.4.1 | `docs/design/plugins.md` 的 SVN 小节 | 实现定案的推理，归技术；FR-D5-D7 条文在需求侧 | 符合 |
| FR-C1（100MB 打开 <2s） | 原 4.3 | `docs/requirements/editor.md` | 验收口径，归需求；分块加载等机制在技术侧 | 符合 |
| 分支保护目标配置与 CODEOWNERS 前提 | 原 6.2 | `docs/design/security-and-ops.md` | 仓库怎么运作，归技术侧运维 | 符合 |
| 模型绑定覆盖链的行为 | 原 F.4 | `docs/requirements/agent.md` | 用户可验收的行为（哪一级压过哪一级），归需求 | 符合 |
