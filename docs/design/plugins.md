# 插件宿主与运行时（技术）

这里装机制：L1/L2/L3 三层运行时怎么分工、热路径为什么不许跨进程、能力令牌怎么发、宿主最小职责、L1 的 ABI 风险处理办法。验收标准本身在需求侧 `docs/requirements/plugins.md` 的 FR-B 条文里，本文件只管实现方式。SVN 为什么用命令行封装、方案对比和配套约定也在本文件末尾。

## 3.5 插件运行时三层（D05）

| 层 | 技术 | 适用 | IPC 开销 | 生态 |
| --- | --- | --- | --- | --- |
| L1 原生内嵌 | Rust 静态链接（V1 仅第一方）；dylib 入 V2 | 编辑器命令、视口、语法高亮、diff、Markdown | 零（同进程） | 仅第一方或严格锁版本 |
| L2 WASM 组件 | wasmtime + WASI 2.0 Component Model（WIT 接口） | 跨语言纯计算插件、格式转换、lint 规则 | 边界调用，微秒级 | Rust / TS / 其他 wasm 目标 |
| L3 进程外 | 任意语言 + 本地 socket + 二进制协议 | 语言服务器、调试器、SVN、第三方工具 | 进程边界，最高 | 任意 |

**硬性规则（性能保护）**

- 输入延迟路径、滚动渲染路径、编辑命令路径**禁止**走 L2/L3 跨进程调用。
- L2/L3 插件与内核的交互必须使用批量接口（单次调用传输批量数据），禁止高频小消息往返。
- L3 协议默认二进制；JSON-RPC 仅作为兼容模式提供，且必须在文档中标注"不适用于热路径"。

**Rust 原生插件的已知代价**：Rust 不保证跨编译器版本的 dylib ABI 稳定（rust-lang internals 讨论）。对策：使用带版本校验的 ABI 层（如 abi_stable），或锁死工具链 + 统一 crate 版本矩阵，并约定 L1 插件随 IDE 主版本一起重编译发布。

## 3.6 能力与权限模型

能力以 (资源, 动作, 作用域) 三元组表达，由插件清单声明、由用户或策略授予，授予结果为可撤销的 token 并进入审计日志。

| 能力 | 动作 | 典型作用域 |
| --- | --- | --- |
| fs.read / fs.write / fs.delete | 读 / 写 / 删 | workspace 根、排除目录 |
| proc.exec | 执行命令 | 沙箱默认执行 + 按命令类显式授予；不可逆动作硬阻断（不按角色分级，见 F.2） |
| net.fetch | 网络请求 | provider 域名白名单 / 包注册表域名白名单（仅构建画像经本地代理）/ 全域（策略决定） |
| vcs.read / vcs.write | 读状态 / 提交推送 | 仓库路径 |
| lsp.query | 查询符号与诊断 | workspace |
| debug.attach / debug.eval | 附加 / 受控求值 | 会话 + 白名单表达式 |
| ui.inspect / ui.act | 读元素树 / 脚本化输入 | 指定视图 |
| agent.spawn | 派生子 Agent | 受调度器配额限制 |
**约束**

- "万物皆插件"在本产品中的准确含义是：**所有业务能力（编辑器、Git、终端、调试、Agent、语言服务）均为插件，宿主只提供进程管理、协议、渲染与权限裁决**。宿主本身不含任何业务逻辑。
- 宿主最小职责清单（不可插件化的部分）：窗口与生命周期、渲染循环、进程监管、协议编解码、权限裁决、凭据存储、工作区标识。
- L1 插件必须声明其在热路径上的调用频次预期，宿主对超预期调用做限流告警。
- 命令是插件与宿主的统一交互入口：插件能力通过命令注册表暴露，命令面板与键位映射是其前台（FR-B10 / FR-B11）。
- 第三方依赖准入：仅允许引入纯数据结构 / 算法类 crate，禁止引入含渲染、IO 或共享状态的 crate（与 FR-C14 同源约束）。
- crate 发布纪律（D64）：V1 全部 workspace crate 在 Cargo.toml 声明 publish = false，禁止误发到 crates.io；仅 V2 对外 SDK 门面 crate 例外，走 Trusted Publishing（D51，启用时重新签发凭据）。
- 插件 SDK 在 V1 只对内（内部 SDK + 内部示例，FR-B13/D39）；对外 SDK 与市场入 V2，先稳内核 API 再对外承诺。
**4.4.1 SVN 实现路径定案（v0.4）**

**方案对比**

| 维度 | 命令行封装（方案 A） | 自研协议实现（方案 B） |
| --- | --- | --- |
| 传输与协议覆盖 | 随官方二进制覆盖 svn://、svn+ssh://、http(s)://、file:// 全部访问方式 | Rust 生态 svn crate（0.1.17，Apache-2.0）**仅覆盖 svn:// 与 svn+ssh://（ra_svn）**，工作副本管理与 HTTP(S) 均不在其范围 |
| 工作副本管理 | 官方实现，含 wc.db、pristine 存储与 WC 格式迁移 | 必须自研：wc.db（SQLite）、pristine 存储、WC 格式协商（1.15 刚引入多 WC 格式支持） |
| 传输效率 | 内置 svndiff0/1 delta | 需自行实现 delta 编码，否则退化为全量传输 |
| 功能覆盖 | status / diff / log / commit / merge / revert / resolve / lock / props / externals 全部具备 | 逐项自研，merge 与 mergeinfo 复杂度最高，属长期投入 |
| 认证 | SASL / CRAM-MD5 / GSSAPI、凭据缓存、SSH 隧道均由官方处理 | ra_svn 需自行接 SASL；Kerberos / GSSAPI 基本无望 |
| 跨平台分发 | 需随包分发三平台二进制（Subversion 为 Apache-2.0，允许再分发） | 纯 Rust，无二进制分发负担 |
| 工作量量级 | 封装与 XML 解析即可 | 须自研协议、工作副本与认证，量级远高于封装，且需长期跟进协议与 WC 格式演进 |
| 性能上限 | status 为全量扫描，大工作副本偏慢（需后台化 + 去抖） | 可做增量状态与元数据缓存，上限更高 |
| Agent 友好度 | **高**：svn 命令是模型的通用知识，可直接作为终端工具调用 | 低：需自建工具 schema 并额外训练模型 |
| 正确性风险 | 低：官方实现，跨平台行为一致 | 高：wire format、认证、delta、冲突任一处出错代价高 |
| 可逆性 | 高：封装在插件的 SvnBackend 抽象之后，V2 可替换为原生实现而 UI 不变 | — |

**定案：V1 采用方案 A（命令行封装）；二进制只探测系统 svn 并引导安装，不内置**（v0.19 修订原内置承诺）

理由：在 1 人 + AI、零既有资产的前提下（OQ-5，v0.25 修订），SVN 协议自研的投入无法与本产品的差异化能力（Agent 协同、远程开发）竞争；而现有 Rust 生态的 svn crate 明确不覆盖工作副本管理与 HTTP(S) 传输，落地成本远高于封装官方 CLI。官方实现同时覆盖全部访问方式、全部功能与全部边界情况。

**关键配套约定**

1. **输出解析只用 XML**：status / info / log / diff 一律使用 --xml，禁止解析人类可读输出（本地化文本会破坏解析）。
2. **二进制依赖策略（v0.19 定案）**：只探测系统 svn（PATH 与常见安装路径），缺失时给出分平台引导安装说明，并允许用户在设置中指向自定义路径；**不内置预编译二进制**，故不承担其签名与分发责任。若未来改内置，须固定来源、版本与校验值并随附 Apache-2.0 LICENSE/NOTICE 纳入 FR-B8（当前不触发）。
3. **版本基线**：客户端兼容 SVN 1.8+；服务端 1.15 引入的 pristineless 与多 WC 格式由官方 svn 客户端处理，Harnix 不感知这些格式差异。
4. **状态刷新**：后台执行 + 去抖 + 文件系统事件触发，避免阻塞 UI（呼应 FR-D1 / FR-D4）。
5. **后端抽象**：插件内定义 SvnBackend 抽象（status / diff / log / commit / update / revert / resolve 等），CLI 只是其中一个后端实现；V2 若引入原生实现，只替换后端，UI 与 Agent 工具层不变。
6. **V1 最小功能集**：checkout / update / status / diff / log / commit / revert / resolve / info / ls / add / delete / move。**merge 与 externals 移入 V2**（merge 复杂度高，其冲突三向视图可复用 FR-D3 的 diff 引擎）。
7. **Agent 集成**：SVN 操作同时以结构化工具与终端命令两种形式暴露，agent 可直接执行 svn 命令并解析 XML 结果。
