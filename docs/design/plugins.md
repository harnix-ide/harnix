# 插件宿主与运行时（技术）

这里装机制：L1/L2/L3 三层运行时怎么分工、热路径为什么不许跨进程、能力令牌怎么发、宿主最小职责、L1 的 ABI 风险处理办法。验收标准本身在需求侧 `docs/requirements/plugins.md` 的 FR-B 条文里，本文件只管实现方式。SVN 为什么用命令行封装、方案对比和配套约定也在本文件末尾。

> V2 的 L0 声明包、L1–L3 执行方式、权限、热重载、UI 和 P0–P4 验收，统一见[插件系统设计](plugin-system-v2.md)。

## 3.5 模块解耦与插件运行时规划（D05 v0.37 修订）

| 层 | 技术 | 阶段 | 适用 | IPC 开销 |
| --- | --- | --- | --- | --- |
| L1 内部模块 | 第一方 Rust 静态链接 + trait 边界 | **V1** | 编辑器核心、Git、终端、Agent、命令/高亮等内置模块 | 零（同进程） |
| L2 WASM 组件 | wasmtime + WASI 2.0 Component Model | **V2** | 跨语言纯计算插件、格式转换、lint 规则 | 边界调用，微秒级 |
| L3 进程外 | 默认 stdio，支持本地套接字或命名管道，二进制协议优先 | **V2** | 第三方扩展工具、可选 SVN 等（V1 的 LSP/DAP/MCP 走各自标准协议由 `harnixd` 托管，不走 L3） | 进程边界，最高 |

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

- **模块解耦的务实边界（v0.37 修正）**：核心业务（编辑器内核、Git、终端、Agent、LSP/DAP 客户端）在 V1 作为内置 Rust crate 以 trait 边界解耦装配，**不再强求把编辑器本体硬抽象成外置插件**（防止跨边界所有权体操，也和轻量模式直开统一）；扩展点通过命令注册表、事件订阅与配置开放，留待 V2 开放 L2/L3 第三方插件生态。
- **平台底层的 `unsafe` 边界（D57 补注）**：业务、核心与协议 crate 严守 `unsafe_code = forbid`；沙箱、PTY 等 OS 底层系统调用单独收进极薄的平台封装 crate 并单列代码审查清单。
- 宿主最小职责清单：窗口与生命周期、渲染循环、外部标准进程监管（LSP/DAP/MCP）、协议编解码、权限裁决、凭据存储、工作区标识。
- L1 模块必须声明其在热路径上的调用频次预期，宿主对超预期调用做限流告警。
- 命令是功能模块与宿主的统一交互入口：能力通过命令注册表暴露，命令面板与键位映射是其前台（FR-B10 / FR-B11）。
- 第三方依赖准入：核心模块仅允许引入纯数据结构 / 算法类 crate，禁止引入含渲染、IO 或共享状态的 crate（与 FR-C14 同源约束）。
- crate 发布纪律（D64）：V1 全部 workspace crate 在 Cargo.toml 声明 publish = false，禁止误发到 crates.io；仅 V2 对外 SDK 门面 crate 例外，走 Trusted Publishing（D51，启用时重新签发凭据）。
- 插件 SDK 在 V1 只保 L1 内部模块约定（D39）；L2/L3 宿主、对外 SDK 与市场一并入 V2。
## SVN 实现路径定案（原 4.4.1）

**方案对比**

| 维度 | 命令行封装（方案 A） | 自研协议实现（方案 B） |
| --- | --- | --- |
| 传输与协议覆盖 | 随官方二进制覆盖 svn://、svn+ssh://、http(s)://、file:// 全部访问方式 | Rust 生态 svn crate（0.1.17，Apache-2.0）**仅覆盖 svn:// 与 svn+ssh://（ra_svn）**，工作副本管理与 HTTP(S) 均不在其范围 |
| 工作副本管理 | 官方实现，含 wc.db、pristine 存储与 WC 格式迁移 | 必须自研：wc.db（SQLite）、pristine 存储、WC 格式协商（1.15 刚引入多 WC 格式支持） |
| 传输效率 | 内置 svndiff0/1 delta | 需自行实现 delta 编码，否则退化为全量传输 |
| 功能覆盖 | status / diff / log / commit / merge / revert / resolve / lock / props / externals 全部具备 | 逐项自研，merge 与 mergeinfo 复杂度最高，属长期投入 |
| 认证 | SASL / CRAM-MD5 / GSSAPI、凭据缓存、SSH 隧道均由官方处理 | ra_svn 需自行接 SASL；Kerberos / GSSAPI 基本无望 |
| 跨平台分发 | 检测用户安装的系统 `svn`，缺失时引导安装 | 纯 Rust，无二进制分发负担 |
| 工作量量级 | 封装 CLI，分别处理 XML、差异和操作结果 | 须自研协议、工作副本与认证，量级远高于封装，且需长期跟进协议与 WC 格式演进 |
| 性能上限 | status 为全量扫描，大工作副本偏慢（需后台化 + 去抖） | 可做增量状态与元数据缓存，上限更高 |
| Agent 友好度 | 封装已有的 svn 子命令，复用宿主的命令权限检查 | 低：需自建工具 schema 并额外训练模型 |
| 正确性风险 | 低：官方实现，跨平台行为一致 | 高：wire format、认证、delta、冲突任一处出错代价高 |
| 可逆性 | 高：封装在插件的 SvnBackend 抽象之后，V2 可替换为原生实现而 UI 不变 | — |

**V2 采用方案 A。** 第一方插件封装系统 `svn`，安装策略见 D37。

理由：在 1 人 + AI、零既有资产的前提下（OQ-5，v0.25 修订），SVN 协议自研的投入无法与本产品的差异化能力（Agent 协同、远程开发）竞争；而现有 Rust 生态的 svn crate 明确不覆盖工作副本管理与 HTTP(S) 传输，落地成本远高于封装官方 CLI。官方实现同时覆盖全部访问方式、全部功能与全部边界情况。

**关键配套约定**

1. `status`、`info`、`log`、`ls` 等元数据用 `--xml`。`diff --summarize --xml` 只给变更清单。完整 `diff` 用内置差异引擎的 unified diff，保留文件路径和增删行，单独标明二进制文件和属性变更。`commit` 等写操作先查退出码，再用 `status`、`info` 或 `log` 核对预期。断线后无法确定是否提交成功时显示结果未知，禁止自动重试。解析失败明确报错，不从本地化提示猜状态。参见 [svn diff](https://svnbook.red-bean.com/en/1.8/svn.ref.svn.c.diff.html) 和 [svn commit](https://svnbook.red-bean.com/en/1.8/svn.ref.svn.c.commit.html)。
2. **二进制依赖策略（v0.19 定案）**：只探测系统 svn（PATH 与常见安装路径），缺失时给出分平台引导安装说明，并允许用户在设置中指向自定义路径；**不内置预编译二进制**，故不承担其签名与分发责任。若未来改内置，须固定来源、版本与校验值并随附 Apache-2.0 LICENSE/NOTICE 纳入 FR-B8（当前不触发）。
3. **版本基线**：客户端兼容 SVN 1.8+；服务端 1.15 引入的 pristineless 与多 WC 格式由官方 svn 客户端处理，Harnix 不感知这些格式差异。
4. **状态刷新**：后台执行 + 去抖 + 文件系统事件触发，避免阻塞 UI（呼应 FR-D1 / FR-D4）。
5. 插件用 `SvnBackend` 封装命令。以后替换后端时保留 UI 和 Agent 工具接口。
6. 首版功能按 [FR-D6](../requirements/vcs.md) 验收。先跑通 status、diff、log、commit，再验收其余命令。merge 和 externals 留在首版之后。
7. 插件和 Agent 通过宿主执行系统 `svn`。逐项检查子命令、参数、工作副本和目标仓库。写操作需工作区写许可，外联和凭据由宿主按策略处理。直接从终端调用也不能借用插件的授权。
