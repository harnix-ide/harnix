# 参考实现与复用调研（技术）

这里原样保留两份调研：opencode-rune 这套现成实现的结构、哪些结论值得学、每个模块能不能摘过来用、摘的边界和许可证登记规矩。调研类文档的价值是划清“可摘录”和“只能参考”的界线，Agent 执行核心不在那个仓库里、仍要自研，这条结论不变。

## 3.8 参考实现：opencode-rune

opencode-rune（<https://github.com/anomalyco/opencode-rune>，MIT）是 Anomaly 用 Rust + rune 从零重写的 OpenCode 桌面端，弃用 Electron 与 DOM。它与本项目在架构与定位上高度重合，是 D20 的参照物。

**结构**

| 目录 | 作用 | 对 Harnix 的借鉴 |
| --- | --- | --- |
| apps/desktop | 桌面客户端（Rune 渲染） | 与 Harnix 桌面端形态一致 |
| apps/web | 浏览器端 | 验证"同一套 UI 描述可跨渲染后端" |
| apps/installer | 安装与更新 | 桌面分发与更新通道参考 |
| crates/* | 可被任意 Rune 应用以 git 依赖嵌入的共享 crate | 插件宿主分层与内核 crate 拆分的范本 |

**可直接吸收的结论**

- **服务端与客户端彻底分离**：OpenCode 服务在远端，桌面端只是原生渲染前端。这与 Harnix 的 D03 / D12 同构，说明该形态已被生产验证。
- **可嵌入 crate 分层**：把会话与核心能力放进可被外部依赖的 crate，宿主只做装配。可直接借鉴为 Harnix 的 harnixd-core / harnixd-sdk 分层，并作为 L1 插件的开发基座。
- **组件复用**：虚拟化高亮代码、分栏 diff、rune-mermaid（把 LLM 输出的 Mermaid 渲染为矢量图）——其中虚拟化高亮与分栏 diff 与 Harnix 的 D10 / D14 需求直接对应。
- **性能口径**：官方称较 Electron 快 10–100 倍、120Hz 渲染，可作为 Harnix 性能基线（D11）的横向参照与对外宣传口径来源。
- **许可友好**：MIT，可复用代码与设计，但需在依赖与归属上标注来源。

**角色与模型的既有做法：OpenCode agents 对照**

OpenCode 的 agent 定义为 description + mode + model + prompt + permission + temperature / top_p + steps，支持全局 / 项目 / 会话三级覆盖；权限用 glob 模式匹配且**最后一条匹配优先**；未指定模型时 subagent 继承调用方模型。这是 Harnix 角色模型最直接的参照。

| OpenCode 做法 | Harnix 采纳 | 说明 |
| --- | --- | --- |
| 每个 agent 独立绑定 model | 采纳 | 对应 FR-F18 角色-模型绑定 |
| 全局 / 项目 / 会话三级覆盖 | 采纳并扩展 | 增加"角色级"与"任务级"，见 FR-F19 |
| 未指定模型时继承调用方 | 部分采纳 | V1 角色未绑定时回退全局默认（FR-F19）；继承调用方模型仅 V2 派生实例适用（v0.23 修） |
| steps 限制迭代次数 | 采纳 | 对应 FR-F24 角色级步数上限 |
| permission 按 agent 声明、glob 匹配 | **部分采纳** | Harnix 权限由独立能力系统统一裁决（D25），角色不携带权限差异 |
| plan agent 的 edit / bash 为 deny | **不采纳** | 该设定使方案角色无法执行验证命令，正是 D16 推翻的"顾问无法自证"问题 |
| review agent 的 edit 为 deny | **不采纳** | 评审应基于同一权限体系，否则结论不可信 |

**使用纪律**

- 仅作参照与模块级代码复用来源，**不形成运行期依赖**（不以 git 依赖引入其 workspace），避免与上游实现分叉；复用范围与边界按 D62 与 3.9。
- 摘录代码须落到 Harnix 自己的抽象层之后（能力模型、协议、权限授权），公共 API 不出现上游类型；Agent 执行核心无可摘录物，仍按 D41/D42 自研（见本文件 3.9 节）。

## 3.9 opencode-rune 复用专项调研：Agent 邻接模块（v0.19 新增，D62）

调研基线：2026-12-11 浅克隆 anomalyco/opencode-rune main（commit 8020cec）。许可证 MIT（Copyright 2026 Anomaly，workspace license=MIT），与本项目 Apache-2.0 单向兼容：摘录代码须署名并归档许可证原文至 vendor/licenses/、登记 NOTICE（沿用 D52 模式）。

**定位修正（影响复用预期）**：opencode-rune 是 Rune 客户端（桌面 apps/desktop、Web/PWA apps/web、安装器），经 HTTP/SSE/WS 连接远端 OpenCode server；**Agent 执行核心（provider 适配器、工具调用循环、权限强制、supervisor）不在此仓库**——crates 内 LLM 调用标记近乎为零（仅 opencode-kit 的 tool 线格式扫描与 session-view 的 plan 渲染），provider 字样均为客户端会话模型、catalog 与连接 UI。故复用只能降低客户端/会话/UI 成本，**不能替代 D41 provider 自研与工具循环自研**；本节的价值在于划清可摘录面与必须自研面，避免立项时高估复用收益。

**耦合结构决定复用方式**：该仓库 workspace 将 rune 锚定到固定 rev（95b0aeb…），多数 crate 依赖 rune/core/text，与 Harnix D08「不锁 rev」策略冲突。因此不以 git 依赖形式引入其 workspace；纯模块按源码摘录并置于适配层之后，耦合模块只作设计参照或摘录后解耦（逐项过 M-1 解耦工时评估，超预算降为参照）。

| 模块 | 内容与依赖 | 复用定级 | 用途与边界 |
| --- | --- | --- | --- |
| crates/opencode-search | 本地列表搜索/文档内查找/fulltext（162 行）/tokenizer/path_index/fuzzysort；严格 headless、零 Rune/UI/DB/网络依赖、forbid(unsafe) | **可直接摘录** | 编辑器内查找、路径模糊匹配、命令面板过滤；**不是** workspace trigram 索引（D47 的 V2 索引仍自研） |
| crates/opencode-plugin-spec | contract.json 代码生成+宿主端解码器；仅 serde 依赖 | **可摘录其模式** | manifest 与 codegen 思路参照；不接入其 PsychoScript 运行时，Harnix 插件契约自定（FR-B 系列） |
| crates/opencode-kit | HTTP/SSE/WS 客户端与 session/transcript/turn/parts/reasoning/tool 线模型、compaction、inbox、secret 模型；依赖 rune-core/rune-text | **设计参照为主** | parts/reasoning 类型划分可借鉴 FR-F1 统一语义层；线格式是 OpenCode JSON 协议，与 Harnix protobuf 不兼容、不直接复用；secrets.rs（79 行）与 model::secret 参照凭据 UI 侧处理 |
| crates/opencode-runtime | 显式状态机：fork 139 行、rewind 350 行、take_back 95 行、send_failed 408 行 | **设计参照** | V1 单 agent 用不全，V2 派生实例/rewind 时参照其状态机写法 |
| features/connect、features/mcp、features/notifications、features/inbox、features/history | provider 连接 UI 与 catalog 同步、MCP 仅开关状态机+OAuth UI（无进程托管）、权限/问题通知 toast、prompt outbox 队列、fork/rewind 对话框 | **UI 参照** | 审批 toast、MCP 开关、prompt outbox 模式可参照；MCP 宿主进程拉起与监管、provider 适配仍自研（FR-F2/F29） |
| apps/web | PWA（service worker/启动外壳）+ wasm 客户端框架 | **先例，可摘录外壳** | 支撑 D03 改 Web/PWA 路线；启动与离线外壳可参照摘录，业务不搬 |
| crates/opencode-kit 的 persistent_pty（200 行）/stream_mux（478 行） | PTY 持久化与浏览器侧流复用 | **设计参照** | 问题清单参照；传输底座不同，不直接复用 |
| crates/opencode-storage | SQLite 写后/出站 journal 与耐久性写法；依赖 rune-core | **参照** | FR-A6/NFR-R 持久化可靠性写法参考，存储引擎自选 |

**复查增补（v0.26，HEAD d35c2b6 复查）**：用户问 IME 等界面实现能否复用 opencode-rune，核查结论分三层——① **平台 IME 桥与字段级编辑在 rune 上游 `crates/rune-edit`**（不在 opencode-rune 内，但 Harnix 经 D07/D08 的 rune 依赖自动获得，无额外供应链）：TextEdit 模型（锚点/焦点字节偏移、preedit 未提交不进正文——与 3.1 不变量 1 的 v0.24 例外同构）、Ime 事件（Preedit 带光标字节区间、Clause 分段、Commit、Disabled）、DisplayMap+PreeditMapCache、版本号分组的撤销史、SecondaryCaret 多光标、密钥掩码字段；测试量大（ime/input/history/rich 等模块各有数千行测试）。② **opencode-rune 应用层 IME 面**：composer 走 rune 内置文本字段（app 层只查 preedit 状态定制菜单）；terminal-surface 有真实现——以字符格在光标处渲染 preedit、多行 commit 转 paste、preedit 哈希脏检查，可参照用于 FR-G3 终端；browser-pane 是把 IME 转发给内嵌浏览器，与编辑器无关。③ **`opencode-code-view` 虚拟化代码/diff 渲染**（128 行分块 prepared、增量高亮池、5 万行级 diff）：只读视图渲染与查找条，定级为设计参照，纯函数（制表展开、视觉列、滚动度量）可摘录，文档模型不搬。结论：编辑器内核的**平台 IME 不必自研**（归 rune-edit），**字段级组合态语义对标其 Ime/Clause/DisplayMap**，M-1 第 1 轨的验证对象改为「编辑器文档模型（rope）与 rune-edit 事件口径的对接成本」；rune-edit 的字段模型（单文档 String+稀疏块）不充当编辑器文档模型，大文件 rope 仍自研（见 FR-C1、R2）。

**复用纪律**：逐模块登记复用清单（来源 crate、commit、许可证、摘录范围）入 vendor/licenses/ 与 NOTICE；摘录代码一律置于适配层之后、不进公共 API 签名（与 FR-C14 同源）；不跟随上游节奏（与 D08「对 rune 本体不锁 rev」分开，由复用清单按模块定复查点）；Agent 核心自研面不变——provider 兼容层与 Anthropic 原生适配、工具注册与调用循环、沙箱权限强制、五角色模板与 V2 supervisor 均自研。M-1 增设子任务：对上表「可直接摘录/可摘录其模式」两项做解耦与合规核验并落复用清单，其余项维持参照级。
