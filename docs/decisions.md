# 决策基线（D01-D69）

这份文件单独放全部 69 条已确认的决策。需求文档和技术文档只引用编号，不复制原文；改一条决策只改这里，再回头查对应模块有没有跟着改。编号保持不变。

先说清几个词：沙箱是把命令关在限定范围里跑的隔离层；supervisor 是多个 Agent 共用的调度裁决者；IME 是输入法，组合态是拼音还没上屏时悬着的那段字；DAP 和 LSP 分别是编辑器与调试器、与语言服务器对接的通用协议；MCP 是让外部工具以统一方式接进 Agent 的协议；灰度发布是新版本先小范围放量；背压是对方收得慢时发送方放慢节奏；CRDT 是多人同时编辑同一份文件并自动合并改动的技术，本产品不做。

## 0. 决策基线

本章是全文地基。后续所有需求条目、里程碑与风险，均由这 69 条决策（D01–D69）推导而来。若某条决策变更，需回归检查第 4 章对应条目。

| 编号 | 决策项 | 结论 | 直接影响 |
| --- | --- | --- | --- |
| D01 | 产品形态 | 独立 IDE，自研插件宿主（非 VSCode 分支） | 插件宿主、进程模型、能力边界全部自建 |
| D02 | 交付形式 | Markdown 需求文档 | 本文 |
| D03 | 移动端定位 | 远程瘦客户端，不跑插件、不做本地调试；**V1 以响应式 Web/PWA 覆盖移动场景（观察与干预：看代码/diff/进度、下指令、审批），原生 iOS/Android 入 V2**（v0.19 修订） | 产品实质不变（IDE Server + 多客户端）；Web 端复用同一协议，apps/web 为先例（见 [3.9](design/reuse-research.md)） |
| D04 | 插件模型 | 两级：内核内嵌（可信）+ 进程外（沙箱） | 性能与隔离不再二选一 |
| D05 | 插件运行时 | 三层：Rust 原生内嵌 + WASM 组件 + 进程外二进制协议 | 热路径零 IPC，第三方生态靠 WASM/进程外 |
| D06 | 实现语言 | Rust（自研编辑器内核） | 跨语言边界仅存在于移动端原生层 |
| D07 | 桌面 GUI | rune（原生 GPU 渲染） | 见 D08 的依赖策略 |
| D08 | rune 依赖策略（v0.2 修订） | **不锁 rev**：消费上游官方 dev.N 快照，跟随 dev 分支定期合并；rune 调用全部收敛在适配层 | 上游特性可及时跟进，代价是每次上游变更都要做回归；v0.19 增合并成本阈值，v0.25 改相对基线（删绝对人日数）：以首次同步演练耗时为基线，后续单次超过基线 2 倍计为超阈值，连续两次超阈值则改低频同步并锁至验证快照 |
| D09 | 渲染层分叉 | 桌面用 rune；**V1 移动用 Web/PWA 响应式视图**；原生 iOS/Android、HarmonyOS 入 V2 用平台原生 | 协议层解耦要求不变 |
| D10 | 编辑器内核 | 自研（不基于 CodeMirror/Monaco） | 需自建文本模型、高亮、IME、虚拟化渲染 |
| D11 | 性能基线 | 冷启 <1.5s；10 万行 60fps；空闲内存 <600MB；SSH 建连 <2s | 可写进验收标准 |
| D12 | Agent 执行位置 | Agent 跑在远端 server，模型请求由远端发出 | 移动端零算力；密钥落在远端（保管模式见 D61）；出端范围受 D60 数据模式约束 |
| D13 | Provider 验收标准 | 统一流式 / 工具调用 / 推理内容 / 多模态语义 | 需自建 provider 中间层，非简单 SDK 适配 |
| D14 | 凭据与出网 | 远端 keyring 加密隔离（默认保管模式）；无出网时客户端代理回退（转发内容受 D60 模式二约束） | 内网/VPC 场景可用性保障；保管问题见 D61，与出网代理分开定义 |
| D15 | 调试与 Agent 衔接 | DAP 为契约 + 白名单受控求值 | Agent 可读栈帧/变量，不可任意执行 |
| D16 | Agent 命令权限（v0.19 修订，替代 v0.2 黑名单制） | **默认沙箱+显式授予+不可逆硬阻断+分级审批+黑名单兜底**：命令默认沙箱内执行，proc.exec 按命令类授予，黑名单只作附加防线；不按角色分级，干活与顾问同权限；沙箱机制、分平台选型、两档降级（默认拒绝/显式风险接受）、读拒绝清单与执行面枚举见 D65（v0.27 修命名） | 模式差异仍只剩结果是否落地，但控制手段改为沙箱限界与授予制（见 [F.2 命令权限模型](design/agent.md)与 D65） |
| D17 | 多 Agent 编排 | 单一 supervisor + 专家 agent 池 | 任务流转有唯一裁决者，避免死锁 |
| D18 | VCS / 文件传输 | Git 为唯一内置 VCS；SVN 降为可选插件；FTP → SFTP/SCP | 消除明文传输与原子性缺失 |
| D19 | 范围边界 | 多人 CRDT 协同编辑不在范围内；Agent 可驱动 IDE UI 做端到端验收；**HarmonyOS 两端不进 V1**（v0.4，OQ-2） | 前者防范围失控，后者利用 rune headless 能力 |
| D20 | opencode-rune 参考 | 以 anomalyco/opencode-rune（MIT）为架构与代码参照：client/server 分离、可嵌入 crates、组件与 headless 用法；**Agent 邻接模块可按 D62 模块级复用** | 参照、模块级复用与自研并行；运行期不依赖其 workspace（见 [3.9](design/reuse-research.md)） |
| D21 | FTP 支持（v0.2 修订） | V1 不支持 FTP，传输仅 SFTP / SCP | 前期不投入 FTP 客户端及其明文风险 |
| D22 | 命令审批分级（v0.2 修订，v0.24 去黑名单前提） | 可逆动作仍按"是否影响仓库历史 / 是否越界写系统路径 / 是否不可逆"分级审批（黑名单自 v0.19 仅作兜底层，不再是审批的前置条件） | 弥补黑名单 fail-open 的风险；与 D16/D65 裁决优先级衔接（[F.2 第 9 条](design/agent.md)） |
| D23 | 上游合并节奏（v0.2 修订） | 每周同步一次上游；每次合并配视觉回归与截图基线 | 上游快更下保持可回归 |
| D24 | 角色化模型路由（v0.3 新增） | 预置 designer / implementer / diagnoser / fixer / reviewer 五类角色，各自绑定独立模型；角色可由插件注册扩展；角色切换默认在同一 agent 内分阶段进行，也可派生独立实例 | 把"设计 / 落地 / 排查 / 修复 / 评审"拆成可分别选模型的职责单元 |
| D25 | 角色与权限正交（v0.3 新增） | 角色只决定职责与模型，不携带权限差异；权限仍由 D16 的统一能力模型裁决 | 刻意偏离 OpenCode 的"角色携带 permission"，避免把已统一的权限分级绕回来 |
| D26 | 模型绑定覆盖链（v0.19 修订） | 全局默认 → 角色绑定（仅默认值）→ 项目覆盖 → 任务级临时覆盖，后者覆盖前者；项目为仓库所有者显式政策，压过角色模板默认 | 对标 OpenCode 的 user / project / session 三级覆盖并扩展；修订理由见 F.4 |
| D27 | review 模型独立性（v0.3 新增） | 不做强制约束，由用户配置；系统仅在 review 与 implement 绑定同一模型时给出一次软提示 | 自我确认偏差风险由用户承担，系统不阻断 |
| D28 | 编辑器内核自研边界（v0.5 新增） | 核心自研（文本模型 / 增量布局 / IME / 渲染），局部引入纯数据结构类 crate | 准入规则见 FR-C14，避免引入含渲染 / IO / 共享状态的依赖 |
| D29 | 国际化范围（v0.5 新增） | V1 仅英文 + 简体中文；渲染层预留 bidi 能力，RTL 与更多语言入 V2 | RTL 双向文字算法成本高，架构预留可避免后期重写渲染层 |
| D30 | 无障碍（v0.5 新增） | V1 接入 rune 的 AccessKit 通道（Win UIA / macOS NSAccessibility / Linux AT-SPI） | 上游已支持，早做成本低，事后补需回改所有控件 |
| D31 | 项目级 AI 指令文件（v0.5 新增） | 支持 AGENTS.md 类指令文件 + .harnix/ 目录约定 | 把项目上下文随仓库分发，是 Agent 协作的基础设施 |
| D32 | MCP 接入形态（v0.5 新增） | 托管 MCP server 进程 + 工具目录；不实现 resources / prompts / sampling | 以最小代价接入外部工具生态 |
| D33 | 全局搜索（v0.5 新增） | V1 含全文检索 + workspace symbol | IDE 基础能力，workspace symbol 复用 LSP |
| D34 | 命令系统与键位（v0.5 新增） | V1 两者都做：命令注册表 + 命令面板 + 键位映射与自定义 | 插件注册命令与快捷键的前提 |
| D35 | 多客户端并发（v0.5 新增） | 单写多读：每个工作区同时只允许一个可写客户端，同一工作区的其余客户端只读旁观；不同工作区互不影响，可同时各有一个可写客户端（2026-12-13 修订，见 FR-A12） | 规避协同编辑（CRDT）的复杂度，写权限可显式交接 |
| D36 | 配置体系（v0.5 新增） | 三级：用户 → 项目 → 工作区；JSON / TOML + JSON Schema 校验 | 插件、项目、角色均需独立配置入口 |
| D37 | SVN 二进制分发（v0.19 修订） | **只探测系统 svn 并引导安装，不内置二进制**；插件 CLI 封装不变 | 删除为 P2 用户群预付的签名/分发成本；与 [4.4.1](design/plugins.md) 配套约定第 2 条统一 |
| D38 | 自动更新（v0.5 新增） | 内置更新器：手动检查、下载、签名校验、原子安装、可回滚（自动检查可配开）；灰度与差分入 V2 | 用户体验与安全修补的通道 |
| D39 | 插件 SDK 交付（v0.19 修订） | **V1 只对内交付**：内部 SDK、第一方 L1 静态链接插件、L2/L3 内部协议与示例；**对外 SDK、市场与签名分发入 V2** | 先稳内核 API 再对外承诺；FR-B6 兼容窗口承诺推迟至 1.0 |
| D40 | 协议序列化（v0.5 自定） | protobuf 为控制面主格式；Cap'n Proto 仅作大数据量流的可选优化 | 五端跨语言代码生成成熟度最高 |
| D41 | Provider 适配层（v0.5 自定） | 自研，不复用现成 Rust LLM 抽象库 | D13 的统一语义层（推理内容 / 工具调用 / 流事件）现成库均不满足 |
| D42 | LSP / DAP 客户端（v0.5 自定） | 自研 | 需与调试会话、Agent 上下文与角色路由打通 |
| D43 | SSH 库（v0.5 自定） | russh 优先 | 需要可控的 channel 多路复用（FR-G2），绑定层能力不足 |
| D44 | 自动更新的签名与发布策略（v0.19 修订） | 签名密钥托管在 CI，客户端只做验签；**渠道灰度与差分包入 V2** | V1 无用户基数，灰度无收益；R29 风险同期降级 |
| D45 | 指令文件文件名兼容（v0.6 新增，OQ-17） | 以 AGENTS.md 为主，另允许配置额外文件名列表 | 兼容 CLAUDE.md 等既有生态约定，不锁死单一文件名 |
| D46 | MCP server 信任模型（v0.19 修订） | 不做内置推荐清单；**取消签名强制**，改为来源锁定（lockfile 含完整性哈希）+用户显式信任+能力声明+运行时监管（默认无网络、可熔断、全审计）；签名仅作简化确认的可选增强 | 与主流 MCP 脚本生态对齐；信任由锁定与显式确认承担（见 F.5） |
| D47 | 全文检索实现路径（v0.19 修订） | **V1 只用 ripgrep 进程外路径**（正确性优先）；自研 trigram 倒排索引入 V2 | V1 不做双路径与一致性回归集；分发链路 V1 只含 ripgrep 一个第三方二进制 |
| D48 | 命名与标识方案（v0.8 新增） | 中文名 **北辰**、英文名 **Lodestar**；代码标识统一用英文名（lodestar / lodestard / .lodestar/ / lodestar-） | 兼顾中文文化辨识度与国际可用性；配置与包名大小写敏感跨平台一致 |
| D49 | 命名落地约束（v0.9 新增，v0.11 按实测修正；v0.28 注：GitHub 组织部分由 D68 取代） | 禁止发布名为 lodestar 的 crate（精确名已被占用且永久保留）；全部 crate 使用 lodestar-* 前缀，事实根包为 lodestar-core；GitHub 组织用 lodestar-ide（已创建）；crates.io 发布账号为既有账号（登录名 osenberg-x、显示名 lodestar；2026-12-13 更新：登录名已为 xqumax、显示名待改 harnix） | 品牌名与包名解耦；防止用户误装同名的第三方 crate |
| D50 | crates.io 账号标识与 owner 消歧（v0.10 新增，v0.11 按实测修正） | 登录名固定为 GitHub 用户名 osenberg-x（既有账号无改名入口），显示名为 lodestar；添加 crate 所有者必须写 cargo owner --add cratesio:osenberg-x（2026-12-13 更新：登录名已为 xqumax，消歧前缀改为 cratesio:xqumax，上文为当时实测） | crates.io 登录名与 GitHub 用户名绑定（实测 github_username_matches=true），不能假定与品牌名一致 |
| D51 | CI 发布凭据策略（v0.12 新增） | 首选 crates.io Trusted Publishing（OIDC）由 GitHub Actions 换取短期凭据，不在 CI 存长期 token；过渡期用 CARGO_REGISTRY_TOKEN 注入 publish-token（3 个月过期，需轮换提醒） | 避免长期凭据驻留 CI，并顺带消除 R36 的到期轮换负担；与 GitHub 组织（待创建，见 D68）配套；v0.22 定案 V1 零发布（D64），本条于 V2 对外 SDK 发布时启用，届时重新签发凭据、不续用现静态 token |
| D52 | 仓库基线与项目许可证（v0.13 新增；v0.28 注：远程仓库部分由 D68 取代，许可证部分继续有效） | 仓库 lodestar-ide/lodestar（Public，默认分支 main）；项目许可证暂用 Apache-2.0 **逐字原文**，随包分发的第三方二进制许可证原文归档在 vendor/licenses/ | NOTICE 与分发合规要求许可证原文逐字；Apache-2.0 与 Rust 生态一致且允许再分发（待 OQ-4 商业化决策后复核） |
| D53 | 绕过列表策略（v0.14 新增；v0.28 注：待远程仓库建立后生效，见 D68 与 6.2） | ruleset protect main 的绕过列表加入 xqumax（Always allow；2026-12-13 更新：当前 GitHub 用户名为 xqumax，旧名 oserberg-x 为当时记录）；仓库所有者可自行合并与推送 main，外部贡献者的 PR 仍需 1 个审批 | 修复"作者无法自审自合"的死锁：ruleset 绕过列表为空时管理员同样被拦截，只有显式列入的 actor 可绕过 |
| D54 | 代码所有权归属团队（v0.15 新增；v0.28 注：团队待建，见 D68 与 6.2） | 团队 @lodestar-ide/maintainers 为唯一代码所有者；CODEOWNERS 全部条目指向该团队，不引用个人账号 | CODEOWNERS 的"Code Owners 评审"规则只认团队；个人账号无法满足强制评审 |
| D55 | 团队可见性与仓库权限（v0.15 新增；v0.28 注：作为建仓配置要求保留，见 D68 与 6.2） | 团队必须为 **Closed 可见**（Secret 不被 CODEOWNERS 接受）且对目标仓库有 **write** 权限 | 实测：Secret 团队会使 CODEOWNERS 校验失败并显示"contains errors"，规则形同虚设 |
| D56 | CI 与状态检查基线（v0.16 新增；v0.28 注：CI 工作流文件已本地就位，必需状态检查待远程仓库建立后启用，见 D68 与 6.2） | CI 由三个 job 组成：fmt（cargo fmt --all -- --check）、clippy（cargo clippy --workspace --all-targets -- -D warnings）、test（cargo test --workspace --all-features）；三者均为 main 的**必需状态检查**（required_status_checks.context = fmt / clippy / test） | 让"本地可复现的三条命令"成为合并门禁，与 D53 的审批门禁叠加；状态检查名与 job 名绑定，改名需同步更新 ruleset |
| D57 | M0 仓库骨架与首个 crate（v0.16 新增） | 建立 Rust workspace（resolver 3、edition 2024、unsafe_code = forbid）与首个 crate `harnix-core`（v0.28 按 D68 在本地重建；文档模型 + 字节偏移 ↔ 行/UTF-16 列映射，含 5 个单测）；其余 crate 按 6.1 规划增量交付 | crates.io 的 `lodestar` 精确名不可用，故根 crate 固定为 `lodestar-core`；先把"文本位置映射"这一所有消费者共用的原语做实，避免各层重复推导 |
| D58 | 需求规格文档纳入仓库（v0.17 新增） | 本文档以 docs/requirements.md 纳入主仓库并随代码版本化，README 提供索引链接 | 规格与实现同仓演进，避免文档与代码分叉；CI 已就绪，文档改动同样受 PR / 审批 / 状态检查约束 |
| D59 | M-1 技术验证门控（v0.19 新增） | M0 之前设 M-1 spike（v0.24 拆 M-1a/M-1b，v0.25 删全部周数估计，只定顺序：先 M-1a 后 M-1b，M-1b 在 M0 之后、M4a 之前完成，不按人力并行排布）：Track 0 对照原型（判据预注册）+ rune+rune-edit IME 对接、自研 rope（可行性闸门）、russh、protobuf、沙箱五轨，每轨预设 go 门槛与 no-go 路线（见 D65/D66）；spike 结束前不冻结 NFR 数字 | 里程碑前置 M-1（见 [第 6 章](requirements/milestones.md)）；任一轨不过须先验证降级路线再进 M0；含 opencode-rune 逐模块解耦评估子任务（D62） |
| D60 | 数据出端三模式（v0.19 新增） | 按工作区三选一：模式一本地/私有端点（默认，代码不出客户环境）、模式二客户端代理（转发清单 UI 明示并入审计）、模式三云端直连（显式开启并留痕出端清单）；遥测仅本地不变 | 修订 OQ-8 笼统表述；NFR-S 新增数据模式条款 |
| D61 | 审计防篡改与凭据保管状态机（v0.19 新增） | 审计 append-only+序号哈希链、JSONL 导出、保留轮转，篡改可检测；凭据保管双模式（远端 keyring 默认/客户端保管）切换走状态机：用户确认、加密迁移、旧副本销毁、吊销失效、入审计；与出网代理分开定义 | FR-F9 补验收；R9 缓解细化 |
| D62 | opencode-rune Agent 邻接模块复用（v0.19 新增，专项调研见 [3.9](design/reuse-research.md)） | 允许模块级代码复用（MIT，源码摘录+署名归档），不形成运行期依赖：纯模块（opencode-search 等）可直接摘录，耦合 rune 的模块（opencode-kit/opencode-runtime）仅作设计参照或摘录后解耦评估；Agent 执行核心不在该仓库，仍自研（D41/D42 不变） | 复用须逐模块登记（crate+commit+许可证+范围），耦合模块过 M-1 解耦工时评估，超预算降为参照 |
| D63 | 项目改名（v0.20 新增，v0.21 补正） | 英文名 Lodestar 改为 **Harnix**，代码标识同步切换：客户端 harnix、服务端 harnixd、配置目录 .harnix/、crate 前缀 harnix-、事实根包 harnix-core；中文名北辰同步弃用（v0.21 补正） | 1.5 命名节中文名表述全部移除、6.2 外部基线按迁移状态更新（v0.28 注：旧 lodestar-ide 地址已不存在，无迁移对象，见 D68）；第三方占用的原 lodestar 精确名/github.com/lodestar 史实与 D48–D58、既往 changelog 保留原名不回溯改写 |
| D64 | crate 发布纪律（v0.22 新增） | **V1 零发布**：全部 workspace crate（含 harnix-core 等内部组件）声明 publish = false，不上 crates.io；二进制经 GitHub Releases/安装器与 FR-A13 更新器分发；**仅 V2 对外 SDK 门面 crate（harnix-plugin-sdk 等 1–2 个）例外发布**，走 D51 的 Trusted Publishing 路径，启用时重新签发凭据 | crates.io 仅为生态选配而非工程必需；免除 semver 兼容义务（FR-B6 承诺推迟至 1.0）与静态 token 轮换负担（R36 在 V1 不触发）；精确名 harnix 的登记随 SDK 首发一并办理，窗口期风险接受（见 [1.5.1](history.md) 结论 1） |

| D65 | 沙箱机制与执行面（v0.23 新增，第二轮 Review P0-1 落地） | **沙箱是 D16 的承重机制，单独设 M-1 第 5 轨门控**：三平台机制选型（Linux Landlock 管文件 + seccomp/本地代理管网络 / macOS Seatbelt（无官方支持承诺，no-go 见第 5 轨）/ Windows AppContainer 与受限令牌拆开选型）、沙箱建立失败时 proc.exec **默认拒绝执行（第一档）**；仅当服务端确认处于容器/VM 外层隔离内，才允许第二档显式风险接受（逐次审批、入审计、默认关闭）——第二档是放行不是 fail-closed，命名不得混用（v0.24 统一 D65 与 R43）；沙箱同时限制读（拒绝清单含 `~/.ssh`、系统凭据库、`.harnix/` 凭据、CI 配置）并清洗子进程环境变量（provider 密钥不继承）；全部 Agent 触发执行面（proc.exec、Agent 驱动的 PTY 工具、MCP server 子进程、L3 插件代执行、语言服务器 build script/过程宏）逐面定性：进同一沙箱、工作区信任门控（对标 Zed trusted worktree）、或明文接受风险并限定模式 | 沙箱与授予/审批是正交两轴（对标 Codex sandbox_mode × approval_policy）：沙箱管 OS 强制边界，授予管是否放行，顾问/执行模式只管结果是否落地；独立成轨产出三平台选型 + 降级 UX（见 [F.2](design/agent.md)、NFR-S、M-1 第 5 轨） |

| D66 | 沙箱可用性与授予流程（v0.24 新增，第三轮 Review P0-1/P1-5 落地） | 沙箱必须配通路才可用：构建网络画像（包注册表域名白名单，仅 build/test/install 类经本地代理出网，代理负责放行/审计/限流，对标 Claude Code 本地代理与 Cursor sandbox.json networkPolicy）；构建缓存重定向（CARGO_HOME、npm_config_cache、GOCACHE/GOMODCACHE、PIP_CACHE_DIR 等环境键指向 harnixd 托管的沙箱外缓存根，冷启动由代理预热）；凭据代理（git push/fetch、注册表凭据由 harnixd 在审批后代为认证，SSH 只经 ssh-agent 套接字签名，密钥文件永不进沙箱，与 provider key 独立通道同模式）；授予模板一次批准覆盖一类（build-net/test-temp/sdk-read/credential-op 等画像）+ 单任务授予申请预算上限（超限停下问人）+ 拒绝原因可读化（说明缺哪类通路而非裸 EPERM） | 无此层则 cargo build 冷缓存必然失败、D16 在真实任务不可用；M4a 首条验收改为「冷缓存构建在默认画像下成功」（见 [第 6 章](requirements/milestones.md) M-1b/M4a） |
| D67 | 审批完整性与痕迹保护（v0.24 新增，第三轮 Review P1-6/P1-7/P1-8 落地） | 审批令牌 = HMAC(规范化动作哈希，会话密钥)，哈希覆盖命令行、cwd、环境差异、写入目标与内容哈希，服务端执行前重算比对、不一致即拒并审计（对标审批令牌绑定研究，密钥由 harnixd 持有不下发 Agent）；快照存沙箱可写根之外、由沙箱外进程在写入前完成，失败阻断写入；审计写入前脱敏（密钥模式+用户规则，留哈希指纹不留明文）、at-rest 加密、导出二次确认并加水印头 | 哈希链解决「改没改」，本条解决「批的是不是这件事」与「日志里装了什么」；快照在根内会被 Agent 一并删掉（见 R46） |
| D68 | 仓库重置与本地重初始化（v0.28 新增） | **作废 lodestar 时代全部远程基线**：不存在 `lodestar-ide/lodestar` 仓库，不存在团队 / ruleset / CODEOWNERS 等组织基线（D52–D55 的远程部分与 [6.2](design/security-and-ops.md) 旧基线一律以本条为准）；项目在本地工作区按 D63 命名重新初始化：`harnix-core` 为首个 crate（D57 修订）、全部 crate `publish = false`（D64）、CI 工作流文件就位但必需状态检查待远程仓库建立后启用（D56 修订）、本文移入 `docs/requirements.md`（D58）；GitHub 组织 `harnix-ide` 与仓库 `harnix-ide/harnix` 待创建，创建前不引用任何远程地址作为现行基线 | 远程基线已失效是既成事实，规格必须与实态一致（见 [6.2](design/security-and-ops.md)）；先本地初始化、后建远程，避免在不存在的基线上继续累积决策 |

| D69 | 轻量模式（本地直开） | 只打开一个文件、没带项目时默认进轻量模式：同一个 harnix 程序不起 harnixd 服务端，客户端直接读写本地文件，只装编辑器和 Markdown 渲染，不加载插件宿主、LSP、Agent、Git 和终端。Markdown 默认看渲染、能切回源码编辑，任意文本文件都能打开编辑保存。想用完整功能时存盘后重启进全模式。轻量模式冷启硬线 500ms。这是架构不变量的明文例外，完整模式的服务端权威和单一协议不变 | 解决“只想快速看改个 Markdown”却要等全套模块启动的问题；代价是一条本地直写路径与服务端权威路径并存，交接靠存盘重启而不是内存接管，避免丢字 |
