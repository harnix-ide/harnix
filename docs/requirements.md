# Harnix 产品需求规格说明书

> 项目名 **Harnix**。本文档由一轮需求 grilling 产出，所有"决策"均已与需求方逐条确认，未确认项集中列于第 8 章。
>
> 本文档同时作为仓库内的规格文件，随源码版本化（仓库路径 `docs/requirements.md`，见 D58）。v0.28 起本项目在本地重新初始化：**不存在 `lodestar-ide/lodestar` 仓库，也不存在任何组织基线**；GitHub 组织 `harnix-ide` 与仓库 `harnix-ide/harnix` 均为待创建目标（见 D68 与 6.2）。

| 项 | 值 |
| --- | --- |
| 文档类型 | 产品需求规格说明书（PRD / SRS 合体） |
| 版本 | v0.32（M-1a 预注册已冻结 v1.0：第 2 轨不设文件与行数上限，全规格为唯一目标（所有者决策，见大文件渲染调研）；M-1a 预注册草案按复核修订为 v2（见 docs/spikes/ 修订记录）；M-1a 预注册判据草案落地（docs/spikes/），待所有者确认冻结后启动测量；工具链锁定 Rust 1.100.1 并采用其新 API（D57 修订）；仓库重置与本地重初始化（D68）；第四轮核实：单人判据与提前砍单（SVN 入 V2、DAP 降可选、L2/L3 后置）、移动场景收窄、D66 预热配置缝隙修复、信任继承、Track 0 判据模板与 D01 no-go 分支、AI 测试策略；一致性修正见 v0.27 变更行） |
| 日期 | 2026-12-11 |
| 状态 | v0.24 起安全模型按 D16+D65+D66+D67（沙箱两档降级、构建画像与凭据代理、审批令牌绑定、快照外存、审计脱敏）；crate 发布按 D64（V1 零发布）；产品名称统一为 Harnix（无中文名）；标识以 1.5 与 6.2 为准，迁移状态见 D63，仓库重置见 D68；V1.0 首发线 M1–M3+M4a，兜底线 M1–M3（无 Agent，见第 6 章） |
| 适用范围 | 桌面端（Windows/Linux/macOS）、移动 Web/PWA（V1）；原生 iOS/Android 与 HarmonyOS 为 V2 候选 |

---

## 0. 决策基线

本章是全文地基。后续所有需求条目、里程碑与风险，均由这 68 条决策（D01–D68）推导而来。若某条决策变更，需回归检查第 4 章对应条目。

| 编号 | 决策项 | 结论 | 直接影响 |
| --- | --- | --- | --- |
| D01 | 产品形态 | 独立 IDE，自研插件宿主（非 VSCode 分支） | 插件宿主、进程模型、能力边界全部自建 |
| D02 | 交付形式 | Markdown 需求文档 | 本文 |
| D03 | 移动端定位 | 远程瘦客户端，不跑插件、不做本地调试；**V1 以响应式 Web/PWA 覆盖移动场景（观察与干预：看代码/diff/进度、下指令、审批），原生 iOS/Android 入 V2**（v0.19 修订） | 产品实质不变（IDE Server + 多客户端）；Web 端复用同一协议，apps/web 为先例（见 3.9） |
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
| D16 | Agent 命令权限（v0.19 修订，替代 v0.2 黑名单制） | **默认沙箱+显式授予+不可逆硬阻断+分级审批+黑名单兜底**：命令默认沙箱内执行，proc.exec 按命令类授予，黑名单只作附加防线；不按角色分级，干活与顾问同权限；沙箱机制、分平台选型、两档降级（默认拒绝/显式风险接受）、读拒绝清单与执行面枚举见 D65（v0.27 修命名） | 模式差异仍只剩结果是否落地，但控制手段改为沙箱限界与授予制（见 F.2 命令权限模型与 D65） |
| D17 | 多 Agent 编排 | 单一 supervisor + 专家 agent 池 | 任务流转有唯一裁决者，避免死锁 |
| D18 | VCS / 文件传输 | Git 为唯一内置 VCS；SVN 降为可选插件；FTP → SFTP/SCP | 消除明文传输与原子性缺失 |
| D19 | 范围边界 | 多人 CRDT 协同编辑不在范围内；Agent 可驱动 IDE UI 做端到端验收；**HarmonyOS 两端不进 V1**（v0.4，OQ-2） | 前者防范围失控，后者利用 rune headless 能力 |
| D20 | opencode-rune 参考 | 以 anomalyco/opencode-rune（MIT）为架构与代码参照：client/server 分离、可嵌入 crates、组件与 headless 用法；**Agent 邻接模块可按 D62 模块级复用** | 参照、模块级复用与自研并行；运行期不依赖其 workspace（见 3.9） |
| D21 | FTP 支持（v0.2 修订） | V1 不支持 FTP，传输仅 SFTP / SCP | 前期不投入 FTP 客户端及其明文风险 |
| D22 | 命令审批分级（v0.2 修订，v0.24 去黑名单前提） | 可逆动作仍按"是否影响仓库历史 / 是否越界写系统路径 / 是否不可逆"分级审批（黑名单自 v0.19 仅作兜底层，不再是审批的前置条件） | 弥补黑名单 fail-open 的风险；与 D16/D65 裁决优先级衔接（F.2 第 9 条） |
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
| D35 | 多客户端并发（v0.5 新增） | 单写多读：同一 Server 同时只允许一个可写客户端，其余只读旁观 | 规避协同编辑（CRDT）的复杂度，写权限可显式交接 |
| D36 | 配置体系（v0.5 新增） | 三级：用户 → 项目 → 工作区；JSON / TOML + JSON Schema 校验 | 插件、项目、角色均需独立配置入口 |
| D37 | SVN 二进制分发（v0.19 修订） | **只探测系统 svn 并引导安装，不内置二进制**；插件 CLI 封装不变 | 删除为 P2 用户群预付的签名/分发成本；与 4.4.1 配套约定第 2 条统一 |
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
| D49 | 命名落地约束（v0.9 新增，v0.11 按实测修正；v0.28 注：GitHub 组织部分由 D68 取代） | 禁止发布名为 lodestar 的 crate（精确名已被占用且永久保留）；全部 crate 使用 lodestar-* 前缀，事实根包为 lodestar-core；GitHub 组织用 lodestar-ide（已创建）；crates.io 发布账号为既有账号（登录名 osenberg-x、显示名 lodestar） | 品牌名与包名解耦；防止用户误装同名的第三方 crate |
| D50 | crates.io 账号标识与 owner 消歧（v0.10 新增，v0.11 按实测修正） | 登录名固定为 GitHub 用户名 osenberg-x（既有账号无改名入口），显示名为 lodestar；添加 crate 所有者必须写 cargo owner --add cratesio:osenberg-x | crates.io 登录名与 GitHub 用户名绑定（实测 github_username_matches=true），不能假定与品牌名一致 |
| D51 | CI 发布凭据策略（v0.12 新增） | 首选 crates.io Trusted Publishing（OIDC）由 GitHub Actions 换取短期凭据，不在 CI 存长期 token；过渡期用 CARGO_REGISTRY_TOKEN 注入 publish-token（3 个月过期，需轮换提醒） | 避免长期凭据驻留 CI，并顺带消除 R36 的到期轮换负担；与 GitHub 组织（待创建，见 D68）配套；v0.22 定案 V1 零发布（D64），本条于 V2 对外 SDK 发布时启用，届时重新签发凭据、不续用现静态 token |
| D52 | 仓库基线与项目许可证（v0.13 新增；v0.28 注：远程仓库部分由 D68 取代，许可证部分继续有效） | 仓库 lodestar-ide/lodestar（Public，默认分支 main）；项目许可证暂用 Apache-2.0 **逐字原文**，随包分发的第三方二进制许可证原文归档在 vendor/licenses/ | NOTICE 与分发合规要求许可证原文逐字；Apache-2.0 与 Rust 生态一致且允许再分发（待 OQ-4 商业化决策后复核） |
| D53 | 绕过列表策略（v0.14 新增；v0.28 注：待远程仓库建立后生效，见 D68 与 6.2） | ruleset protect main 的绕过列表加入 osenberg-x（Always allow）；仓库所有者可自行合并与推送 main，外部贡献者的 PR 仍需 1 个审批 | 修复"作者无法自审自合"的死锁：ruleset 绕过列表为空时管理员同样被拦截，只有显式列入的 actor 可绕过 |
| D54 | 代码所有权归属团队（v0.15 新增；v0.28 注：团队待建，见 D68 与 6.2） | 团队 @lodestar-ide/maintainers 为唯一代码所有者；CODEOWNERS 全部条目指向该团队，不引用个人账号 | CODEOWNERS 的"Code Owners 评审"规则只认团队；个人账号无法满足强制评审 |
| D55 | 团队可见性与仓库权限（v0.15 新增；v0.28 注：作为建仓配置要求保留，见 D68 与 6.2） | 团队必须为 **Closed 可见**（Secret 不被 CODEOWNERS 接受）且对目标仓库有 **write** 权限 | 实测：Secret 团队会使 CODEOWNERS 校验失败并显示"contains errors"，规则形同虚设 |
| D56 | CI 与状态检查基线（v0.16 新增；v0.28 注：CI 工作流文件已本地就位，必需状态检查待远程仓库建立后启用，见 D68 与 6.2） | CI 由三个 job 组成：fmt（cargo fmt --all -- --check）、clippy（cargo clippy --workspace --all-targets -- -D warnings）、test（cargo test --workspace --all-features）；三者均为 main 的**必需状态检查**（required_status_checks.context = fmt / clippy / test） | 让"本地可复现的三条命令"成为合并门禁，与 D53 的审批门禁叠加；状态检查名与 job 名绑定，改名需同步更新 ruleset |
| D57 | M0 仓库骨架与首个 crate（v0.16 新增） | 建立 Rust workspace（resolver 3、edition 2024、unsafe_code = forbid）与首个 crate `harnix-core`（v0.28 按 D68 在本地重建；文档模型 + 字节偏移 ↔ 行/UTF-16 列映射，含 5 个单测）；其余 crate 按 6.1 规划增量交付 | crates.io 的 `lodestar` 精确名不可用，故根 crate 固定为 `lodestar-core`；先把"文本位置映射"这一所有消费者共用的原语做实，避免各层重复推导 |
| D58 | 需求规格文档纳入仓库（v0.17 新增） | 本文档以 docs/requirements.md 纳入主仓库并随代码版本化，README 提供索引链接 | 规格与实现同仓演进，避免文档与代码分叉；CI 已就绪，文档改动同样受 PR / 审批 / 状态检查约束 |
| D59 | M-1 技术验证门控（v0.19 新增） | M0 之前设 M-1 spike（v0.24 拆 M-1a/M-1b，v0.25 删全部周数估计，只定顺序：先 M-1a 后 M-1b，M-1b 在 M0 之后、M4a 之前完成，不按人力并行排布）：Track 0 对照原型（判据预注册）+ rune+rune-edit IME 对接、自研 rope（可行性闸门）、russh、protobuf、沙箱五轨，每轨预设 go 门槛与 no-go 路线（见 D65/D66）；spike 结束前不冻结 NFR 数字 | 里程碑前置 M-1（见 6 章）；任一轨不过须先验证降级路线再进 M0；含 opencode-rune 逐模块解耦评估子任务（D62） |
| D60 | 数据出端三模式（v0.19 新增） | 按工作区三选一：模式一本地/私有端点（默认，代码不出客户环境）、模式二客户端代理（转发清单 UI 明示并入审计）、模式三云端直连（显式开启并留痕出端清单）；遥测仅本地不变 | 修订 OQ-8 笼统表述；NFR-S 新增数据模式条款 |
| D61 | 审计防篡改与凭据保管状态机（v0.19 新增） | 审计 append-only+序号哈希链、JSONL 导出、保留轮转，篡改可检测；凭据保管双模式（远端 keyring 默认/客户端保管）切换走状态机：用户确认、加密迁移、旧副本销毁、吊销失效、入审计；与出网代理分开定义 | FR-F9 补验收；R9 缓解细化 |
| D62 | opencode-rune Agent 邻接模块复用（v0.19 新增，专项调研见 3.9） | 允许模块级代码复用（MIT，源码摘录+署名归档），不形成运行期依赖：纯模块（opencode-search 等）可直接摘录，耦合 rune 的模块（opencode-kit/opencode-runtime）仅作设计参照或摘录后解耦评估；Agent 执行核心不在该仓库，仍自研（D41/D42 不变） | 复用须逐模块登记（crate+commit+许可证+范围），耦合模块过 M-1 解耦工时评估，超预算降为参照 |
| D63 | 项目改名（v0.20 新增，v0.21 补正） | 英文名 Lodestar 改为 **Harnix**，代码标识同步切换：客户端 harnix、服务端 harnixd、配置目录 .harnix/、crate 前缀 harnix-、事实根包 harnix-core；中文名北辰同步弃用（v0.21 补正） | 1.5 命名节中文名表述全部移除、6.2 外部基线按迁移状态更新（v0.28 注：旧 lodestar-ide 地址已不存在，无迁移对象，见 D68）；第三方占用的原 lodestar 精确名/github.com/lodestar 史实与 D48–D58、既往 changelog 保留原名不回溯改写 |
| D64 | crate 发布纪律（v0.22 新增） | **V1 零发布**：全部 workspace crate（含 harnix-core 等内部组件）声明 publish = false，不上 crates.io；二进制经 GitHub Releases/安装器与 FR-A13 更新器分发；**仅 V2 对外 SDK 门面 crate（harnix-plugin-sdk 等 1–2 个）例外发布**，走 D51 的 Trusted Publishing 路径，启用时重新签发凭据 | crates.io 仅为生态选配而非工程必需；免除 semver 兼容义务（FR-B6 承诺推迟至 1.0）与静态 token 轮换负担（R36 在 V1 不触发）；精确名 harnix 的登记随 SDK 首发一并办理，窗口期风险接受（见 1.5.1 结论 1） |

| D65 | 沙箱机制与执行面（v0.23 新增，第二轮 Review P0-1 落地） | **沙箱是 D16 的承重机制，单独设 M-1 第 5 轨门控**：三平台机制选型（Linux Landlock 管文件 + seccomp/本地代理管网络 / macOS Seatbelt（无官方支持承诺，no-go 见第 5 轨）/ Windows AppContainer 与受限令牌拆开选型）、沙箱建立失败时 proc.exec **默认拒绝执行（第一档）**；仅当服务端确认处于容器/VM 外层隔离内，才允许第二档显式风险接受（逐次审批、入审计、默认关闭）——第二档是放行不是 fail-closed，命名不得混用（v0.24 统一 D65 与 R43）；沙箱同时限制读（拒绝清单含 `~/.ssh`、系统凭据库、`.harnix/` 凭据、CI 配置）并清洗子进程环境变量（provider 密钥不继承）；全部 Agent 触发执行面（proc.exec、Agent 驱动的 PTY 工具、MCP server 子进程、L3 插件代执行、语言服务器 build script/过程宏）逐面定性：进同一沙箱、工作区信任门控（对标 Zed trusted worktree）、或明文接受风险并限定模式 | 沙箱与授予/审批是正交两轴（对标 Codex sandbox_mode × approval_policy）：沙箱管 OS 强制边界，授予管是否放行，顾问/执行模式只管结果是否落地；独立成轨产出三平台选型 + 降级 UX（见 F.2、NFR-S、M-1 第 5 轨） |

| D66 | 沙箱可用性与授予闭环（v0.24 新增，第三轮 Review P0-1/P1-5 落地） | 沙箱必须配通路才可用：构建网络画像（包注册表域名白名单，仅 build/test/install 类经本地代理出网，代理负责放行/审计/限流，对标 Claude Code 本地代理与 Cursor sandbox.json networkPolicy）；构建缓存重定向（CARGO_HOME、npm_config_cache、GOCACHE/GOMODCACHE、PIP_CACHE_DIR 等环境键指向 harnixd 托管的沙箱外缓存根，冷启动由代理预热）；凭据代理（git push/fetch、注册表凭据由 harnixd 在审批后代为认证，SSH 只经 ssh-agent 套接字签名，密钥文件永不进沙箱，与 provider key 独立通道同模式）；授予模板一次批准覆盖一类（build-net/test-temp/sdk-read/credential-op 等画像）+ 单任务授予申请预算上限（超限停下问人）+ 拒绝原因可读化（说明缺哪类通路而非裸 EPERM） | 无此层则 cargo build 冷缓存必然失败、D16 在真实任务不可用；M4a 首条验收改为「冷缓存构建在默认画像下成功」（见第 6 章 M-1b/M4a） |
| D67 | 审批完整性与痕迹保护（v0.24 新增，第三轮 Review P1-6/P1-7/P1-8 落地） | 审批令牌 = HMAC(规范化动作哈希，会话密钥)，哈希覆盖命令行、cwd、环境差异、写入目标与内容哈希，服务端执行前重算比对、不一致即拒并审计（对标审批令牌绑定研究，密钥由 harnixd 持有不下发 Agent）；快照存沙箱可写根之外、由沙箱外进程在写入前完成，失败阻断写入；审计写入前脱敏（密钥模式+用户规则，留哈希指纹不留明文）、at-rest 加密、导出二次确认并加水印头 | 哈希链解决「改没改」，本条解决「批的是不是这件事」与「日志里装了什么」；快照在根内会被 Agent 一并删掉（见 R46） |
| D68 | 仓库重置与本地重初始化（v0.28 新增） | **作废 lodestar 时代全部远程基线**：不存在 `lodestar-ide/lodestar` 仓库，不存在团队 / ruleset / CODEOWNERS 等组织基线（D52–D55 的远程部分与 6.2 旧基线一律以本条为准）；项目在本地工作区按 D63 命名重新初始化：`harnix-core` 为首个 crate（D57 修订）、全部 crate `publish = false`（D64）、CI 工作流文件就位但必需状态检查待远程仓库建立后启用（D56 修订）、本文移入 `docs/requirements.md`（D58）；GitHub 组织 `harnix-ide` 与仓库 `harnix-ide/harnix` 待创建，创建前不引用任何远程地址作为现行基线 | 远程基线已失效是既成事实，规格必须与实态一致（见 6.2）；先本地初始化、后建远程，避免在不存在的基线上继续累积决策 |

### 0.1 Grilling 过程中被推翻的原始假设

| 原始表述 | 修正后 | 推翻理由 |
| --- | --- | --- |
| "跨平台 IDE" | IDE Server + 多端瘦客户端 | 移动端受操作系统限制无法运行插件与调试器，强行同构必然残废 |
| "支持任意 provider" | 统一语义层（流式/工具调用/推理内容/多模态） | "任意"不可验收；不同厂商推理内容与工具调用语义差异真实存在 |
| "高性能" | 冷启 <1.5s / 10 万行 60fps / 空闲 <600MB / SSH <2s | 无数字的性能要求无法验证，也无法指导设计 |
| "万物皆插件" | 三层插件运行时，按调用频率分配技术 | 插件一律进程外会杀死输入延迟与滚动帧率 |
| "SSH 远程开发" | SSH 为传输底座，PTY/SFTP/Agent 通道复用单连接 | 多条独立 SSH 连接浪费握手时间与资源 |
| "FTP 远程文件访问" | SFTP / SCP | FTP 明文、无原子性、无权限模型，与 SSH 底座重复建设 |
| "调试与 Agent 无缝衔接" | DAP + 白名单受控求值 | 任意内存访问与任意求值风险不可控 |
| "rune 锁 rev + 内化 fork" | 跟随上游 dev.N 快照 + 适配层隔离 + 定期合并 | 需要持续吸收上游特性，锁死会阻断演进路径 |
| "命令白名单（只读）" | 黑名单 + 权限授予 + 分级审批（v0.2）→ 默认沙箱 + 按命令类授予 + 不可逆硬阻断 + 分级审批 + 黑名单兜底 + 快照审计（D16 v0.19） | 白名单与干活模型权限割裂，顾问无法完成真实任务；v0.19 进一步以沙箱限界替代黑名单主控（机制门控见 D65） |
| "不同角色配不同模型 ⇒ 不同角色应有不同权限" | 角色决定职责与模型，权限由独立能力系统统一裁决 | 权限分级已在 D16 统一；角色再携带权限会把分级绕回来，且评审角色权限不足会让结论不可信 |
| "MCP server 必须签名才可用"（v0.6–v0.18 口径） | 来源锁定（lockfile 完整性哈希）+ 显式信任 + 能力声明 + 运行时监管，签名仅可选增强（D46 v0.19） | 强制签名与 MCP 脚本生态脱节；信任改由锁定与显式确认承担 |
| "移动端做原生双端同构"（v0.1–v0.18 口径） | V1 移动改为 Web/PWA 瘦客户端，原生双端入 V2（D03 v0.19） | 原生双端无法运行插件/LSP/调试器，性价比不成立；观察与干预场景 Web 足够 |
| "V1 内置官方 svn 二进制"（v0.4 口径） | 只探测系统 svn 并引导安装、不内置（D37 v0.19） | 不为 P2 能力预付二进制签名与分发成本 |
| "自动更新做渠道灰度、静默推送"（v0.5 口径） | V1 手动检查更新，灰度与差分入 V2（D38/D44 v0.19） | V1 无用户基数，灰度无收益且抬高回滚复杂度（R29） |
| "V1 就交付对外插件 SDK 与签名市场"（v0.5 口径） | V1 只对内交付，FR-B8 签名信任链接口预留、对外实装入 V2（D39 v0.19） | 先稳内核 API 再对外承诺 semver（FR-B6） |
| "全文检索 ripgrep + 自研索引双路径"（v0.7 口径） | V1 只 ripgrep 进程外路径，自研 trigram 索引入 V2（D47 v0.19） | 双路径需双实现 + 一致性回归集，V1 正确性优先 |

### 0.2 v0.4 范围确认（15 项待确认的收口结论）

| 编号 | 结论 | 影响 |
| --- | --- | --- |
| OQ-1 | FTP 关闭，V1 只做 SFTP / SCP | FR-G9–G11；后续若有硬需求以受限插件补 |
| OQ-2 | HarmonyOS 移动端与 PC 端**均不纳入 V1**；V1 移动端修订为 Web/PWA，原生双端入 V2（v0.19） | FR-A2 / A3；省去 V1 的 ArkTS 与双端原生实现 |
| OQ-3 | SVN 客户端**由第一方自研**，以插件形式交付；**V1 实现路径定为命令行封装**（4.4.1） | FR-D5–D7；新增 R22 |
| OQ-4 | 商业化未定，**按可商业化预留**：签名与供应链安全体系在 V1 留出接口 | FR-B8、NFR-S；新增 R25 |
| OQ-5 | 1 人 + AI 开发、Rust 熟手、**无既有代码资产**（v0.25 修订，原 3–5 人前提作废） | 全部里程碑；新增 6.1 范围裁剪与 R23 |
| OQ-6 | 国内 provider 一等公民预置 + OpenAI / Anthropic + 本地 OpenAI 兼容端点 | FR-F2、F.1 预置清单 |
| OQ-7 | V1 **不做**企业 / 组织级策略，权限与审计全部本地 | FR-F9、NFR-S；策略下发接口留待 V2 |
| OQ-8 | **按工作区数据三模式执行（D60，默认模式一本地/私有端点）**；遥测仅本地，不上传（v0.19 修订原「代码可出端」笼统表述） | F.4、NFR-O |
| OQ-9 | 首期语言：Rust、Go 优先（第一批），TypeScript / JavaScript、Python 第二批跟进（v0.23 批次互换，语言集合不变） | 4.3.1 语言矩阵 |
| OQ-10 | 终端：基础 PTY + shell 集成（V1）；tmux 与 GPU 图形协议入 V2；不含录制回放 | FR-G3（V1）、FR-G13/G14（V2） |
| OQ-11 | Agent 默认**产出建议待确认**，不自动落地 | FR-F7、FR-F8 默认值 |
| OQ-12 | **必须溯源**（提示 / 模型 / 工具调用 / 角色）；可信度标记可选 | FR-F9、FR-F27 |
| OQ-13 | opencode-rune **仅作参照 + MIT 代码级复用，不形成运行期依赖** | 3.8 使用纪律 |
| OQ-14 | 角色模型绑定：**静态档位建议 + 手工绑定，不做自动路由** | F.4、FR-F18 |
| OQ-15 | 角色切换上下文：**结构化契约 + 滚动摘要** | FR-F21、FR-F22、NFR-P10 |

### 0.3 v0.5 缺口收口

基于 v0.4 的复查，共发现 17 项未决项与需求缺口：12 项经需求方确认，5 项由工程判断直接决定。

| # | 缺口 | 结论 | 来源 |
| --- | --- | --- | --- |
| G-01 | 编辑器内核自研边界未界定 | 核心自研，局部引入 crate；引入准入规则见 FR-C14 | 确认 |
| G-02 | 国际化与双向文字（RTL）范围未定义 | V1 仅英文 + 简体中文，渲染层预留 bidi | 确认 |
| G-03 | 无障碍（a11y）未列入需求 | V1 接入 rune 的 AccessKit 通道 | 确认 |
| G-04 | 缺少项目级 AI 指令文件约定 | 支持 AGENTS.md 类指令文件 + .harnix/ 目录约定 | 确认 |
| G-05 | MCP 接入形态未定义 | 托管 MCP server 进程 + 工具目录，不做完整 client | 确认 |
| G-06 | 缺少全局搜索能力 | V1 含全文检索 + workspace symbol | 确认 |
| G-07 | 缺少命令系统与键位自定义 | V1 两者都做（命令面板 + 键位映射） | 确认 |
| G-08 | 同一 Server 多客户端并发行为未定义 | 单写多读：一个可写客户端，其余只读旁观 | 确认 |
| G-09 | 配置层级与格式未定义 | 三级：用户 → 项目 → 工作区；JSON/TOML + JSON Schema | 确认 |
| G-10 | SVN 二进制分发方式未定 | 优先内置固定版本，可被用户指向的系统版本覆盖 | 确认 |
| G-11 | IDE 自身更新与分发渠道未定 | 内置自动更新器 | 确认 |
| G-12 | 插件生态起步交付物未定义 | SDK + 文档 + 示例插件（L1 / L2 / L3 各一；v0.19 改为对内示例，对外入 V2） | 确认 |
| G-13 | 协议序列化格式未定案 | protobuf 为控制面主格式；Cap'n Proto 仅作可选优化 | 自定 |
| G-14 | Provider 适配层是否复用现成 Rust 抽象库 | 自研；D13 要求的统一语义层现成库均不满足 | 自定 |
| G-15 | LSP / DAP 客户端实现方式 | 自研（需与调试会话、Agent 上下文打通） | 自定 |
| G-16 | SSH 库选型 | russh 优先（需可控的 channel 多路复用） | 自定 |
| G-17 | 全文检索底层实现 | **V1 只 ripgrep 进程外，自研 trigram 索引入 V2**（D47；v0.6 纯内置、v0.7 双路径、v0.19 单路径三度演化，当前以成本为准） | 自定（v0.19 修订） |

---

## 1. 产品定位

### 1.1 一句话定义

**Harnix** 是**跨平台、插件化、AI 原生的远程开发环境**：以 Rust 实现的无头 IDE Server 为核心，桌面与移动端均为瘦客户端，内置可与调试器、终端、语言服务无缝衔接的多 Agent 协作体系。

### 1.2 为什么是"Server + 客户端"而不是"桌面应用 + 手机版"

这是 D03 带来的最大结构性推论，需要在需求层面明确承认：

- 移动端受限于 iOS/Android/HarmonyOS 的沙箱，无法运行插件宿主、无法 attach 调试器、无法跑 LSP；
- 因此移动端能提供的最高价值是**观察与干预**：看代码、看 diff、看 agent 进展、下指令、审批变更；
- 这些能力全部落在远端，故移动端不需要复制任何 IDE 内核；
- 桌面端同理：为了"在服务器上开发"（GPU 机器、容器、内网），桌面端也需要连到远端 Server；
- **结论**：产品不是"一个 IDE 的多个版本"，而是**一个 IDE 内核 + 多种视图终端**。所有端共享同一套协议、同一套插件、同一套 agent 上下文。

此推论直接决定了第 3 章的架构与第 6 章的里程碑顺序。

### 1.3 目标用户与核心场景

| 优先级 | 用户群 | 核心场景 | 关键能力依赖 |
| --- | --- | --- | --- |
| P0 | 远程/内网开发者 | 通过 SSH 连接 GPU/容器/内网机器开发调试 | SSH 通道、远程 LSP/DAP、Agent 跑远端 |
| P0 | AI 辅助编码重度用户 | 让 agent 读代码、跑测试、改代码、定位 bug | Agent 工具权限、顾问模式、调试衔接 |
| P1 | 多语言团队 | 统一 IDE + 按语言装 LSP/调试器插件 | 插件生态、LSP、Git |
| P1 | 移动办公开发者 | 同网段/VPN 内审阅 diff、批准 agent 操作、查日志（通勤蜂窝场景随正式公网暴露路径入 V1.x，v0.27 收窄） | 瘦客户端协议、agent 事件流、审批流 |
| P2 | 遗留系统维护者 | SVN 仓库、SFTP 设备上的代码 | 可选插件生态 |

### 1.4 范围边界

**范围内**

- 桌面客户端（Windows/Linux/macOS）
- IDE Server（无头，可本地或远端运行）
- 移动端 Web/PWA 客户端（V1；iOS/Android 原生入 V2）
- 编辑器内核、插件宿主、Agent 体系、调试集成、语言服务、版本控制、终端与文件传输
- 首期语言：Rust、Go 第一批（LSP/DAP 优先支持），TypeScript / JavaScript、Python 第二批跟进（v0.23 批次互换，见 4.3.1）

**明确不在范围内（V1）**

| 项 | 原因 | 后续可能 |
| --- | --- | --- |
| 多人实时协同编辑（CRDT） | D19；成本极高且与"单用户远程开发"主线冲突 | 视用户诉求重启评估 |
| 多人共享会话/跟随模式 | 同上 | V2 候选 |
| 账号体系与云同步 | 本产品定位为本地优先工具，账号体系属于另一条产品线 | 与企业版分离 |
| 原生 FTP 客户端 | D21 / OQ-1 已关闭 | 若确有硬需求，以受限插件补 |
| 内核级 SVN 客户端 | SVN 改为第一方插件交付，核心只内置 Git | — |
| HarmonyOS 移动端与 PC 端 | OQ-2；NEXT 不兼容 Linux 应用，需整套 ArkTS 实现 | V2 单独立项，协议层预留 |
| 企业 / 组织级策略下发 | OQ-7；V1 单用户本地配置 | 预留策略下发接口，V2 评估 |
| 终端会话录制与回放 | OQ-10；首期不做 | V2 候选 |
| 云端 IDE / 容器编排 | 属于基础设施产品，不在工具边界内 | 通过 adapter 预留 |

---

### 1.5 命名与标识（v0.23 修订状态，v0.8 立名）

**产品名称：Harnix**

产品名称为 **Harnix**（v0.21 定案：原中文名与原英文名 Lodestar 一并弃用，产品名统一为 Harnix，见 D63）。

代码、配置与二进制标识统一用小写 harnix 形式，行文用 Harnix。本节 harnix 命名空间为空闲实测（2026-12-11 复查，见 1.5.1），原 lodestar 命名空间的占用史实保留在 1.5.1 末尾备查；原中文名仅见于 D48 与既往 changelog 的历史记录。

| 标识 | 取值 |
| --- | --- |
| 产品名称 | Harnix |
| 桌面 / 移动客户端二进制 | harnix / harnix-mobile |
| 无头服务端二进制 | harnixd |
| 项目级配置目录 | .harnix/ |
| crate 前缀 | harnix-（如 harnix-core、harnix-protocol） |
| 事实根 crate | harnix-core（沿用前缀制，见 1.5.1；精确名 harnix 当前空闲，根包是否切换见 1.5.1 结论） |
| crates.io 发布账号 | 登录名 osenberg-x（= GitHub 用户名，既有账号无改名入口）；显示名当前为 lodestar，改名为 harnix 为迁移待办（见 1.5.1/1.5.2） |
| GitHub 组织 | harnix-ide（github.com/harnix 已被现有账号占用，实测 200；组织名用 harnix-ide，待创建；v0.28 重置后无任何现存组织，见 D68） |

**命名原则**：代码、配置与二进制标识符统一使用小写 harnix 形式，保证跨平台文件系统大小写敏感、脚本工具链、URL 与包名的一致性；产品名称统一为 Harnix，无中文名。

**曾备选（v0.8 命名轮次，未采用，已作废）**：金声玉振/Chorus、榫卯/Tenon、格物/Inquiry——该轮次为「中文名+英文名」成对命名，现中文名整体弃用（v0.21），备选同时作废，仅作历史记录。

### 1.5.1 命名占用核验（v0.20 以 Harnix 复查，2026-12-11 实测）

核验方式：crates.io API（带 User-Agent 直查精确名，状态码 404=空闲）、GitHub 用户/组织页 HTTP 状态。本节结论取代 v0.9–v0.11 的 lodestar 时代核验（史实保留在表末行与既往 changelog）。

| 命名空间 | 目标名 | 结果 | 说明 |
| --- | --- | --- | --- |
| crates.io 精确 crate 名 | harnix | **空闲（404）** | 与新名一致，发布前防抢注（见结论 1、5） |
| crates.io 精确 crate 名 | harnix-core / harnix-protocol / harnix-plugin-sdk / harnix-editor 等 harnix-* | **空闲（404，抽测）** | 事实根包仍定 harnix-core（前缀一致，见结论 1） |
| GitHub 用户名 | harnix | **已占用（200）** | 不可用作组织名 |
| GitHub 组织 | harnix-ide（目标，待创建） | **无现存组织（v0.28 重置，D68）**：不存在 lodestar-ide 组织与 lodestar-ide/lodestar 仓库，不做迁移、无可转移对象；harnix-ide 待创建（2026-12-11 实测 404），创建后在此登记仓库地址 |
| 历史（原名 lodestar） | crates.io 精确名 lodestar、github.com/lodestar | **均已占用（v0.9 实测）** | 第三方占用（语义源码索引 crate 等），与本项目无关；改名至 Harnix 后本项目不再受其约束，仅备查 |

**结论与落地约束**

1. **精确名约束解除，但根包仍用 harnix-core。** harnix 精确名当前空闲，不再被迫用后缀名；仍定事实根包为 harnix-core 以保持前缀一致并最小化迁移改动（D57 的 lodestar-core 对应迁移为 harnix-core）。精确名 harnix 的登记随 V2 对外 SDK 首发一并办理（根 crate 或保留名，见 D64），V1 窗口期被抢注的风险接受；根包是否切换精确名于迁移时复核。
2. **统一前缀策略继续。** 全部 crate 使用 harnix-* 前缀；二进制名 harnix/harnixd 与 crate 名解耦照常使用。安装文档仍需提示用户勿误装同名的第三方 crate（历史上为 lodestar，迁移后以 harnix 检索结果为准）。
3. **GitHub 组织用 harnix-ide。** github.com/harnix 已被现有账号占用；v0.28 重置后无现存组织与仓库，不存在迁移对象；新建 harnix-ide 组织与 harnix-ide/harnix 仓库为待办项，见 6.2 与 D68。
4. **发布账号与仓库名分离。** crates.io 登录名仍为 osenberg-x（既有账号无改名入口，见 1.5.2），显示名现为 lodestar、待改为 harnix；GitHub 组织目标为 harnix-ide。两者分属不同命名空间，互不影响。
5. **存在抢占窗口。** harnix 精确名与 harnix-ide 组织名均先到先得、无保留机制。须先分清：crates.io 无「登记占名」机制——不发布含该名的版本，名字就无人占用（crates.io 使用政策为发布即归属、先到先得），故「办理精确名登记」不可执行；本项目按 D64 取舍——接受 V1 窗口期被抢注的风险，不为占名破例发布。迁移首批可执行动作只剩两件：创建 harnix-ide 组织、把 crates.io 显示名改 harnix（登录名锁定不可改，见 1.5.2）。v0.24 修：删「精确名登记」表述，与结论 1 及 D64 对齐。

### 1.5.2 crates.io 用户名规则与 owner 消歧（RFC 3946）

crates.io 已在 [RFC 3946](https://github.com/rust-lang/rfcs/pull/3946)（2026-04-07 提出并实施）中把"crates.io 用户名"与"GitHub 用户名"解耦：**注册时字段预填 GitHub 用户名并提示是否可用，并允许自选未被占用的 crates.io 用户名**；此后也不再随 GitHub 重命名自动同步。**注意：自选仅适用于新注册账号；既有账号没有改名入口（见下方实测结论）。**

**因此 crates.io 的 harnix 用户名槽位本身是空闲的**——它与已存在的 github.com/harnix 是两个互不相干的命名空间。但能否由既有账号占用，取决于该账号是否已固定了登录名（见下方实测）。

用户名合法性（RFC 第 167–183 行）：

| 规则 | 说明 |
| --- | --- |
| 字符集 | 仅 [a-zA-Z0-9]、连字符 -、下划线 _ |
| 起始 | 不能以 - 或 _ 开头 |
| 长度 | ≤ 39 字符 |
| 唯一性 | 忽略大小写、忽略 - 与 _ 差异（hello-there 与 Hello_There 视为同名） |
| 保留名单 | 标准库顶层模块与关键字、Windows 保留文件名等不可注册 |

**实测（2026-12-11）：crates.io 登录名绑定 GitHub 用户名，且既有账号无改名入口**

crates.io API /api/v1/users/osenberg-x 返回：id 439458、创建于 2026-08-28、login=osenberg-x、name=lodestar（当前显示名，改名为 harnix 为迁移待办）、github_username_matches=true。据此确定 crates.io 的两条身份字段：

| 字段 | 来源 | 本项目取值 | 能否单独修改 |
| --- | --- | --- | --- |
| 登录名（login，crates.io 命名空间） | GitHub 用户名 | osenberg-x | **否**——crates.io 设置页无用户名字段；GitHub 用户名又因 github.com/harnix 被他人占用而无法改成 harnix |
| 显示名（name） | GitHub 显示名 | lodestar（当前值，待改 harnix） | **是**——改 GitHub 显示名后退出重登 crates.io 即同步（待办） |

由此修正一条操作规则：

- **对 crate 添加所有者的消歧前缀是 cratesio:osenberg-x**，与品牌改名无关（登录名不随品牌改，显示名改 harnix 后亦然）；原「不是 cratesio:lodestar」的消歧结论不变。
- 本账号 github_username_matches=true，不带名称不一致标记（该标记只会出现在 github.com/harnix 那位同名者身上）。
- 若未来发布账号必须以 harnix 作为 crates.io 登录名，只能新建账号并在注册时自选用户名；既有账号无此路径。

**注册执行状态（2026-12-11 实测终态）**

| 对象 | 目标名 | 实测结果 |
| --- | --- | --- |
| GitHub 组织 | harnix-ide | **未创建（待创建）**：2026-12-11 实测 github.com/harnix-ide 返回 404；v0.28 重置后无现存组织，旧 id 367601858 记录已随 lodestar-ide 一并作废（见 D68），不得引用为现行基线 |
| crates.io 账号显示名 | lodestar（当前） | 已同步为 lodestar（v0.11）；改名为 harnix 为迁移待办 |
| crates.io 账号登录名 | harnix | **未达成**：账号为既有账号（id 439458），登录名锁定 osenberg-x，crates.io 无改名入口 |
| crates.io 账号邮箱 | 必填 | **已设置并验证**：osenberg@qq.com Verified!（资料页复核） |
| crates.io publish token | 发布凭据 | **已创建**：publish-token；scopes = change-owners、crate-owner-invitations、publish-new、publish-update、trusted-publishing、yank；Never used；创建于 2026-12-11；**3 个月后过期**；crates.io 只存哈希，token 值仅创建时显示一次 |
| crates.io 用户名空闲位 | harnix | 存在被抢占风险；既有账号登录名锁定 osenberg-x 无法占用（与原 lodestar 槽位的处境相同） |
| crates.io crate 名（原名） | lodestar | 已被他人占用（语义源码索引与向量检索 crate，111 次下载，未声明许可证），crate 名永久不可回收；本项目已改名 Harnix 不再受其约束，harnix 精确名空闲（见 1.5.1） |

**发布前置条件（2026-12-11 已全部满足）**

- crates.io 账号邮箱：已添加并验证。
- crates.io publish token：已创建（publish-token，3 个月有效期）。
- token 值只在创建时显示一次，crates.io 仅存哈希——需由账号持有者本人保管（本地 cargo login 凭据或口令管理器），不进仓库、不进 CI 明文、不进聊天记录。

**CI 凭据策略（D51）**

首选 **crates.io Trusted Publishing（OIDC）**：由 GitHub Actions 以 OIDC 身份向 crates.io 换取短期发布凭据，CI 不需要长期 token，也就不存在 3 个月轮换问题——这与组织 harnix-ide（待创建，见 D68）正好配套（trusted publisher 按 仓库 + workflow 维度配置，需要仓库先存在）。当前 token 已具备 trusted-publishing scope，可用于在 crates.io 侧登记 trusted publisher。

在 Trusted Publishing 配置完成前，CI 暂用 CARGO_REGISTRY_TOKEN 环境变量注入 publish-token；因该 token 3 个月过期，需建立轮换提醒（见 R36）。

**GitHub 组织与仓库现状（v0.28 更新）**：无现存组织、无远程仓库（D68）；本地项目已按 6.2 新基线初始化，远程组织 harnix-ide 与仓库 harnix-ide/harnix 待创建，创建后把地址与分支保护配置登记回本节。LICENSE 采用 Apache-2.0 逐字原文（D52 许可证部分继续有效，商业化复核见 OQ-4）。

---

## 2. 能力域总览

原始 13 条需求被重组为 7 个能力域，共 100 条功能需求（FR）。

| 能力域 | 覆盖原始需求 | 需求条目数 | 风险等级 |
| --- | --- | --- | --- |
| A. 平台与运行时 | 1（跨平台）、3（高性能） | 15 | 高 |
| B. 插件内核 | 2（万物皆插件） | 13 | 高 |
| C. 编辑器内核 | 5（文件编辑）、8（LSP 跳转）、9（Markdown） | 15 | 高 |
| D. 版本控制 | 6（Git/SVN） | 7 | 中 |
| E. 调试 | 7（调试与 Agent 衔接） | 5 | 中 |
| F. Agent 体系 | 4（任意 provider）、10（顾问/多 Agent/任务流转）、14（角色化模型路由） | 32 | 高 |
| G. 远程与传输 | 11（SSH/终端）、12（远程开发）、13（文件传输） | 13 | 高 |

### 原始需求 → 功能需求映射

| # | 原始需求 | 归属 | FR 编号 | 处理方式 |
| --- | --- | --- | --- | --- |
| 1 | 跨平台 5 端 | A | FR-A1~A16 | 改写：Server + 多端瘦客户端 |
| 2 | 万物皆插件 | B | FR-B1~B13 | 细化：三级运行时 + 能力授权模型 |
| 3 | 高性能 | A | NFR-P1~P11 | 量化：十一项可测基线指标 |
| 4 | Agent 支持任意 provider | F | FR-F1~F4 | 改写：统一语义中间层 |
| 5 | 文件编辑器 | C | FR-C1~C5 | 细化：自研内核 |
| 6 | Git/SVN 管理 | D | FR-D1~D7 | 改写：Git 内置，SVN 插件 |
| 7 | 调试与 Agent 无缝衔接 | E | FR-E1~E5 | 细化：DAP + 受控求值 |
| 8 | LSP 语言跳转 | C | FR-C6~C9 | 细化：Server 侧统一托管 |
| 9 | Markdown 渲染 | C | FR-C10~C12 | 细化：同源渲染器 |
| 10 | 顾问模式/多 Agent/任务流转 | F | FR-F5~F14 | 细化：supervisor 模型 |
| 11 | SSH / 终端 | G | FR-G1~G5 | 细化：单连接多路复用 |
| 12 | SSH 远程 Agent/非 Agent 开发 | G | FR-G6~G8 | 改写：Server 化 |
| 13 | FTP 远程文件访问/传输 | G | FR-G9~G11 | 改写：SFTP/SCP |
| 14 | 角色化模型路由 | F | FR-F17~F26 | 细化：角色注册表 + 四级模型绑定覆盖链（v0.3 新增，D24–D27） |

## 3. 架构总览

### 3.1 系统分层

~~~mermaid
flowchart TB
    subgraph CL["客户端层 Clients"]
        D1["桌面客户端<br/>Rust + rune<br/>Windows / Linux / macOS"]
        M1["移动 Web/PWA 客户端<br/>响应式视图（V1）"]
        M2["原生移动客户端<br/>SwiftUI / Compose（V2）"]
        M3["HarmonyOS 客户端（V2 候选，V1 不交付）<br/>ArkTS / ArkUI"]
    end

    subgraph SRV["IDE Server 层（无头 Rust 进程 harnixd）"]
        BUS["协议层 / 事件总线"]
        WS["工作区与会话"]
        PH["插件宿主"]
        AR["Agent 运行时<br/>Supervisor + 专家池"]
        LSC["LSP 客户端"]
        DBG["DAP 客户端"]
        VC["Git"]
        PTY["PTY / 终端"]
        VFS["VFS 抽象"]
    end

    subgraph INP["同进程"]
        RP["Rust 原生插件"]
        WP["WASM 组件插件"]
    end

    subgraph EXT["宿主进程（Server 拉起并监管）"]
        LSP["语言服务器<br/>rust-analyzer / tsserver / pylsp"]
        DAP["调试适配器<br/>lldb-dap / debugpy / jdwp"]
        EPL["进程外插件<br/>任意语言"]
    end

    D1 --> BUS
    M1 --> BUS
    M2 --> BUS
    M3 --> BUS
    BUS --> WS
    WS --> PH
    WS --> AR
    WS --> LSC
    WS --> DBG
    WS --> VC
    WS --> PTY
    WS --> VFS
    PH --> RP
    PH --> WP
    PH --> EPL
    LSC --> LSP
    DBG --> DAP
    AR --> DBG
    AR --> PTY
    AR --> VFS
~~~

**关键不变量**

1. 客户端不持有业务逻辑。客户端只做"渲染 + 采集输入"，所有语义计算在 Server。**文本输入为显式例外（v0.24）**：IME 组合态（pre-edit、候选窗位置）须由焦点窗口持有，另加视口文档片段缓存与乐观回显，属渲染状态而非业务逻辑；服务端为文档权威，客户端乐观结果待确认后对账、冲突以服务端为准（回滚抖动补偿见 FR-C3 约束）。
2. Server 必须能无头运行（无 GUI 环境可用），这是移动端与远程开发的共同前提。
3. 桌面端可本地模式运行（Server 以子进程方式就近拉起，仍走同一协议），以保证本地延迟与一致性；远程模式则 Server 在远端。
4. 所有跨端交互只有一条协议，不存在"本地路径"与"远程路径"两套实现。
5. **按键路径只做增量（v0.24 写死）**：单次键入在本地链路只允许行级增量布局 + 脏区重绘，禁止全量布局进 NFR-P5 路径；乐观回显先行、异步对账，往返延迟实测归 M-1 第 4 轨，超标先改路径算法再谈数字。

### 3.2 进程模型

| 进程 | 语言 | 生命周期 | 说明 |
| --- | --- | --- | --- |
| harnix（桌面客户端） | Rust + rune | 用户会话 | GUI + 输入；本地模式下以子进程方式就近拉起 Server（与 3.1 不变量 3 一致，仍走同一协议） |
| harnix-mobile | Swift / Kotlin（V2 原生） | 用户会话 | V1 不交付：V1 移动形态为 Web/PWA 响应式客户端（复用同一协议）；原生形态仍为纯视图，无插件、无 LSP、无调试器 |
| harnixd（IDE Server） | Rust | 可独立常驻 | 工作区、插件宿主、Agent、LSP/DAP/VCS/PTY |
| 语言服务器 | 各自原生 | 由 Server 管理 | rust-analyzer、tsserver、pylsp 等 |
| 调试适配器 | 各自原生 | 由 Server 管理 | lldb-dap、debugpy、jdwp 等 |
| 进程外插件 | 任意语言 | 由 Server 监管 | 崩溃不影响 Server；重启策略可配 |

### 3.3 客户端 ↔ Server 协议

- 形态：单条双向长连接 + 多路复用流（参照 LSP base protocol 的帧格式，但 payload 走二进制编码）。
- 帧：Content-Length 头 + 二进制 payload；**控制面统一使用 protobuf**（D40，五端跨语言代码生成成熟度最高），大数据量流可选 Cap'n Proto 作为优化手段。
- 演进：握手交换协议版本区间；protobuf 字段只增不删、废弃号 reserved 不复用、未知字段保留透传；背压用窗口控制，慢消费者降级为快照同步。
- 多路复用语义只在应用层定义一份：本地子进程、TLS、SSH 三种传输共用同一 stream mux，SSH 只作传输（channel 只作承载映射，不再两层各做一套多路复用）。
- 流类型：request/response（控制面）、event（单向推送）、stream（双向，如终端输出、Agent 流式响应、审批请求）。
- 恢复：Server 保持会话状态与事件日志；客户端重连后先取状态快照，再按游标补拉增量事件。
- 认证：本地模式用随机令牌 + 本地端口；远程模式走 SSH 通道或 TLS + 用户令牌。

### 3.4 SSH 作为传输底座

~~~mermaid
sequenceDiagram
    participant C as Harnix Client
    participant SSH as SSH 单连接
    participant D as harnixd（远端）
    C->>SSH: 建立连接（密钥 / 密码 / agent）
    C->>SSH: 开 channel 3 → Server 控制面 RPC
    SSH->>D: 转发
    C->>SSH: 开 channel 0 → PTY 交互
    SSH->>D: 转发
    C->>SSH: 开 channel 1 → sftp 传输
    SSH->>D: 转发
    C->>SSH: 开 channel 2 → TCP 端口转发
    SSH->>D: 转发
~~~

- 单条 SSH 连接承载终端、SFTP、端口转发、Server 控制面，避免多次握手（对应 D11 的 SSH 建连 <2s）；应用层 stream mux 才是语义层，SSH channel 只作传输映射（见 3.3）。
- 已知主机校验（known_hosts）、跳板机（ProxyJump）、SSH agent 转发、密钥管理必须原生支持。
- 连接保活与断线重连：心跳 + 会话保持，重连后复用同一逻辑会话。

### 3.5 插件运行时三层（D05）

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

### 3.6 能力与权限模型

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

### 3.7 技术选型清单

| 领域 | 选型 | 理由 | 风险 |
| --- | --- | --- | --- |
| 桌面 GUI | rune（上游 dev.N 快照，不锁 rev） | GPU 渲染、单 draw call、headless 可驱动 | pre-release 且快更，见 R1 / R16 |
| 参考实现 | opencode-rune（MIT） | client/server 分层、可嵌入 crates、组件与 headless 用法 | 与上游同源，需防"跟随式分叉" |
| 布局/排版 | rune 内置（Taffy / Parley） | 文本质量是编辑器命脉 | 上游绑定 |
| 文本模型 | 自研 rope + 树形数据结构 | 大文件编辑性能 | 算法可借鉴 GPUI（Apache-2.0），需法务确认 |
| 语法高亮 | tree-sitter | 增量解析、多语言统一 | 超大文件需降级 |
| 异步运行时 | tokio | 统一 I/O 与多路复用 | 多线程模型需与 rune 渲染线程协调 |
| 协议序列化 | protobuf（Cap'n Proto 可选） | 跨五端代码生成成熟 | — |
| SSH | russh（D43）+ 自研多路复用 | 需可控的 channel 复用 | 需自研的部分较多，过 M-1 第 3 轨门控（D59） |
| 终端 | portable-pty / wezterm-term + Windows ConPTY | 跨平台 PTY 抽象 | Windows 行为差异 |
| 版本控制 | git2（libgit2）+ 必要时调 CLI | 结构化访问 + 覆盖长尾命令 | libgit2 与 git CLI 行为差异 |
| SVN | 官方 svn CLI 封装；V1 只探测系统 svn 并引导安装、不内置二进制（D37，见 4.4.1） | 全协议覆盖、行为一致、Agent 可直接调用 | 二进制分发风险已由「不内置」消解，余为引导成功率与状态扫描性能，见 R22 |
| LSP / DAP | 自研客户端（D42） | 需与调试会话、Agent 上下文、角色路由打通 | 生态兼容工作量 |
| Provider 适配层 | 自研（D41） | 统一语义层须处理推理内容 / 工具调用 / 流事件差异 | 现成 Rust 抽象库均不满足 D13 |
| 全文检索 | ripgrep 进程外（V1，D47）；自研 trigram 倒排索引入 V2 | ripgrep 保证覆盖率与正确性 | V1 只一个第三方二进制（ripgrep）；V2 索引另行评估，见 R31/R32 |
| 项目级指令 / MCP | Markdown 指令文件 + MCP stdio 客户端 | Agent 生态入口 | 仓库内容注入需过滤，见 NFR-S |
| WASM | wasmtime + Component Model | 沙箱与可移植 | 边界调用开销 |
| Agent 工具协议 | 兼容 MCP | 复用外部工具生态 | MCP 语义与内核能力模型需对齐 |
| 凭据 | OS keychain + 加密文件回退 | 不落明文 | Linux 无 keyring 需降级 |
| Markdown | pulldown-cmark（GFM）+ HTML 消毒 | CommonMark 兼容 + 安全 | 消毒规则需覆盖 XSS 面 |

### 3.8 参考实现：opencode-rune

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
- 摘录代码须落到 Harnix 自己的抽象层之后（能力模型、协议、权限授权），公共 API 不出现上游类型；Agent 执行核心无可摘录物，仍按 D41/D42 自研（见 3.9）。

### 3.9 opencode-rune 复用专项调研：Agent 邻接模块（v0.19 新增，D62）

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

## 4. 功能需求详述

### 4.1 A. 平台与运行时

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-A1 | Windows / Linux / macOS 桌面客户端，基于 rune 提供一致 UI 与交互 | 三平台功能对齐度检查表通过；Windows 须处理 ConPTY、路径、换行、凭据管理器差异 |
| FR-A2 | HarmonyOS 不纳入 V1（OQ-2 已结论） | HarmonyOS 移动与 PC 端均不在 V1 交付范围；V1 移动为 Web/PWA（FR-A3）；HarmonyOS 如需支持另立项目，协议层预留 |
| FR-A3 | 移动客户端：V1 为响应式 Web/PWA（瘦客户端，复用 Server 协议）；原生 iOS/Android 入 V2 | 仅依赖 Server 协议；无插件、无本地调试器；前台长连接同步，弱网降级只读；后台推送不承诺；V1 默认只经同机/端口转发访问、不承诺公网暴露，暴露须 TLS+令牌+CSP 且无第三方脚本，审批须真实浏览器输入事件（`isTrusted`），模式一下禁止持久缓存工作区内容（`no-store`、会话结束清理，见 NFR-S）；V1 移动场景定位为同网段/VPN 内访问，蜂窝通勤场景随正式公网暴露方案入 V1.x（v0.27 三选一取收窄声明） |
| FR-A4 | harnixd 无头 Server，可在无 GUI 环境运行 | 服务器 / 容器 / CI 环境可运行；提供健康检查与就绪探针 |
| FR-A5 | 客户端 ↔ Server 协议：单连接多路复用、断线恢复 | 断网 30s 后重连会话与编辑内容不丢失；事件 at-least-once 投递+幂等应用（单调序号+幂等键去重），验收最终状态一致 |
| FR-A6 | 工作区与状态持久化 | 崩溃后重启可恢复上次会话、打开文件、Agent 任务 |
| FR-A7 | 性能预算在架构层强制 | 每条热路径标注预算；超预算需在代码评审中说明 |
| FR-A8 | 本地可观测性：性能探针、链路追踪、结构化日志 | 任一操作可回溯到具体进程与调用链 |
| FR-A10 | 无障碍：接入 rune 的 AccessKit 通道 | 可聚焦元素可被读屏软件遍历；核心交互元素均有语义标注 |
| FR-A11 | 国际化边界：V1 仅英文 + 简体中文；渲染层预留 bidi | 全部文案走资源表；渲染接口预留双向文本与 RTL 排版参数 |
| FR-A12 | 多客户端连接：单写多读 | 同一 Server 同时只允许一个可写客户端；其余客户端只读旁观并实时同步；写权限可显式交接（长操作）；Agent 写入租约粒度为单次写操作（短操作，毫秒级申请/释放，与写权限交接分开定义），人持有租约期间 Agent 写入排队等待而非失败、排队不丢弃，审批代理写入由写持有者执行，三方记名入审计（v0.23 补粒度） |
| FR-A13 | 更新器：手动检查、下载、签名校验、原子安装、回滚（自动检查可配开） | 更新包必须通过签名校验；失败自动回滚到上一版本；支持禁用与手动检查；灰度与差分为 V2 |
| FR-A14 | 更新签名与发布策略：密钥托管在 CI，客户端只验签 | 客户端二进制中不含任何发布决策逻辑；**渠道灰度入 V2**（V1 单渠道手动更新） |
| FR-A15 | CI 工作流：fmt / clippy / test 三个 job | 每次 push 与 PR 触发；clippy 以 -D warnings 视为失败；本地可用同名三条命令复现；v0.27 补 AI 开发验证策略：文本模型与行映射、协议编解码、权限/沙箱裁决三组件必须有 proptest 不变量测试，另以 cargo-fuzz 做 nightly 模糊测试（不进 PR 必需检查） |
| FR-A16 | 必需状态检查：main 的 fmt / clippy / test 全部为合并门禁 | 状态检查未通过时 PR 不可合并；新增 crate 后 job 必须覆盖 workspace 全量 |

**约束**

- 桌面端在 Linux 上须处理 Wayland / X11 差异；rune 已知在 Wayland 拖放、layer-shell、全局快捷键上不完整（见 R1）。
- 移动端 V1 为 Web/PWA 一套响应式视图（D03）；原生两端入 V2 时重复劳动不可避免，届时需在协议层提供"视图表述"抽象，使移动端 UI 尽量由服务端下发的视图描述驱动，而非逐端硬编码业务逻辑。
- 单写多读（FR-A12）：只读客户端仍需接收完整事件流与文件变更推送；写权限交接必须显式操作并广播给全部客户端。
- 自动更新（FR-A13）：更新过程不得破坏正在运行的会话与未提交改动；更新失败必须可回滚到上一版本。
- 无障碍（FR-A10）：走 rune 的 AccessKit 通道，控件语义标注需在 UI 层统一实现，不允许各插件自行实现。
- 编号约定：FR-A9 为历史跳号，不回填（保持既有引用稳定）；本域新增 FR 自 FR-A17 起编号。

### 4.2 B. 插件内核

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-B1 | 支持 L1 / L2 / L3 三层插件运行时（V1 仅对内）；L2/L3 实现与跑通时点移至 dogfood 之后（v0.27，M1 只做 L1） | L1 至少 1 个第一方内部插件跑通端到端（M1 出口）；L2/L3 各 1 个跑通于 M2.5 后、M3 前补齐；第三方 L1 dylib 入 V2 |
| FR-B2 | 插件清单（manifest）：能力声明、兼容版本、依赖 | 缺失或越权声明时拒绝加载并给出可读原因 |
| FR-B3 | 权限授予 / 撤销 / 审计 | 授权弹窗粒度到"能力 × 作用域"；撤销后立即失效 |
| FR-B4 | 插件生命周期与崩溃隔离 | L3 插件崩溃不影响 Server；按策略自动重启或熔断 |
| FR-B5 | L1 插件版本矩阵 | IDE 升级时明确列出需重编译的插件清单 |
| FR-B6 | 内核 API 语义化版本 + 兼容窗口（兼容承诺推迟至 1.0） | 1.0 前只要求破坏性变更附迁移说明；1.0 后至少兼容前两个次版本 |
| FR-B7 | L3 插件协议：二进制优先，JSON-RPC 兼容 | 协议一致性测试套件通过 |
| FR-B8 | 插件分发与信任链（签名）——V1 接口预留（内部插件校验），对外信任链 V2 实装（见 D39/6.1） | V1：接口与内部校验在位；V2：未签名/被篡改插件拒绝加载 |
| FR-B9 | 插件可 headless 测试 | 插件可在无 GUI 环境跑单元 / 集成测试，CI 可执行 |
| FR-B10 | 命令系统：插件可注册命令，命令面板可搜索与执行 | 命令注册表可见、可搜索、带快捷键与菜单归属 |
| FR-B11 | 键位映射与用户自定义 | 键位可改绑并持久化；冲突检测并给出提示 |
| FR-B12 | 配置体系三级：用户 → 项目 → 工作区 | 后者覆盖前者；全部走 JSON Schema 校验，非法配置给出精确报错位置 |
| FR-B13 | 插件 SDK 与示例插件交付（V1 只对内） | 内部 SDK 覆盖 L1/L2/L3 内部开发，随附内部示例插件与开发文档；对外 SDK 与市场入 V2 |

**约束**

- "万物皆插件"在本产品中的准确含义是：**所有业务能力（编辑器、Git、终端、调试、Agent、语言服务）均为插件，宿主只提供进程管理、协议、渲染与权限裁决**。宿主本身不含任何业务逻辑。
- 宿主最小职责清单（不可插件化的部分）：窗口与生命周期、渲染循环、进程监管、协议编解码、权限裁决、凭据存储、工作区标识。
- L1 插件必须声明其在热路径上的调用频次预期，宿主对超预期调用做限流告警。
- 命令是插件与宿主的统一交互入口：插件能力通过命令注册表暴露，命令面板与键位映射是其前台（FR-B10 / FR-B11）。
- 第三方依赖准入：仅允许引入纯数据结构 / 算法类 crate，禁止引入含渲染、IO 或共享状态的 crate（与 FR-C14 同源约束）。
- crate 发布纪律（D64）：V1 全部 workspace crate 在 Cargo.toml 声明 publish = false，禁止误发到 crates.io；仅 V2 对外 SDK 门面 crate 例外，走 Trusted Publishing（D51，启用时重新签发凭据）。
- 插件 SDK 在 V1 只对内（内部 SDK + 内部示例，FR-B13/D39）；对外 SDK 与市场入 V2，先稳内核 API 再对外承诺。

### 4.3 C. 编辑器内核

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-C1 | 文本模型：rope、增量解析、大文件分块加载 | 100MB 单文件打开 <2s，不阻塞 UI |
| FR-C2 | 视口虚拟化渲染 | 10 万行文件滚动稳定 60fps（D11） |
| FR-C3 | 输入系统：IME 组合输入、多光标（基础）、括号匹配与补全；宏录制入 V2（与 6.1 一致，v0.23 修） | 中 / 日 / 韩输入法组合态下无光标跳动与吞字（与 M1 中日韩测试集统一，v0.27 修）；组合态全程在客户端、仅提交后文本同步，乐观回显与服务端确认冲突时以服务端为准并回滚无可见跳字 |
| FR-C4 | 语法高亮（tree-sitter，增量） | 编辑延迟不因高亮增加而劣化；超阈值自动降级 |
| FR-C5 | 文件树、多标签、工作区模型 | 与远程 / 本地工作区语义一致 |
| FR-C6 | LSP 客户端在 Server 侧托管 | 同一语言多项目共享一个语言服务器实例 |
| FR-C7 | 定义跳转 / 引用 / 重命名 / 悬停 | 跳转延迟 P95 <300ms（本地 Server） |
| FR-C8 | 诊断与代码动作 | 诊断与代码文本联动，终端 / 编辑器共享 |
| FR-C9 | 语言服务器生命周期管理（启动、崩溃重启、超时） | 崩溃自动重启且不阻塞编辑器 |
| FR-C10 | Markdown 渲染与预览 | CommonMark + GFM（表格、任务列表、代码块） |
| FR-C11 | 同源 Markdown 渲染：聊天、diff 说明、注释共用渲染器 | 三处渲染结果一致（同一渲染管线） |
| FR-C12 | 渲染安全：HTML 消毒、外链策略、图片策略 | 恶意 Markdown 不执行脚本；外链默认新窗口 + 无 referrer |
| FR-C13 | 全局搜索：全文检索 + workspace symbol | workspace symbol 复用 LSP；全文检索结果可定位到行列、支持正则与大小写敏感选项 |
| FR-C14 | 编辑器内核自研边界与依赖准入规则 | 核心（文本模型、增量布局、IME、渲染）自研；仅允许引入纯数据结构 / 算法类 crate，禁止引入含渲染、IO 或共享状态的 crate |
| FR-C15 | 全文检索实现路径（D47）：V1 只 ripgrep 进程外；自研 trigram 索引入 V2 | ripgrep 结果可定位到行列；.gitignore 语义、文件类型判定、大小写敏感均可配置；V2 索引建成后两路一致性回归再启用 |

**约束**

- 编辑器内核实现与宿主 UI 解耦：内核只暴露"文档模型 + 渲染指令"，允许未来替换渲染后端（见 R2 缓解措施）。
- Markdown 渲染器与 Agent 消息渲染共用同一实现，避免出现"提示注入绕过渲染"。
- 全文检索 V1 **只 ripgrep 进程外**（保证正确性与覆盖率，D47/FR-C15）；自研 trigram 倒排索引入 V2，届时再实现 .gitignore 与忽略规则语义、大小写与文件类型判定。
- ripgrep 不可用时降级为目录遍历扫描并在 UI 明示；V2 索引届时为增量更新，由文件系统事件驱动、节流重建受影响倒排项。
- V2 自研索引建成后两路结果必须可互相校验：质量回归集需对同一批查询比对自研索引与 ripgrep 的命中差异（R32）；V1 不建此回归集。
- 编辑器内核只以自有数据类型对外暴露，第三方 crate 不得出现在公共 API 签名中（FR-C14）。
- 渲染层预留 bidi 能力（FR-A11）：文本整形与排版接口接受双向参数，V1 不实现 RTL 但改动成本控制在一层。
- **输入状态归属（v0.24）**：客户端持有 IME 组合态 + 视口片段缓存（默认视口上下各 2 屏，入配置）+ 乐观回显；撤销/重做栈以服务端为权威，客户端回滚按逆操作重放；本地模式子进程往返通常 <1ms，瓶颈在布局算法不在网络（见 3.1 不变量 5）。平台 IME 桥与字段级组合态归 rune 上游 rune-edit（经 rune 依赖获得，见 3.9 增补），编辑器组合态对标其 Ime/Clause/DisplayMap 语义实现、对接成本由 M-1 第 1 轨验证；rune-edit 字段模型不作编辑器文档模型。

**4.3.1 首期语言支持矩阵（OQ-9）**

| 语言 | 优先级/批次 | 语法高亮 | 语言服务器 | 调试适配器 |
| --- | --- | --- | --- | --- |
| Rust | **第一批（优先）** | tree-sitter | rust-analyzer | lldb-dap |
| Go | **第一批（优先）** | tree-sitter | gopls | dlv（DAP 模式） |
| TypeScript / JavaScript | 第二批跟进 | tree-sitter | tsserver / vtsls | node --inspect |
| Python | 第二批跟进 | tree-sitter | pylsp / pyright | debugpy |

语言服务器与调试适配器均由 Server 侧托管与监管；新增语言以插件形式扩展，不修改内核。v0.23 批次互换（Rust/Go 先于 TS/Python）：理由为 Harnix 自身 dogfood 开发栈即 Rust（M2.5 立即可用 RA），且 Go 远程开发属 P0 用户群；代价须明示——rust-analyzer 的 build script/过程宏执行面随第一批提前进入（纳入 D65 执行面枚举与 M-1 第 5 轨），TS/Python 的 LSP/DAP 相应递延至 M3。

### 4.4 D. 版本控制

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-D1 | Git 状态、差异、历史（内置） | 大仓状态刷新不阻塞 UI；采用后台增量刷新 |
| FR-D2 | 分支、提交、stash、push / pull（凭据与代理配置） | 代理、SSH key、HTTPS 凭据三类均可用 |
| FR-D3 | 合并冲突三向视图 | 与 agent 产生的补丁共用同一 diff 引擎 |
| FR-D4 | 大仓库性能 | 10 万文件仓库状态刷新 <3s（后台） |
| FR-D5 | SVN 由第一方自研并以插件形式交付；实现路径定为**命令行封装**（4.4.1 定案；v0.27 整体入 V2，本条作 V2 规格保留） | 插件可用 FR-D6 的最小功能集；插件缺失时核心功能不受影响，UI 有明确引导 |
| FR-D6 | SVN V1 最小功能集：checkout / update / status / diff / log / commit / revert / resolve / info / ls / add / delete / move | merge 与 externals 不在 V1；状态刷新后台化，不阻塞 UI |
| FR-D7 | SVN 插件以 CLI 后端实现，输出解析仅使用 --xml | 禁止解析本地化的人类可读输出；解析失败必须显式报错而非猜测 |

**约束**

- D18 / OQ-3：SVN 不进核心，但由第一方自研并以插件交付；核心 VCS 抽象必须允许插件注册新的版本控制系统。
- SVN 实现路径已于 v0.4 定案（4.4.1）：**V1 走命令行封装，只探测系统 svn 并引导安装、不内置二进制（v0.19 修订）**，插件内以 SvnBackend 抽象隔离，为 V2 的原生实现保留替换点。
- Git 凭据交给系统凭据管理器，不进 Server 明文存储。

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

### 4.5 E. 调试

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-E1 | DAP 客户端（Server 侧） | 至少支持 launch / attach、断点、栈帧、作用域、变量 |
| FR-E2 | 调试器适配：LLDB、GDB / JDB、Python、Node 等 | 以插件形式提供；核心内置通用 DAP 客户端 |
| FR-E3 | 调试视图：断点、调用栈、变量、线程 | 断点状态实时同步到编辑器行号槽 |
| FR-E4 | Agent 调试衔接（V2）：读取栈帧/变量 + 受控求值；V1 仅通用 DAP 客户端供人工使用 | 求值仅允许只读表达式（变量读取、属性访问、纯求值无副作用）；测试函数执行走 proc.exec 沙箱通道；越权请求被拒并审计 |
| FR-E5 | 调试会话 ↔ Agent 上下文关联（V2 衔接） | V1 仅供人工调试（通用 DAP 客户端）；V2 时 agent 可引用当前调试会话作为上下文源，人工可随时接管 |

**约束**

- 调试事件流需可被 agent 订阅（而非轮询）。
- 受控求值白名单只允许只读目标：局部变量读取、属性访问、无副作用纯表达式；禁止任意表达式执行、内存写入与调用项目测试函数（测试执行走 proc.exec 沙箱通道，断网策略内）。

### 4.6 F. Agent 体系

#### F.1 Provider 抽象层

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-F1 | 统一语义中间层：消息、内容块、工具调用、推理内容、用量、流事件 | 所有 provider 映射到同一组类型；上层无 provider 分支代码 |
| FR-F2 | 适配器（V1 两类）：OpenAI 兼容层、Anthropic 原生；本地端点与国内预置清单走兼容层；Gemini 原生与其余原生适配入 V2 | 两类适配器通过同一一致性测试套件；预置清单达标口径=兼容层跑通套件（见 F.1 分层） |
| FR-F3 | 能力协商与降级：工具调用、视觉、推理内容、缓存、系统提示 | 不支持的特性被显式降级并在 UI 提示，不静默丢失 |
| FR-F4 | 凭据与出网：远端 keyring 加密隔离；无出网时客户端代理 | 密钥不出现在日志 / 配置文件 / 崩溃转储；断网场景有明确降级路径 |

**统一语义层的必备差异点（不可回避）**

- **推理内容**：部分厂商返回 reasoning / thinking 字段，部分不返回 → 需保留原始块而非丢弃。
- **工具调用**：并行调用、部分失败、工具结果回填格式各家不同 → 统一为有序 tool_call / tool_result 序列。
- **流式**：SSE 事件名与增量块结构不同 → 统一为 stream_delta 事件族。
- **多模态**：图片 / 音视频的 part 类型与大小限制不同 → 统一 part 抽象 + provider 级约束校验。
- **用量与计费**：字段名与含义不同 → 统一 usage 结构，保留原始字段供对账。

**预置 provider 清单（OQ-6）**

| 类别 | provider | 接入方式 |
| --- | --- | --- |
| 国内一等公民 | DeepSeek、Qwen（通义）、GLM（智谱）、Kimi（月之暗面）、MiniMax、豆包 | V1 全部走 OpenAI 兼容层预置配置；原生适配入 V2 逐家评估 |
| 国际 | OpenAI、Anthropic | OpenAI 走兼容层、Anthropic 原生适配（V1）；Gemini 原生入 V2 |
| 本地 | Ollama、vLLM、LM Studio 等 OpenAI 兼容端点 | OpenAI 兼容层；配合 D14 的客户端代理回退 |

"预置"指开箱即用：凭据在首次使用时按需录入系统 keyring，而非打包时内置。出端范围按工作区数据模式（D60），默认模式一不出客户环境；遥测数据仅留在本地。预置清单分两档表述：已通过 nightly 真实端点回归的标“已验证”，其余标“兼容层预期可用”，不得以跑通套件冒充已验证（见 F.2 同步，v0.23 补）。

**Provider 运行时韧性（v0.19 新增）**：错误按三分类处理——可重试（网络抖动、5xx）、限流（429，遵 Retry-After）、不可重试（4xx 语义错误）；可重试用指数退避+抖动并设总超时；结构化输出为协商能力位（不支持时显式降级纯文本并在 UI 提示，承接 FR-F3）；prompt caching 为能力位，缓存命中/失效语义按 provider 标注，不假设全厂商一致；并发上限与任务预算联动熔断；用量对账以统一 usage 加原始字段（上文差异点）比对 provider 账单，差异超阈值告警。真实模型回归与录制 fixture 分开：fixture 进 PR 门禁，真实回归 nightly 手动触发、不进 PR 必需检查。

#### F.2 Agent 运行时与权限

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-F5 | Agent 运行时：工具注册、调用循环、取消与超时、角色切换 | 单次任务可被用户随时中止；角色切换不丢工具与权限上下文 |
| FR-F6 | 统一权限模型：能力 × 作用域，不按角色分级 | 顾问与执行模式的可执行操作集合完全一致，差异仅在结果落地方式 |
| FR-F7 | 顾问模式：产出建议与补丁，由人工确认后落地 | 顾问可在默认沙箱内实际运行命令验证建议（D16）；结果默认不自动写入 |
| FR-F8 | 执行模式：产出即落地（高危操作仍需审批） | 与 FR-F7 共用同一套工具与权限实现，不做两套 |
| FR-F9 | 审批与审计：人工确认、审计流水（防篡改，D61） | 审计记录含：主体、角色、动作、参数、结果、耗时；本地 append-only+序号哈希链，篡改任一历史条目可检测；JSONL 导出，保留轮转 90 天或大小上限先到；每 1000 条或会话结束时把链头摘要签名存入 OS keychain 做 checkpoint（序号哈希链单独检不出尾部截断，checkpoint 存到链外才使尾删可检测）；v0.24 补痕迹保护（D67）：写入前脱敏（已知密钥模式+用户自定义规则，明文不落日志、留 HMAC 指纹供关联检索）、at-rest 加密、JSONL 导出须二次确认并写入导出人/时间水印头 |
| FR-F10 | Supervisor + 专家 Agent 池，按角色派发（V2；V1 单 agent） | V2 时 supervisor 唯一裁决任务归属、角色选择、预算与冲突；V1 不做派发 |
| FR-F11 | 任务模型与流转协议（类型化交接，V2 流转） | V1 单 agent 信封仅作任务记录：角色/模型字段为审计记录而非配置源（配置以 D26 覆盖链为准）；V2 时 A 的产物可被 B 结构化消费 |
| FR-F12 | 上下文预算管理（V2 多角色按角色分账与共享黑板） | V1 单 agent 仅任务级预算：超限主动裁剪并记录，不静默截断；V2 每角色独立核算 |
| FR-F13 | Agent 驱动 IDE UI 做端到端验收 | agent 可无头渲染 UI、读元素树并断言；ui.act 默认关闭仅测试启用，脚本化输入带来源标记不得用于审批/授权确认（须真实输入事件），ui.act 与 proc.exec/fs.write 组合触发额外审批 |
| FR-F14 | Agent 会话持久化与恢复 | Server 重启后任务状态可恢复或明确标记为已中断 |
| FR-F15 | 命令执行沙箱模型（v0.19，替代黑名单制）：默认沙箱执行，proc.exec 按命令类显式授予 | 沙箱策略随进程树继承（管道/子 shell/xargs/env 不越界）；黑名单五族仅作兜底层、命中即拒并审计；不可逆动作硬阻断；沙箱建立失败第一档默认拒绝、第二档外层隔离+显式风险接受才放行（不得混称 fail-closed，见 D65 v0.24）；读拒绝清单与环境变量清洗、执行面枚举见 D65，构建通路与凭据代理见 D66 |
| FR-F16 | 新命令类授予：首次使用某命令类时发起授予申请（作用域+期限+可撤销） | 用户拒绝后记入拒绝类清单不再申请；授予、拒绝、撤销全部入审计；v0.24 补：授予以模板画像为单位（见 F.2 第 11 条）、单任务申请预算上限入配置、拒绝原因可读化、画像与过期绑定 |

**命令权限模型（v0.19 修订，替代 v0.2 黑名单制）**

D16 修订为六层模型「默认沙箱+显式授予+不可逆硬阻断+分级审批+黑名单兜底+快照审计」，设计点如下（原「黑名单制」作为主模型的表述废止）：

1. **默认沙箱**：Agent 命令默认在工作区沙箱内执行——文件写限工作区与白名单临时目录，默认无网络出网（provider 走单独通道），子进程数与资源有上限；进程树的全部后代继承同一策略，管道、子 shell、xargs、env 均不越界。顾问在沙箱内实际运行命令验证建议，不需要放宽到宿主 shell。v0.23 补（D65）：沙箱同时限制读——拒绝清单默认含 `~/.ssh`、`~/.aws`、系统凭据库、`.harnix/` 下凭据类文件（精确到文件：`.harnix/credentials*`、`.harnix/secrets/`、keychain 回退加密文件；`settings.json`、角色定义、`mcp.json` 非密配置照常可读，密值由 harnixd 运行时注入不落盘明文）、CI 配置等路径（对标 Claude Code 沙箱 denyRead 与 Cursor ignored 文件不可读）；子进程环境变量默认清洗（provider 密钥、云凭据不继承，仅显式传递）；沙箱建立失败两档降级（v0.24 统一 D65/R43，删除含混表述）：第一档（默认）拒绝执行 proc.exec；第二档仅当服务端确认处于容器/VM 外层隔离时，经显式风险接受（逐次确认、入审计、默认关闭）才放行——第二档是有人批准的无沙箱放行，不得与 fail-closed 混称（对标 Codex 容器内降级，不学个别实现原生 Windows 无沙箱放行） |
2. **显式授予**：proc.exec 按命令类授予（可执行名+子命令语义+危险参数类，由策略表维护，如构建/测试命令类、Git 只读命令类），带工作区作用域、可撤销、可设过期。原 FR-F16 逐模式确认废止，改为类级申请，避免参数级白名单膨胀。
3. **不可逆硬阻断**：rm -rf 系统路径、写系统目录、mkfs/dd 写块设备、sudo/su 提权、修改凭据存储与 SSH authorized_keys、受保护分支 force push、丢弃未提交改动的 reset --hard、向外外发代码或密钥——默认拒绝，审批通道亦不放行，须由用户在终端手动执行。
4. **可逆动作分级审批**：保留 D22 中「影响仓库历史、越界写工作区外、工作区内不可逆（如批量删除工作区文件）」三类触发审批；审批与授予可叠加。
5. **黑名单兜底**：原五族黑名单（磁盘破坏、系统级操作、提权与账号、供应链与外发、不可逆仓库操作）保留为附加防线，命中即拒并审计；其 fail-open 缺口由沙箱限界与快照承接，不再作主模型。解释器类命令（python -c、find -delete、git filter-branch、curl 下载后执行、base64 管道、shell 别名/函数、env 注入）按命令类归入 proc.exec 受沙箱约束，漏判后果限于工作区且可回滚。
6. **快照兜底**：每次 Agent 来源写入前自动做增量快照，覆盖 proc.exec、fs.write 类工具与插件代写（v0.23 扩覆盖面，原仅 proc.exec）；机制二选一须在 M-1 第 5 轨定案并写回本节——git 影子提交（成本低、只覆盖跟踪文件）或内容寻址存储（覆盖 ignored 文件但成本高）；`target/`、`node_modules` 等构建产物默认排除并在 UI 明示“排除项删除不可回滚”；保留份数与空间上限入配置，给快照路径单独 P95 耗时预算（待 M-1 第 5 轨实测定值），回滚须用户显式操作并入审计；授予、拒绝、阻断、审批、回滚全量审计（FR-F9）。**快照位置（v0.24，D67）**：快照存沙箱可写根之外（harnixd 数据目录）、由沙箱外进程于写入开始前完成，沙箱内进程对其只读——在根内则一条删除即连回滚点一起清掉；快照失败阻断本次写入并提示，不降级裸写；快照内容与审计同策略加密（可能含 .env 密钥）。
7. **ui.act 联动**：脚本化输入事件带来源标记，不得用于审批与授权确认（须真实输入事件）；ui.act 与 proc.exec/fs.write 组合使用触发额外审批（见 NFR-S）。
8. **执行面枚举（v0.23，D65）**：Agent 可触发的执行面逐面定性，不止 proc.exec——Agent 驱动的终端 PTY 工具进同一沙箱（人的手打终端除外）；MCP server 子进程按 FR-F31 在沙箱配置下由 harnixd 拉起；L3 插件代 Agent 执行受 NFR-S 默认无写/无网/无子进程约束；语言服务器在工作区信任建立前不由项目配置拉起（对标 Zed trusted worktree），rust-analyzer 的 build script 与过程宏、gopls 的包加载在执行模式下的处置（同沙箱/禁用/限定模式）由 M-1 第 5 轨逐面定案，未定案前不得默认放行。工作区信任继承（v0.27）：信任按工作区根授予并记忆；Agent 在根内新建子目录（含 git clone）继承根信任，但继承档只允许读 + 沙箱内构建，项目配置的 LSP/MCP 拉起仍须按目录人工确认一次（确认后记忆）——兼避任务卡死与「clone 自我授信」。
9. **裁决优先级（v0.23）**：不可逆硬阻断 > deny 规则 > ask（审批/授予申请）> allow/已有授予 > 沙箱内默认放行；授予不得豁免硬阻断，allow 不得覆盖 deny（对标 Claude Code deny→ask→allow 固定序；OpenCode 最后匹配优先不采纳，因其可被后置宽松规则意外覆盖 deny）。
10. **构建通路与凭据代理（v0.24，D66）**：build/test/install 命令类在授予后经本地网络代理访问包注册表白名单（static.crates.io、registry.npmjs.org、pypi.org、proxy.golang.org 等）并把审计/限流置于代理；构建缓存经环境键（CARGO_HOME、npm_config_cache、GOCACHE、GOMODCACHE、PIP_CACHE_DIR 等）重定向至 harnixd 托管缓存根（在工作区外、仅沙箱按画像可写），冷启动由代理预热；v0.27 补预热缝隙：cargo 把 $CARGO_HOME/config.toml 当配置源（rustc-wrapper/runner 在此），预热进程不得以宿主身份读取缓存根内配置——预热用独立只读缓存快照或显式空配置覆盖，缓存根内 config.toml 视为不可信输入在读取前重置（包内容有校验和、配置文件没有，此为唯一缝隙面）；ssh-agent 套接字仅在已批准的 git/注册表操作期间挂载，操作结束即收回。git push/fetch 与注册表认证不放行密钥文件：由凭据代理在审批令牌校验后代为认证，SSH 只暴露 ssh-agent 签名套接字（读拒绝清单对 ~/.ssh 保持不变）。
11. **授予闭环（v0.24）**：预置授予模板（只读探索、构建联网、测试临时目录、凭据操作四画像）一次批准覆盖一类；单任务授予申请设预算上限（默认值入配置，超限即停下问人，不许 Agent 无限重试或把 EPERM 抛给用户）；拒绝必须翻译为可读原因 + 所需画像名（如「需访问 static.crates.io 下载依赖，建议批准构建联网画像」）。
12. **人执行触发器（v0.24）**：执行面还包括「Agent 写入、人（或其 shell/构建工具）执行」一类——任何被构建系统/VCS/运行时读取的文件都是触发器（`.git/hooks/`、`.git/config` 执行类键如 core.fsmonitor/core.sshCommand、`core.hooksPath` 指向目录、`.gitattributes` filter/textconv 驱动、`.cargo/config.toml` 的 rustc-wrapper/runner、package.json scripts、Makefile、`.envrc`、`.github/workflows/` 等）。缓解三层：Agent 对 .git/hooks 与 .git/config 执行类键只读、harnixd 代跑 git 时显式覆盖危险配置键；diff 审查把触发器文件单独分组默认展开并警告；NFR-S 明文「沙箱不覆盖人执行路径」为接受的残余风险（沙箱 OS 强制对信任边界内的人无效，枚举清单不冒充全覆盖）。

**"顾问模式"的语义重定义**

原设计中"顾问"意味着更低的命令权限。修订后顾问与干活模型同权限，差别只在**结果是否自动落地**：顾问产出建议与补丁供人工采纳，干活模型直接落地。因此不再需要维护两套工具实现或两套权限配置，只在"落地动作"这一步分叉。

**受控求值不受本修订影响**：D15 的调试求值白名单是 DAP 层面的能力边界，与命令执行无关，仍然保留。

#### F.3 多 Agent 协同

~~~mermaid
flowchart LR
    U["用户意图 / 审批"] --> S["Supervisor<br/>唯一裁决者"]
    S -->|"designer · 模型 M1"| D["变更计划"]
    S -->|"implementer · 模型 M2"| I["落地补丁"]
    S -->|"diagnoser · 模型 M3"| G["缺陷报告"]
    S -->|"fixer · 模型 M4"| X["修复补丁"]
    S -->|"reviewer · 模型 M5"| R["评审结论"]
    D -->|"结构化变更计划"| I
    G -->|"结构化缺陷报告"| X
    I --> BB["共享黑板 / 产物库"]
    X --> BB
    BB --> R
    R --> S
    S --> OUT["用户 / 落地"]
~~~

- **图示口径（v0.19）**：上图画派生独立实例形态（V2）；V1 默认形态为同一 agent 内分阶段切换（FR-F21），且单 agent 先行（见 6.1）。
- **任务信封（Task Envelope）**：意图、输入引用、约束、预算（token / 时间 / 费用）、产出类型、验收标准、失败回退策略。
- **交接协议**：上下游以结构化产物交换（符号地图、补丁、测试报告、缺陷列表），禁止仅用自然语言摘要转述。
- **冲突裁决**：同一文件被多 agent 写入时，由 supervisor 串行化 + 冲突检测；无法自动合并则升级人工。
- **预算**：每个任务有独立预算上限，supervisor 负责分配与回收，超限降级或终止。

#### F.4 角色与模型路由

**预置角色**（v0.19：V1 仅作配置模板——定义、提示词与模型绑定可配，但不做 supervisor 派发；派生独立实例入 V2）

| 角色 | 职责 | 典型产出 | 模型档位建议 |
| --- | --- | --- | --- |
| designer | 需求澄清与设计方案 | 变更计划（文件 / 符号 / 签名 / 影响面 / 验收标准） | 强推理、长上下文 |
| implementer | 按方案落地代码 | 补丁 + 变更说明 | 强编码、工具调用可靠 |
| diagnoser | 排查问题、定位根因 | 缺陷报告（复现步骤 / 证据 / 根因假设） | 强推理 + 可读调试会话 |
| fixer | 执行修复 | 补丁 + 回归验证结果 | 强编码 |
| reviewer | 审查产出 | 评审结论（缺陷清单 / 通过 / 打回） | 强推理、可读 diff |

角色可由插件注册扩展（如 security-auditor、perf-profiler、doc-writer），预置五类不是白名单。

**模型绑定覆盖链（D26）**

| 层级 | 作用 | 优先级 |
| --- | --- | --- |
| 全局默认 | 用户级默认模型 | 最低 |
| 角色绑定 | 角色注册表内为每个角色指定模型（仅默认值） | 覆盖全局 |
| 项目覆盖 | 仓库级配置文件中的模型覆盖（仓库所有者显式政策） | 覆盖角色绑定（默认值） |
| 任务级临时覆盖 | 本次任务或本次调用显式指定 | 最高 |

未命中则回退全局默认。角色未绑定模型时回退全局默认（v0.23 定案，与 D26/FR-F19 一致；“继承发起方当前模型”仅保留给 V2 派生独立实例，属 OpenCode 原始语境，V1 单 agent 不适用）。

**角色与权限正交（D25）**

角色只决定"做什么、用哪个模型"，不决定"能做什么"；权限仍由 D16 的统一能力模型裁决。这是刻意偏离 OpenCode 的"角色携带 permission"设计——理由见 3.8 对照表。

**角色切换的两种形态**

| 形态 | 上下文 | 适用 | 代价 |
| --- | --- | --- | --- |
| 同 agent 分阶段切换（默认） | 连续，上下文不丢 | 顺序型流程（design → implement → review） | 模型差异造成的意图损耗，靠结构化交接契约补偿 |
| 派生独立 agent 实例 | 隔离，互不可见 | 需并行或强隔离（diagnose 与 implement 并行） | 成本更高，上下文需重新喂入 |

**配对角色的交接契约**

designer → implementer、diagnoser → fixer 是两组配对角色，必须以结构化契约交接，否则跨模型意图会失真：

- **变更计划**（designer → implementer）：涉及文件与符号清单、函数签名与类型、影响面与依赖、执行顺序、验收标准、明确不做的事。
- **缺陷报告**（diagnoser → fixer）：复现步骤、证据（栈帧 / 日志 / 断言）、根因假设与置信度、候选修复点、回归风险。

契约是结构化数据而非散文。supervisor 负责校验完整性，字段缺失即打回，不允许"补全式"猜测。

**review 的上下文边界**

reviewer 默认只接收：需求描述、设计方案、待审 diff、相关验收标准；不接收执行者的自辩与过程叙述。模型是否与实现者相同由用户配置（D27 不做强制），系统在绑定相同时给出一次软提示。

**成本与失败降级**

- 每个角色独立预算（token / 时间 / 费用），并支持单次调用步数上限（对标 OpenCode 的 steps）。
- 一次任务不必启用全部角色；supervisor 按任务类型只启用必要角色，未启用的角色不消耗预算。
- 角色绑定的模型不可用（配额耗尽 / 限流 / 下线）时按新覆盖链回退：项目覆盖 → 角色备用模型 → 全局默认；全部失败则该阶段挂起并上报，**不静默换用弱模型**。

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-F17 | 角色注册表：预置五类角色 + 插件可注册新角色 | 新增角色无需改内核；角色定义含描述、职责提示词、默认模型、参数、适用任务类型 |
| FR-F18 | 角色可绑定任意 provider 的任意模型 | 绑定值为 provider/model-id，与 FR-F2 适配器兼容 |
| FR-F19 | 模型绑定四级覆盖链：全局 → 角色（默认值）→ 项目 → 任务级 | 后者覆盖前者；项目为仓库所有者显式政策，压过角色模板默认；未命中回退全局默认 |
| FR-F20 | 角色-模型能力匹配校验 | 角色所需能力（工具调用 / 长上下文 / 视觉 / diff 读取）与模型能力比对，不匹配时警告并允许继续 |
| FR-F21 | 角色切换两种形态：同 agent 分阶段换模型（默认，V1 单 agent 形态）/ 派生独立实例（V2） | 默认路径上下文连续；派生实例可并行且上下文隔离 |
| FR-F22 | 配对角色结构化交接契约（变更计划 / 缺陷报告，V2） | V2 时契约字段缺失由 supervisor 打回，不允许散文式转述；V1 单 agent 不适用 |
| FR-F23 | review 上下文边界 | V1 为配置模板：reviewer 仅见需求、方案、diff、验收标准，不见执行者自辩（校验逻辑随 supervisor 入 V2） |
| FR-F24 | 角色级预算与步数上限 | V2 多角色每角色独立核算、supervisor 只启用必要角色；V1 单 agent 仅任务级预算与步数上限（FR-F12） |
| FR-F25 | 角色模型不可用时的回退链 | 任务级指定 → 项目覆盖 → 角色备用模型 → 全局默认；全失败则挂起上报 |
| FR-F26 | review 与 implement 同模型时的一次性软提示 | 仅提示不阻断，用户可永久忽略 |
| FR-F27 | 溯源：每次 Agent 改动可追溯到提示、模型、工具调用与角色（OQ-12） | 溯源记录随变更持久化并可回放；可信度标记为可选呈现 |
| FR-F28 | 项目级 AI 指令文件：AGENTS.md 类约定 + .harnix/ 目录（D31） | 指令文件按目录层级叠加注入；优先级可配置；.harnix/ 可承载角色定义、局部工具与 MCP 配置 |
| FR-F29 | MCP 接入：托管 MCP server 进程 + 工具目录（D32） | Server 进程由 harnixd 拉起与监管；暴露的工具按能力模型授权；不实现 resources / prompts / sampling |
| FR-F30 | 指令文件文件名兼容：AGENTS.md 为主 + 可配置额外文件名列表（D45） | 配置项可声明额外文件名（如 CLAUDE.md）；多个文件按固定优先级合并，优先级可配 |
| FR-F31 | MCP server 信任模型：不做内置推荐清单，来源锁定+显式信任+能力声明+运行时监管（v0.19 修订，取消签名强制） | 官方不背书任何第三方 server；lockfile 锁定包名/版本/完整性哈希，首次启用须用户显式确认（展示启动命令与能力声明），签名通过者可简化确认；运行时默认无网络、文件按能力授予、可熔断审计 |
| FR-F32 | 拒绝后闭环（v0.24 新增）：沙箱拒绝 → 可读原因 → 画像升级申请 → 重试 | 拒绝回显含缺失通路类型与建议画像名（非裸错误码）；单任务升级申请次数上限入配置（默认建议 5 次，超限停问人）；模板批准一次覆盖同类后续命令，画像带过期 |

#### F.5 项目级上下文与外部工具

**项目级 AI 指令文件（D31）**

- **约定**：仓库根或任意子目录可放置 AGENTS.md（文件名可配置），内容为 Markdown，自然语言描述项目约定、架构、构建命令与代码风格。
- **文件名兼容（D45 / FR-F30）**：主文件名为 AGENTS.md；用户可在配置中声明额外文件名列表（如 CLAUDE.md、.cursorrules），命中时一并读取。多文件按固定优先级合并（AGENTS.md 优先），优先级可配。
- **注入**：按当前文件路径由近及远叠加进 system prompt，层级越近权重越高；用户可在配置中覆盖或整体关闭。
- **.harnix/ 目录**：项目内可放角色定义（.harnix/agents/*.md）、局部 MCP 配置（.harnix/mcp.json）、项目级设置（.harnix/settings.json）。
- **安全**：指令文件属于仓库内容，注入前须经与用户输入相同的过滤；其本身不携带任何能力授权（FR-F28 / FR-B3）。

**MCP 接入（D32）**

- **形态**：harnixd 负责拉起、监管、重启 MCP server 进程，通过 stdio 与其通信，并把 server 暴露的工具注册进工具目录。
- **权限**：MCP 工具不自动获得能力，按能力模型逐项授权（FR-F29 / FR-B3）；每个 server 需声明其请求的能力。
- **范围**：V1 只实现 tools 能力；resources / prompts / sampling 不做。
- **信任（D46 / FR-F31，v0.19 修订）**：官方不维护内置推荐清单，也不为任何第三方 server 背书。MCP server 等同第三方插件，以来源锁定（lockfile 完整性哈希）+用户显式信任+能力声明逐项授权+运行时监管（默认无网络、文件按能力、可熔断审计）为启用条件；签名通过可简化确认，未签名不禁止但确认更强。

### 4.7 G. 远程与传输

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-G1 | SSH 客户端：密钥、密码、agent 转发、known_hosts、跳板机 | 主机密钥变更时拒绝连接并给出明确提示 |
| FR-G2 | 单连接多路复用（PTY / SFTP / 转发 / 控制面） | 打开 4 类通道不产生额外握手 |
| FR-G3 | 终端：本地与远端 PTY，Windows 用 ConPTY | 交互式程序（TUI、vim、top）可用；退格 / 宽字符 / 颜色正确 |
| FR-G4 | 端口转发：本地 / 远端双向 | 可用于调试器连接本地客户端（DAP 场景常见） |
| FR-G5 | 凭据管理：SSH 密钥、密码、令牌的安全存储与使用 | 不落明文；可按主机隔离 |
| FR-G6 | 远程工作区：Server 在远端，客户端仅视图 | 与本地模式功能对齐（除本地专属能力） |
| FR-G7 | 非 Agent 的远程开发（纯人工路径） | 关闭 Agent 后，远程开发体验不降级 |
| FR-G8 | 断线重连与会话保持 | 弱网 / 切网场景下会话不中断，重连后可继续 |
| FR-G9 | SFTP：浏览、上传、下载、目录同步 | 大文件传输可取消、可续传 |
| FR-G10 | SCP / 批量传输 | 支持批量与排除规则 |
| FR-G11 | 传输可靠性：校验、失败重试、幂等 | 传输失败不产生半截文件 |
| FR-G13 | tmux 集成（V2，OQ-10 v0.19 定案）：会话创建 / 附着 / 列表 / 窗口管理 | 会话由 Server 侧维护，客户端断线不杀会话（V2 验收，不进 V1） |
| FR-G14 | GPU 图形协议支持（V2，kitty graphics 协议，OQ-10 v0.19 定案） | 终端内可渲染图片与图形，供 Agent 输出可视化使用（V2 验收，不进 V1） |

**约束**

- D21（v0.2）确认 V1 不支持 FTP，传输能力仅 SFTP / SCP。若后续出现嵌入式固件升级等硬需求，以受限插件形式单独提供，不进入核心默认路径。
- tmux 与 GPU 图形协议属终端内核增强，**入 V2**（OQ-10 v0.19 定案，不再「可裁剪」）：届时 tmux 会话由 Server 侧维护以支持断线保持；GPU 图形协议仅影响终端渲染层，不改远端协议。V1 终端只做 PTY+shell 集成（FR-G3）。
- 远程场景下 Agent 与人类操作共享同一套权限体系与审计流水。
- 编号约定：FR-G12 为历史跳号，不回填（保持既有引用稳定）；本域新增 FR 自 FR-G15 起编号。

## 5. 非功能需求

### 5.1 性能（NFR-P）

| 编号 | 指标 | 目标 | 测量口径 |
| --- | --- | --- | --- |
| NFR-P1 | 冷启动 | <1.5s | 进程启动 → 首个可交互帧（本地空工作区，着色器缓存命中后口径） |
| NFR-P2 | 大文件渲染 | 10 万行稳定 60fps | 连续滚动，无掉帧尖峰 |
| NFR-P3 | 空闲内存 | 本体<600MB（不含外部子进程） | 打开 3 目录/20 万行代码稳态，计桌面客户端+harnixd；LSP/DAP 等外部子进程单独计量并在 UI 展示 |
| NFR-P4 | SSH 建连 | <2s | 点击连接 → 可交互 |
| NFR-P5 | 键入延迟 | P95 <16ms | 输入到字符呈现（含高亮） |
| NFR-P6 | LSP 跳转 | P95 <300ms | 本地 Server，缓存命中 |
| NFR-P7 | Agent 首 token | <2s（不含模型排队） | 从提交到首个流式增量 |
| NFR-P8 | 大仓状态刷新 | <3s（后台） | 10 万文件仓库 |
| NFR-P9 | 插件冷加载 | L3 <500ms，L2 <100ms | 单独测量，区分编译与加载 |
| NFR-P10 | 角色切换开销 | 额外延迟 <1s（不含模型首 token） | 切换只重放结构化契约与滚动摘要，不重放全量上下文 |
| NFR-P11 | 全文搜索响应 | ripgrep 路径 P95<1s（10 万行仓库）；自研索引路径入 V2 后另定 | V1 只测 ripgrep 路径；V2 索引命中目标待索引建成后定 |

性能目标在 M-1 spike 后复核的范围为 NFR-P1/P2/P3/P5/P6/P11（v0.24 补 P6/P11：M2 出口以 P6/P11 验收，无原型值不得进验收；P6/P11 在 M-1a 以轨道原型测值、M2 入口无原型则复核定稿）（此前为目标值非承诺值，不进出口标准）；量测改 nightly 专用基准机+阈值告警，PR 只跑冒烟（见 6 章 M-1）。在此之前控退化靠基准趋势记录，不靠 PR 硬卡 60fps。

### 5.2 安全（NFR-S）

- 插件沙箱：L2 / L3 插件默认无文件系统写、无网络、无子进程；权限按需授予。
- 凭据：仅存于系统 keychain（macOS Keychain / Windows Credential Manager / Linux Secret Service），无 keyring 时降级为用户口令派生的加密文件。
- 数据出端：按工作区三模式（D60）——模式一本地/私有端点（默认，不出客户环境）、模式二客户端代理（转发清单 UI 明示并入审计）、模式三云端直连（显式开启并留痕出端清单，含路径与哈希）；默认最严，模式切换入审计。
- 审计：Agent 工具调用、权限授予、终端命令、文件写入全部留痕；本地 append-only 事件日志带序号哈希链（篡改可检测），JSONL 导出，保留轮转（90 天或大小上限先到）（D61）。
- 供应链：V1 只对第一方二进制（harnixd、桌面端、更新包）签名校验，第三方插件签名信任链入 V2（FR-B8 接口预留）；更新通道校验签名（v0.24 析清与 FR-B8 的口径）。
- Agent 权限：统一能力模型，不按模式分级；fs.write / proc.exec 等能力需显式授予。
- 命令模型：默认沙箱执行+按命令类授予；不可逆动作硬阻断（审批不放行）；黑名单五族仅作兜底层，命中即拒绝并审计（D16 v0.19）。
- 远程：SSH 主机密钥强校验；禁止静默降级到明文。
- MCP server 与第三方插件同级：来源锁定+显式信任后按能力逐项授权；运行时默认无网络、文件按能力、可熔断审计（D46 v0.19）。
- 项目级指令文件（AGENTS.md 类）视为仓库内容，注入前须经与用户输入相同的过滤，且不携带任何能力授权。
- ui.act：默认关闭仅测试启用；审批与授权确认只认真实输入事件，脚本化输入带来源标记不得用于确认类操作；与 proc.exec/fs.write 组合需额外审批；ui.inspect 对凭据视图掩码。
- Web/PWA 客户端（v0.23）：默认同机/端口转发访问、不承诺公网暴露；暴露须 TLS+令牌+CSP、无第三方脚本；审批须真实输入事件（浏览器 `isTrusted` 区分合成事件）；数据模式一下禁止持久缓存（`no-store` + 会话结束清理 service worker 缓存），或将用户设备明示纳入“客户环境”定义，二者必选其一并入文案。
- 沙箱读边界与环境清洗（D65）：读拒绝清单（`~/.ssh`、系统凭据库、`.harnix/credentials*`、`.harnix/secrets/`、keychain 回退加密文件、CI 配置等，精确到文件类）+ 子进程环境变量清洗（密钥不继承，仅显式注入缓存与代理变量）；执行面枚举见 F.2 第 8/12 条。
- 审计链 checkpoint（D61 v0.23）：链头摘要定期签名存 OS keychain，使尾部截断可检测（序号哈希链本身检不出尾删）。
- 网络出口（v0.24，D66）：沙箱进程默认无直连出网，仅经 harnixd 本地代理按画像放行（provider 通道独立、包注册表白名单仅授予 build/test/install 画像）；代理负责域名校验、限流与审计，禁止画像外直连。
- 凭据代理（v0.24）：git 推送/拉取与注册表认证由 harnixd 在审批令牌通过后代为执行，SSH 仅经 ssh-agent 套接字签名；沙箱内永不出现私钥与令牌明文。
- 审批令牌绑定（v0.24，D67）：令牌 = HMAC(规范化动作哈希，会话密钥)，覆盖命令行/cwd/环境差异/写入目标与内容哈希；执行前重算比对，不一致拒绝并审计（与 isTrusted 并行：isTrusted 证真人、令牌证同一件事）。
- 快照与审计痕迹（v0.24，D67）：快照存沙箱可写根外、写前完成、失败阻断写入、内容加密；审计写入前脱敏（留 HMAC 指纹）、at-rest 加密、导出二次确认 + 水印头。
- 终端输出面（v0.24）：V1 终端默认关闭 OSC 52（剪贴板转义）输出，防止无网沙箱经终端外带数据；查询类转义按白名单放行。
- 人执行残余风险（v0.24）：沙箱不覆盖「Agent 写文件、人执行」路径（git hooks/config、构建配置、.envrc、shell rc 等执行触发器，见 F.2 第 12 条）；缓解为 Agent 写限制 + diff 强制高亮 + 工作区信任门控，此残余风险明文接受、不以枚举清单冒充全覆盖。
- 自动更新包必须签名校验；更新通道需支持回滚到上一版本。
- 贡献合规：仓库公开收外部 PR，贡献者须 DCO（Signed-off-by），CI 检查（见 6.2 待办）。

### 5.3 可靠性（NFR-R）

- Server 崩溃后重启，工作区文件不得丢失（所有写入走原子替换）。
- 插件崩溃隔离；语言服务器崩溃自动重启；终端断连不影响编辑器。
- 传输失败不留半成品文件（临时文件 + 原子 rename）。
- Agent 任务中断后可恢复或明确标记中断。

### 5.4 兼容性（NFR-C）

- 平台矩阵：见第 6 章里程碑出口标准。
- Provider 兼容：两类适配器（V1：OpenAI 兼容层 + Anthropic 原生）+ 一致性测试套件 + 真实模型回归清单（v0.23 修“四类”为 V1 口径）。
- 协议兼容：LSP / DAP 版本协商；插件 API 兼容窗口。

### 5.5 可观测性（NFR-O）

- 每个 IDE 操作可追溯到 Server 侧调用链；Agent 任务可回放完整步骤。
- 性能探针按路径采集；本地可查看，不强制上传。

---

## 6. 里程碑与出口标准

不含任何工期估计（v0.25 删除全部周数/人月/人日表述；团队现状 1 人 + AI 开发，见 OQ-5 修订）；只以「顺序 + 出口标准」定义可交付性，不承诺交付日期。M-1（v0.19 新增）置于 M0 之前（v0.24 拆分见下表 M-1a/M-1b）：Track 0 对照原型 + rune、编辑器内核、SSH、协议、沙箱五轨门控，不定 NFR 数字之外的承诺，过门槛或确认降级路线后才进 M0；沙箱轨（M-1b）结论决定 M4a 能否开工，不阻塞 M0–M3。

| 里程碑 | 主题 | 关键交付物 | 出口标准（可测） |
| --- | --- | --- | --- |
| M-1a | 技术验证（第一段，D59/D67；不估周数） | **Track 0 对照原型（判据预注册）**：测量开始前先冻结判据表（能力清单逐项「可达/需变通/不可达」+ 远程键入延迟分档 + 触发 D01 重审的条件；判据表结构预注册为能力清单（PTY、diff 视图、LSP 跳转、文件监视、终端输出流）逐项三档结论（可达/需变通/不可达）+ 远程键入延迟分档；D01 no-go 分支预写：转向「VS Code 扩展 + harnixd」时协议/Agent/沙箱/审计章节保留，插件宿主/编辑器内核/rune 适配层作废（v0.27）），再测 VS Code Remote-SSH + 最小 Agent 扩展，与第 1–4 轨数据共同写入 D01 ADR（无预注册判据不启动测量；判据草案见 `docs/spikes/M-1a-preregistration.md`，确认冻结后启动测量）；**第 1 轨** rune+rune-edit IME 对接（编辑器组合态原型 + 字段级 IME 在搜索/命令面板等界面控件直接可用性，见 3.9 增补）；对接成本阈值预注册：若需在自研 rope 上复制 DisplayMap 级逻辑（等于重写组合态-展示映射）即触发回退评估——回退 A：编辑器视口内直接复用 TextEdit 模型 + 大文件分块外挂；回退 B：触发 R2 降指标；二选一在 M-1a 内定案（v0.27）。**第 2 轨** 自研 rope/编辑器内核——本轨是**产品可行性闸门**而非纯降级开关：M-1 启动前冻结全规格目标与判据（见 R2 修订（v0.32）与 docs/spikes/track2-large-file-rendering-research.md：不设文件与行数上限降级，IME 不降），no-go 时按预注册判据判停研或再设计，不许会后现编；**第 3 轨** russh；**第 4 轨** protobuf（含本地模式单次键入往返延迟与乐观回显路径必测，不只是吞吐）；含 opencode-rune 解耦评估子任务（D62/3.9） | Track 0 + 第 1–4 轨裁决落定；D01 ADR 以预注册判据 + 对照数据定案；NFR-P1/P2/P3/P5/P6/P11 复核后定稿，此前不冻结；第 2 轨已按全规格冻结（不设降级上限，见 docs/spikes/ 预注册 v1.0 与大文件渲染调研） |
| M-1b | 沙箱轨道（第二段，D65/D66；不估周数，在 M0 之后、M4a 之前完成） | **第 5 轨** 沙箱三平台机制（Linux Landlock 文件 + seccomp/本地代理管网络 / macOS Seatbelt 与 Virtualization 备选 / Windows AppContainer 与受限令牌分开选型）、两档降级 UX、构建画像+缓存重定向+凭据代理原型、读拒绝+环境清洗、执行面逐面处置（含人执行触发器）、快照机制与位置选型 | 出口分两层：**机制演示层**——三平台各自演示写限工作区、读 ~/.ssh 被拒、画像外网络被拒、机制不可用时默认拒绝（第一档）；**集成演示层**——冷缓存 cargo build 在默认构建画像下成功。集成层失败不推翻机制结论、只阻塞 M4a 开工；机制层任一平台演示不齐则该平台 Agent 能力按第一档封顶并入风险册（v0.27 拆分） |
| M0 | 架构地基（瘦身版） | Rust workspace 与首个 crate harnix-core、CI 工作流文件（v0.28 本地重初始化，见 D68）、harnixd 最小无头进程、协议 v1 hello 链路、rune 适配层接入 | 桌面壳可启动并连接 Server；一帧请求/响应互通（原「三层运行时骨架」移 M1） |
| M1 | 编辑器内核与交互骨架 | 文本模型、语法高亮、视口虚拟化、IME、多光标、文件树、L1 插件运行时骨架（L2/L3 移至 dogfood 之后，见 FR-B1 v0.27）、命令注册表与面板、键位映射、AccessKit 通道、双语资源表 | 100MB 打开<2s；IME 中日韩测试集在 Win/macOS 通过（Linux 跟进项明示）；读屏可遍历核心元素；L1 内部插件跑通一个；**能用本编辑器（含 IME）编辑 Harnix 自身源码**（dogfood 体验提前点，不需要 LSP） |
| M2 | 开发基础能力 | LSP 客户端（Rust/Go 第一批，v0.23 互换；rust-analyzer/gopls 的执行面处置随第一批进入，见 D65）、Git 面板与操作、本地终端、Markdown 渲染、ripgrep 全文检索+workspace symbol、三级配置体系 | NFR-P6/P11（ripgrep 口径）达标；LSP 跳转可用；搜索可定位行列；Git 提交/差异可用 |
| M2.5 | 内部 dogfood | 用 Harnix 开发 Harnix（本地编辑+LSP+终端+Git） | 持续自用，阻塞级缺陷清零（以真实使用记录覆盖完整开发任务为准，不设周数下限，v0.25 删时长口径） |
| M3 | 远程化 | SSH 客户端、单连接多路复用、SFTP、端口转发、断线重连、LSP 第二批（TS/JS、Python） | NFR-P4 达标；4 类通道复用单连接；断网重连会话不丢 |
| M4a | 单 Agent 顾问模式首发线（v0.23 拆分） | Provider 两类适配器（兼容层+Anthropic 原生）、沙箱命令模型（D16/D65）、顾问模式、审批基础与防篡改审计（含 checkpoint）、任务溯源、项目指令文件 | 顾问模式在默认构建画像下冷缓存跑通构建与测试命令（cargo build/test 类），越界用例效果受限（python -c 类无画像外网络、`~/.ssh` 读取被拒、人执行触发器写入在 diff 中被高亮）；审计篡改与尾部截断可检测、日志无明文密钥样本；**V1.0 首发线 = M1–M3 + M4a**，顾问模式可独立对外发布 |
| M4b | 执行模式与生态跟进（V1.x） | 执行模式、完整审批流、MCP 托管、Web/PWA 移动端审批、手动验签更新 | 执行模式端到端可用；Web 端可审阅与审批（真实输入事件）；更新验签+回滚可用 |
| V1 收尾 | 通用调试与对内生态 | DAP 通用客户端（人工调试，四语言适配）、内部插件 SDK 文档 | DAP 断点/栈帧/变量可用；内部插件按文档可开发 |

**依赖关系与顺序（v0.19 重排，v0.23 修，v0.24 再修）**：M-1a（Track 0+第 1–4 轨）→ M0 → M1 → M2 → M2.5 → M3 → M4a（V1.0 首发）→ M4b（V1.x）串行主线（1 人 + AI 单线推进，不预设人力并行），M-1b（沙箱第 5 轨）在 M0 之后、M4a 之前完成、为 M4a 入口把关；**兜底线 = M1–M3 且 dogfood 通过（无 Agent，M2.5 验收口径）**，Agent（M4a）是首发线增值不是前提，依赖链风险由此隔离；LSP 第二批（TS/JS、Python）与通用 DAP 可插空推进但不阻塞主线。原 M5（supervisor 与调试衔接）、M6（原生移动与对外生态）整体入 V2 候选，V1 收尾以 M4a/M4b 与可选的通用 DAP 为限（见 6.1）。

**继续/转向判据（预注册，v0.27 补）**：M2 结束时若 dogfood 无法替代现有编辑器完成一日真实工作 → 冻结 LSP 第二批与 DAP，全部资源转向编辑器手感；M4a 结束时若顾问模式在真实任务上的采纳率明显低于基线（基线值于 M4a 入口冻结）→ Agent 收缩为解释/补全，执行模式无限期推迟；任意时点若连续两个里程碑只还架构债、不产生可感知改进 → 转向「VS Code 扩展 + harnixd」形态（Track 0 原型即该路线起点，转向成本已由 spike 摊薄）。

### 6.1 按开发规模（1 人 + AI）的 V1 / V2 裁剪建议

OQ-5 现状为 1 人 + AI 开发、零既有代码资产（v0.25 修订）。v0.19 按 V1-lite 定案重排本表：V1 只保「本地编辑+SSH 远程+单 Agent」主链，其余广度入 V2；每项只许 V1/V2 一值，不留「可裁剪」中间态。

| 能力 | V1 | V2 | 说明 |
| --- | --- | --- | --- |
| 桌面客户端（Win / Linux / macOS） | V1（Win/macOS 先，Linux 跟进） | — | V1 核心交付物 |
| IDE Server（无头） | 完整 | — | 一切能力的前提 |
| 编辑器内核（文本模型 / 高亮 / 虚拟化 / IME） | 基础能力 | 高级编辑特性（宏、批量多光标、动画折叠等） | IME 与虚拟化是底线，不可裁 |
| 命令系统、命令面板、键位映射 | 完整 | 高级键位绑定与宏录制 | 插件生态的前提（D34） |
| 无障碍（AccessKit 通道） | 接入 | 更完整的语义标注与测试矩阵 | 上游已支持，早做成本低（D30） |
| 国际化 | 英文 + 简体中文 | 更多语言与 RTL | 渲染层已预留 bidi（D29） |
| 全局搜索 | ripgrep 全文检索（V1）+ workspace symbol | 自研 trigram 索引、跨仓库索引、语义搜索 | 单路径保正确性（D47 v0.19） |
| 三级配置体系 | 用户 / 项目 / 工作区 | 组织级策略下发 | 与 OQ-7 一致（D36） |
| 项目级指令文件 + MCP 托管 | 完整 | 完整 MCP client（resources / prompts / sampling） | Agent 生态入口（D31 / D32） |
| 插件 SDK + 示例 | 内部 SDK + 内部示例（仅对内） | 对外 SDK、插件市场与组织级签名分发 | 先稳内核 API（D39 v0.19） |
| 自动更新器 | 内置手动更新（验签+原子替换+回滚），落地里程碑 M4b（V1.x，首发后跟进） | 渠道灰度与差分包 | 灰度入 V2（D44 v0.19）；v0.24 注：与 M4a 首发线关系（自动更新不进首发关键路径） |
| 插件运行时 L1 / L2 | L1 完整（M1）；L2 于 dogfood 后实现（M2.5 后、M3 前） | — | 内部能力；热路径禁 L2/L3 约束不变（v0.27 后置 L2） |
| 插件运行时 L3（进程外二进制协议） | 最小实现（dogfood 后落地，v0.27） | 完整 SDK、插件市场、签名分发 | 生态是 V2 重点 |
| LSP（Rust、Go 第一批优先；TS/JS、Python 第二批） | 四语言分两批（Rust/Go 先，TS/JS、Python 跟进，v0.23 批次互换） | 其他语言 | 新语言以插件扩展；RA 过程宏执行面随第一批进入（D65） |
| 调试 DAP | 可选尾巴：通用 DAP 客户端先行（人工调试，第一批语言适配；终端 lldb/gdb 可长期替代过渡，v0.27 定案） | 四语言全适配、Agent 调试衔接、更多调试器 | 衔接随多 Agent 入 V2 |
| Git | 完整 | — | 核心只内置 Git |
| SVN 插件 | —（整体入 V2，v0.27 定案：P2 用户群对 dogfood 零价值，不等告急） | 命令行封装最小集（FR-D6），只探测系统 svn 并引导安装；merge / externals / 属性 / 分支等完整特性、内置二进制 | 路径见 4.4.1（D37 v0.19）；FR-D5–D7 条文保留作 V2 规格 |
| 终端 | PTY + shell 集成 | tmux 集成、GPU 图形协议 | OQ-10 v0.19 定案入 V2（不再可裁剪） |
| SSH / 远程 | 单连接多路复用 | 跳板机矩阵、批量主机管理 | — |
| SFTP / SCP | 基础传输 | 目录同步差异合并 | — |
| Agent：provider 层 + 单 agent + 顾问模式 | 完整 | — | 差异化核心，优先级最高 |
| Agent：角色化模型路由 | 五类角色配置模板 + 手工绑定（不做派发） | supervisor 派发、自动路由、角色级成本优化 | D24–D27；D26 v0.19 调序 |
| Agent：多 agent supervisor | 不做（V1 单 agent） | 串行派发基础版、并行调度、冲突自动合并 | R19 成本与并发风险 |
| Agent：调试衔接 | 不做（V1 仅人工 DAP） | 完整衔接、自动化回归闭环 | 随 supervisor 入 V2 |
| 移动端 | Web/PWA 瘦客户端（审阅、审批、查看 Agent 进展） | 原生 iOS/Android、本地编辑、本地 LSP | D03 v0.19；HarmonyOS 仍独立立项 |
| HarmonyOS | 不做 | 独立立项 | OQ-2 |
| 企业 / 组织级策略下发 | 不做 | 完整 | OQ-7 |
| 可商业化签名与分发 | 接口预留 | 完整签名体系 | OQ-4 |

**推进顺序建议**（v0.25 修订：1 人 + AI 单线串行，不做工期估计、不预设并行人力）：M-1a → M0 → M1 → M2 → M2.5 → M3 → M4a（V1.0 首发线）→ M4b；M-1b 插入 M0 之后、M4a 之前。Agent 相关（M4a/M4b）排在基础能力之后，因为 Agent 依赖文件系统、终端、LSP、调试四类工具的稳定接口。原 M5/M6 表述作废（已入 V2，见 6.1）。

**已提前砍定（v0.27，不等告急）**：SVN 插件整体入 V2、通用 DAP 降为可选尾巴（见上表）。后备砍单（真正告急时依次启用）：① LSP 第二批（TS/JS、Python）——推迟不阻塞主链（Rust/Go 第一批属 dogfood 主链，不在此列）；② Web 公网暴露路径——本就只在 V1.x（见 FR-A3 收窄声明）；③ L3 完整 SDK 与市场——已在 V2。

### 6.2 本地基线（v0.28 重初始化，D68；取代 v0.13 外部基线）

v0.28 起本节以本地工作区实态为准。**不存在 `lodestar-ide/lodestar` 仓库，不存在任何 GitHub 组织、团队、ruleset 或 CODEOWNERS 基线**；旧组织 id、旧 CI 运行号、旧分支保护配置等一律作废，不再引用。GitHub 组织 `harnix-ide` 与仓库 `harnix-ide/harnix` 为待创建目标（见 1.5.1），建成后把真实地址、默认分支与保护配置回填本节。

**GitHub 与 crates.io（当前状态）**

| 项 | 值 |
| --- | --- |
| GitHub 组织 | **不存在（待创建）**：目标名 `harnix-ide` 已实测空闲（2026-12-11，404），创建后登记到 1.5.1 |
| GitHub 仓库 | **不存在（待创建）**：目标 `harnix-ide/harnix`（Public，默认分支 main）；创建后推送本地 `main` |
| 本地仓库 | 本地工作区已按本节文件基线初始化（git，默认分支 main）；远程创建前本地即唯一事实源 |
| crates.io 账号 | 个人账号不变：登录名 `osenberg-x`、显示名待改 `harnix`（见 1.5.2）；与组织/仓库无关 |
| crates.io 凭据 | V1 零发布（D64），全部 crate `publish = false`；旧静态 publish-token 不续期，V2 对外发布时按 D51 重新签发并走 Trusted Publishing |

**仓库文件基线（本地已初始化）**

| 路径 | 说明 |
| --- | --- |
| `Cargo.toml` | workspace 根清单（resolver 3、edition 2024、`rust-version = "1.100"`、`workspace.lints` 含 `unsafe_code = forbid` 与 Cargo lint `unused_dependencies`） |
| `Cargo.lock` | 锁定 workspace 依赖（骨架阶段无外部依赖，本地构建生成） |
| `rust-toolchain.toml` | 锁定 Rust 1.100.1 + rustfmt / clippy 组件（D57 修订，v0.29） |
| `crates/harnix-core/Cargo.toml` | 首个 crate 清单（`publish = false`，D64） |
| `crates/harnix-core/src/lib.rs` | 文档模型基元：字节偏移 ↔（行，UTF-16 列）映射（`LineMap` / `TextPosition`），含 5 个单测及 1 个 proptest 不变量测试（FR-A15） |
| `docs/requirements.md` | 本文档（D58） |
| `docs/spikes/M-1a-preregistration.md` | M-1a 预注册判据：Track 0–4 与 NFR 测量口径（已冻结 v1.0，2026-12-11） |
| `docs/spikes/track2-large-file-rendering-research.md` | 大文件渲染成熟方案调研（第 2 轨设计要求的依据，不设上限） |
| `experiments/m1a/corpus_gen.py` | M-1a 确定性语料生成器（参数已冻结，语料文件不入仓） |
| `README.md` | 产品定位、架构、仓库结构、标识符表与文档索引 |
| `LICENSE` | Apache-2.0 逐字原文（附录版权行为 Copyright 2026 The Harnix Authors） |
| `NOTICE` | 第三方归属说明；当前无随包分发的第三方二进制，老条目随远程基线一并作废 |
| `.github/workflows/ci.yml` | fmt / clippy / test 三个 job（clippy 带 `-D warnings`，concurrency 按 ref 取消旧运行），与本地三条命令同名同口径 |
| `CONTRIBUTING.md` | DCO（Signed-off-by）要求与本地验证命令（6.2 旧待办 5 已落地） |
| `vendor/licenses/Apache-2.0.txt` | Apache-2.0 逐字原文（NOTICE 引用） |

**尚未建立（建仓时按此清单补齐，不得跳过）**

*分支保护（目标配置，建仓后以 ruleset `protect main` 落地）*

| 项 | 目标配置 |
| --- | --- |
| 目标分支 | 默认分支（main），Include: Default |
| 强制 PR | 开启，必需审批数 = 1 |
| 失效审批 | 新提交时自动撤销旧审批 |
| 最近一次可审阅提交 | 要求针对最新推送的审批 |
| 会话解决 | 合并前必须解决所有讨论 |
| 生命周期 | 禁止创建 / 更新 / 删除目标分支，禁止 force push |
| 代码所有者评审 | 启用（`require_code_owner_review = true`）；CODEOWNERS 须指向公开可见且有 write 权限的团队 |
| 绕过列表 | 所有者个人账号（Always allow），保证单人项目可自合；外部贡献者仍受 1 审批约束（D53） |
| 状态检查 | 建仓后把 fmt / clippy / test 设为必需状态检查（context 与 job 名一致，见 R40）；在此之前仅工作流文件就位 |

*团队与代码所有权（目标配置，建仓时落地）*

| 项 | 目标配置 |
| --- | --- |
| 团队 | `@harnix-ide/maintainers`，须为 **Closed 可见** 且对目标仓库有 **write** 权限（D54/D55） |
| CODEOWNERS | `.github/CODEOWNERS` 全部指向该团队，不引用个人账号；团队未建立前不创建该文件（指向不存在团队会被 GitHub 判为错误并静默失效） |


**CODEOWNERS 有效性的三个前提（建仓检查项）**

GitHub 对 CODEOWNERS 的 owner 有硬性校验，缺一即在文件页显示 "This CODEOWNERS file contains errors"，且规则静默失效：

1. 团队必须存在；
2. 团队必须**公开可见**——Closed 可以、Secret 不行；
3. 团队必须对目标仓库有 **write** 权限（只读团队无法满足 Code Owners 评审）。

此外 CODEOWNERS 只能引用**团队**：引用个人账号无法触发"Require review from Code Owners"。

**CI 与状态检查基线（v0.28 本地口径）**

| 项 | 值 |
| --- | --- |
| 工作流 | `.github/workflows/ci.yml`（push 与 PR 均触发，job 名为 fmt / clippy / test 且保持稳定）；远程仓库建立前不运行 |
| fmt | `cargo fmt --all -- --check` |
| clippy | `cargo clippy --workspace --all-targets -- -D warnings` |
| test | `cargo test --workspace --all-features` |
| 本地复现 | 三条命令与工作流完全一致，本地全绿才算基线成立；必需状态检查待建仓后启用（见上表） |

**待办**

1. **创建 GitHub 组织** `harnix-ide`（名字已实测空闲），并回填 1.5.1 / 1.5.2 与本节登记表。
2. **创建仓库** `harnix-ide/harnix`（Public，默认分支 main），把本地 `main` 推上去；创建前不引用任何远程地址为现行基线。
3. **建团队与 CODEOWNERS**：创建 `@harnix-ide/maintainers`（Closed + write），再添加 `.github/CODEOWNERS` 指向该团队并确认文件页无 errors。
4. **配置分支保护**：按上表建 ruleset `protect main`，并把 fmt / clippy / test 设为必需状态检查；验证首次 CI 全绿后回填运行结果。
5. **crates.io 显示名**：把显示名由 lodestar 改为 harnix（登录名锁定 `osenberg-x` 不可改，见 1.5.2）；V1 零发布期间不配置 Trusted Publishing、不续用静态 token（D64/D51）。
6. ~~**补贡献者合规**~~ → **已完成（v0.28 本地）**：`CONTRIBUTING.md` 已写明 DCO（Signed-off-by）要求；CI 的 DCO 检查待远程仓库建立后随工作流增补，在此之前不公开接受外部 PR 或由所有者逐个确认。

---

## 7. 风险登记册

| 编号 | 风险 | 影响 | 概率 | 缓解措施 |
| --- | --- | --- | --- | --- |
| R1 | rune 为 pre-release、0 Release、上游不收 PR、迭代极快，破坏性变更频繁 | 高 | 高 | 不锁 rev 的代价是持续适配成本：rune 调用全部收敛在适配层（只依赖自有类型）、按 D23 定期升级上游快照、每次升级跑视觉回归与截图基线；建立"可替换渲染后端"接口边界；已知缺陷清单（Wayland 拖放 / 全局快捷键、Windows 预编译着色器、macOS 隐藏窗口 GPU 释放、iOS 软键盘）纳入 M-1 门控与验收（D59）；rune-edit 缺陷修复路径单列（v0.27）：上游不收 PR 且 D08 不 fork，M1 中日韩测试集验收含适配层 workaround 成本，修不了的平台组合缺陷登记在此清单并在 UI 明示降级；合并演练耗时超基线阈值（见 D08 v0.25 相对基线）则改低频同步并锁至验证快照 |
| R2 | 自研编辑器内核的工作量与质量风险（文本模型、IME、虚拟化渲染都是深坑；不作工期估计，见第 6 章） | 高 | 中高 | 内核接口与实现分离。v0.24 订正 v0.23 缩减清单的误导：宏录制/批量多光标/动画折叠本就在 6.1 V2 列，砍之不减工作量。故第 2 轨定性为**产品可行性闸门**：其中 IME 的平台桥部分已由 rune-edit 承担（见 3.9 增补），剩余风险是编辑器文档模型与字段级事件口径的对接及大文件布局；rope/增量布局/虚拟化任一不过，产品不成立，不存在无痛降级。GPU 原生生态无可独立嵌入成熟内核（CodeMirror/Monaco 为 Web、Zed 绑 GPUI、Lapce 绑 Floem、Helix 绑终端模型、xi-editor 已停维，只剩 rope 类数据结构可摘，属 D28）。预注册降指标的原三档备选已由所有者于 2026-12-11 撤销（v0.32）：大文件渲染已有成熟方案（见 docs/spikes/track2-large-file-rendering-research.md），第 2 轨以全规格（100MB/10万行/rope）为唯一目标，第 3 节预注册不设文件与行数上限的降级预设，全规格未达即判该设计 no-go、转再设计或 D01 议程，不临时降配判过。IME 组合输入不降——降了 CJK 不可用；换 GUI 框架属第 1 轨 no-go 不属本轨；分阶段交付（文本模型 → 高亮 → 输入 → 虚拟化）不变 |
| R3 | Rust 原生插件的 ABI 与版本耦合 | 中 | 高 | abi_stable 类版本化 ABI 层；工具链与 crate 版本统一矩阵；L1 插件随 IDE 主版本重编译 |
| R4 | WASM 边界调用开销与冷启动，误用于热路径 | 中 | 中 | 明确 L2 仅用于非热路径；批量接口；预热；调用频次监控与限流 |
| R5 | HarmonyOS 若立项则工作量被低估：PC 端与移动端是两套原生实现（V1 已排除两端，见 OQ-2；本条转为 V2 立项风险） | 高（V2 立项时） | 高（V2 立项时） | V1 不投入；V2 立项时以移动端优先、PC 端复用评估为前提重新估算后再定范围 |
| R6 | Provider 语义差异导致功能静默退化 | 高 | 高 | 能力协商 + 显式降级提示 + provider 一致性测试套件 + 真实模型回归清单 |
| R7 | 远端服务器无 provider 出网（内网 / VPC） | 高 | 高 | 客户端代理回退（D14）；支持自建网关与本地推理端点 |
| R8 | Agent 越权或执行破坏性操作 | 高 | 中 | 统一权限模型（D16 沙箱+按命令类授予+不可逆硬阻断）+ 分级审批 + 审计 + 受控求值只读白名单 + 可随时中止 |
| R9 | 密钥落在远端机器 | 高 | 中 | keyring 加密隔离（默认）+ 客户端保管模式状态机（D61：用户确认、加密迁移、旧副本销毁、吊销失效）+ 切换入审计 |
| R10 | 远程延迟使 IDE 体验劣化 | 中高 | 中高 | 本地优先缓存、乐观 UI、只读降级、后台任务迁移到 Server |
| R11 | LSP 生态碎片化与版本差异 | 中 | 高 | 以 LSP 为主路径，框架专属能力走插件扩展；版本协商 |
| R12 | 移动端商店政策（后台限制、禁止下载执行代码） | 中 | 低 | 瘦客户端设计天然规避；不做动态代码加载 |
| R13 | 第三方插件生态冷启动，核心能力被误期待由插件提供 | 中 | 高 | 官方内置核心能力（编辑器 / Git / 终端 / 调试 / Agent），插件定位为增强 |
| R14 | 超大仓库与大文件导致卡顿 | 中 | 中 | 后台索引、增量 diff、虚拟化、分块加载、可降级 |
| R15 | 范围膨胀（多端 + 多语言 + 多 Agent + 远程） | 高 | 高 | 以里程碑出口标准裁剪；每个新增范围项须替换而非叠加 |
| R16 | 黑名单为 fail-open 设计，漏判即造成不可逆破坏（v0.19 已由 D16 沙箱模型降级） | 高 | 中高 | 主控改为默认沙箱+按命令类授予+不可逆硬阻断（D16）；黑名单五族仅作兜底层；D22 可逆动作分级审批；落地前工作区快照可回滚；命中与拒绝全部审计。残余风险为沙箱逃逸与策略表维护错误 |
| R17 | 跟随上游导致 Harnix 被动追赶，特性节奏受制于 rune | 中 | 中高 | 只在适配层之上做扩展，不修改 rune 内部；Harnix 自有能力不依赖 rune 的渲染 API；编辑器 IME 事件口径经适配层转换为自有 ImeEvent 类型，rune-edit 的 Preedit/Commit/Clause 只在适配层出现（v0.27 改写：与 3.9 增补对齐，上游 dev.N 改动只许触及适配层） |
| R18 | 角色间上下文损耗：设计与落地分属不同模型，设计意图在交接中失真 | 高 | 中高 | 配对角色以结构化契约交接（FR-F22）；supervisor 校验契约完整性并打回；默认采用同 agent 分阶段切换以保持上下文连续 |
| R19 | 多角色带来成本与延迟放大（一次任务可能调用五个模型） | 中高 | 高 | 角色级预算与步数上限（FR-F24）；按任务类型只启用必要角色，未启用角色零开销；supervisor 可跳过 reviewer 或复用已有结论 |
| R20 | 角色与模型能力不匹配（把长上下文任务派给小模型等） | 中 | 中 | FR-F20 绑定时做能力校验并警告；预置角色表给出档位建议作为默认参考 |
| R21 | review 与 implement 使用同一模型导致自我确认偏差 | 中 | 中 | D27 不做强制约束，风险由用户承担；系统以 FR-F23 上下文隔离、FR-F26 软提示、reviewer 先出独立结论再回传实现者三项降低影响 |
| R22 | SVN 走 CLI 封装后的残余风险：用户未装系统 svn 时的引导成功率、大工作副本 status 全量扫描偏慢（v0.19 已删内置二进制承诺） | 中 | 中高 | 只探测系统 svn 并分平台引导安装（D37），用户可自选路径；status 后台化 + 去抖 + 文件事件触发（FR-D6）；SvnBackend 抽象保留替换点；若未来改内置须另行过签名与 LICENSE/NOTICE 合规 |
| R23 | 开发规模与范围不匹配：1 人 + AI 同时自研编辑器内核、SSH、SVN 与完整 Agent 体系（v0.25 按现状修订） | 高 | 高 | 按 6.1 的 V1-lite 裁剪表执行并单线串行推进（不按工期排布、不预设人力并行）；每个里程碑只保一条主链路；每里程碑出口复盘范围，用 V2 项换 V1 进度 |
| R24 | 终端 tmux 集成与 GPU 图形协议属深水区，拖慢主线（v0.19 已定案入 V2） | 中 | 中高 | 两项移入 V2（6.1）；V2 立项时 tmux 会话维护与 GPU 渲染分层实现、互不阻塞；V1 不投入 |
| R25 | 可商业化预留不足，后期补签名与供应链体系的改造成本高于一开始就做 | 中 | 中 | V1 即建立签名接口与更新通道校验（FR-B8），但不建市场与组织策略，二者可独立推进 |
| R26 | MCP server 作为外部进程引入供应链与越权风险 | 中高 | 中 | 来源锁定（lockfile 完整性哈希）+用户显式信任+能力逐项授权（D46 v0.19，签名仅可选增强）；运行时默认无网络、文件按能力授予，进程由 harnixd 监管可熔断；调用全量审计 |
| R27 | 项目级指令文件构成提示注入通道（仓库内容直接影响 Agent 行为） | 高 | 中 | 指令文件按仓库内容处理，注入前过滤；不携带能力授权；可在配置中关闭；审计记录注入来源与层级 |
| R28 | 全文检索结果与工作区实际状态不一致 | 中 | 中 | V1 只 ripgrep 进程外扫描、结果即时取自工作区状态，无索引失步问题；ripgrep 不可用时降级目录遍历并明示。V2 索引建成后另需增量更新保鲜（见 R32） |
| R29 | 自动更新的回滚执行复杂度（v0.19：灰度入 V2 后 V1 风险降级） | 中 | 中（V1） | 密钥托管在 CI，客户端只验签（D44）；V1 手动触发+原子替换+失败自动回滚，支持禁用；渠道灰度与差分随 V2 重新评估本风险 |
| R30 | 单写多读限制下的体验冲突（手机想审批，桌面却占着写权限） | 中 | 中高 | 写权限可显式交接并广播；只读客户端可发起审批请求与建议，写入由持有者代执行 |
| R31 | 第三方二进制依赖（V1 只 ripgrep；svn 不再内置，见 D37）使分发与许可证合规负担上升 | 中 | 中 | ripgrep 统一分发清单与 NOTICE 汇总、签名校验与集中版本锁定，禁止各插件私自捆绑；许可宽松（MIT/Unlicense 类）可再分发；V2 自研索引与 svn 内置若立项须重新登记本风险 |
| R32 | 自研全文检索索引的质量与一致性风险（V2）：索引结果可能与 ripgrep 结果不一致，用户在不同路径下看到不同答案 | 中 | 中 | V1 只 ripgrep 不触发本风险；V2 索引建成时双路径并存并建质量回归集比对命中差异（FR-C15），结果标注新鲜度与来源，增量更新可强制重建 |
| R33 | 命名被抢占：GitHub 的 harnix 已被他人占用；crates.io 的 harnix 空闲（404）但无占名机制、有抢注窗口（v0.24 修标题，与 1.5.1 实测对齐） | 中 | 中 | 统一使用 harnix-* 前缀与 harnix-ide 组织名（待创建，2026-12-11 实测 404；v0.28 重置后无现存组织，见 D68 与 1.5.1）；crates.io 用户名空闲位 harnix 无法由既有账号占用，需在 README 说明发布账号实际为 osenberg-x；README 与安装引导中明确区分同名的第三方 crate（语义源码索引工具），避免误装 |
| R34 | crates.io 用户名跨平台同名歧义：账号名 harnix 与他人 GitHub 账号 harnix 冲突，cargo owner 等命令需消歧前缀 | 中 | 中 | 按 D50 统一使用 cratesio: 前缀；发布脚本与协作者流程固化该写法；必要时在发布文档中给出 cargo owner --add 的完整示例与报错解释 |
| R35 | crates.io 用户名 harnix 空闲位可能被他人抢占（邮箱与 publish token 已就绪，本风险仅剩用户名槽位） | 低 | 中 | crate 名全部带 harnix- 前缀，登录名不可改不影响发布；README 说明发布账号实际为 osenberg-x；如必须占用该用户名需新建账号并自选 |
| R36 | 发布凭据过期或泄露：publish-token 仅 3 个月有效期，且 crates.io 只存哈希、值仅显示一次 | 中高 | 中 | 首选 Trusted Publishing（OIDC）取消长期凭据；过渡期把 token 注入 CI 环境变量而非仓库，并建立到期前轮换提醒；token 泄露时立即 Revoke 并重新生成，审计流水中标记该期间的发布事件；v0.22 定案 V1 零发布（D64）后本风险在 V1 不触发，静态 token 不续期，V2 启用发布时重新签发 |
| R37 | 强制 1 个审批与"作者自审"冲突，导致仓库所有者无法合并自己的 PR | 高（建仓配置时） | 低（按 6.2 清单配置后） | 建仓时在 ruleset 绕过列表加入 osenberg-x（Always allow），所有者可自行合并；外部贡献者仍受 1 审批约束（v0.28 注：当前无远程仓库与组织，本条为建仓配置要求，见 D68 与 6.2）。团队成型后按实际人数调整审批数与绕过名单 |
| R38 | CODEOWNERS 指向个人账号，团队化后规则失效 | 中 | 中 | 组织建立 maintainers 团队后替换 CODEOWNERS 中的 @osenberg-x，并在 ruleset 启用 "Require review from Code Owners"；在此之前由仓库所有者本人承担评审 |
| R39 | CODEOWNERS 静默失效：团队为 Secret、只读权限或引用个人账号时，GitHub 仅在文件页提示 errors，规则不会真正拦截 PR | 中 | 中 | 团队保持 Closed 可见 + write 权限；CODEOWNERS 只引用团队；把"文件页无 errors 提示"纳入 CI 检查项，防止回归 |
| R40 | 状态检查与 job 名强耦合：必需检查的 context 必须与 GitHub Actions 的 job 名一致，重命名 job 会让门禁失效或卡住 PR | 中 | 中 | job 名集中定义并保持稳定；改动 job 名时同步更新 ruleset 的 required_status_checks；新增 crate 后确认 --workspace / --all-features 覆盖到位 |
| R41 | 复用 opencode-rune 模块的耦合与节奏风险：多数 crate 依赖其 workspace 锚定的 rune rev，与 D08 不锁 rev 策略冲突；上游迭代快、摘录代码与上游分叉 | 中 | 中高 | 只摘录纯模块（opencode-search 等，见 3.9），耦合模块只作参照；摘录置于适配层后并登记复用清单（crate+commit+许可证），逐模块过 M-1 解耦评估、超预算降为参照；不以 git 依赖引入其 workspace（D62） |
| R42 | 数据模式误配置导致代码意外出端：模式三误开或模式二转发范围过宽，内网代码进入云端 provider | 高 | 中 | 默认模式一；模式二转发清单 UI 明示且限文件类型/路径并入审计；模式三显式开启并留痕出端清单（路径+哈希）；模式切换入审计（D60） |
| R43 | 沙箱机制不可用或被绕过（v0.23 新增）：远端老内核/精简容器无 Landlock、Windows AppContainer 对 Everyone 可写目录拦不住写、语言服务器 build script/过程宏在沙箱外执行、子进程继承环境变量泄漏密钥 | 高 | 中高 | M-1b 第 5 轨定三平台机制与两档降级（第一档默认拒绝 proc.exec；第二档仅外层容器/VM 隔离 + 显式风险接受入审计才放行，与 D65 v0.24 统一命名）；读拒绝清单+环境清洗（D65）；执行面逐面定性（F.2 第 8 条）；工作区信任门控后才拉项目 LSP/MCP（对标 Zed） |
| R44 | 授予疲劳导致 Agent 任务完成率下降（v0.24 新增）：沙箱/画像过敏细时用户被迫逐条批准或整体关沙箱，安全模型名存实亡 | 中高 | 高 | 模板画像一次覆盖一类（D66/F.2 第 11 条）；单任务升级预算上限 + 拒绝可读化（FR-F32）；M-1b 以冷缓存构建成功与升级次数分布为可用性验收，不只测拦截 |
| R45 | 审计日志与快照成为明文密钥库（v0.24 新增）：终端回显与 .env 内容被全量留痕、可导出、保留 90 天 | 高 | 中高 | 写入前脱敏留 HMAC 指纹、at-rest 加密、导出二次确认+水印、快照同策略加密（D67/FR-F9）；FR-F4「密钥不进日志」补机制而非口号 |
| R46 | 快照被 Agent 删除导致无回滚点（v0.24 新增）：快照若在沙箱可写根内，rm -rf 一次清光 | 高 | 中 | 快照存沙箱可写根外、沙箱外进程写前完成、失败阻断写入（F.2 第 6 条 v0.24）；回滚演练纳入 M4a 验收 |
| R47 | 人执行触发器逃逸（v0.24 新增）：Agent 写 .git hooks/config、构建配置、.envrc，人构建/提交/cd 时以人的权限在沙箱外执行 | 高 | 中高 | Agent 写限制（.git/hooks 与 config 执行键只读、代跑 git 覆写危险键）+ diff 强制高亮分组 + 工作区信任门控；NFR-S 明文接受残余风险（F.2 第 12 条） |
| R48 | 单人项目动力耗尽与方向漂移（v0.27 新增）：1 人 + AI 无团队节奏兜底，长里程碑无可感知改进时易停滞（头号风险是放弃而非延期） | 高 | 中高 | 继续/转向判据预注册（第 6 章）+ M1 出口「能编辑自身源码」提前日常可用点 + 里程碑出口复盘；不设工期承诺，判据不达即转向而非硬撑 |

---

## 8. 待确认问题

截至 v0.6，19 项全部收口（v0.4 关闭 15 项，v0.6 关闭 OQ-16–OQ-19）。下表保留问题原文与结论，便于回溯（v0.19 修订 OQ-2/OQ-8/OQ-10/OQ-19，见表内注记）。

| 编号 | 问题 | 影响面 | 结论 |
| --- | --- | --- | --- |
| OQ-1 | FTP 的真实使用场景是什么？ | — | **V1 不支持 FTP**，仅 SFTP / SCP；后续如有硬需求以受限插件补充 |
| OQ-2 | HarmonyOS PC 端是否纳入 V1？ | A.2、M6 | **HarmonyOS 两端均不纳入 V1**；V1 移动端修订为 Web/PWA，原生双端入 V2（v0.19，见 D03） |
| OQ-3 | SVN 插件由谁提供？ | D.5、4.4.1 | **第一方自研 + V1 命令行封装定案**；最小功能集见 FR-D6，merge / externals 入 V2 |
| OQ-4 | 是否商业化？ | 依赖许可证、插件签名、供应链安全 | **商业化未定，按可商业化预留**签名与供应链接口，完整体系入 V2 |
| OQ-5 | 开发规模与既有代码资产？ | 全部范围裁剪 | **1 人 + AI、Rust 熟手、零既有资产**（v0.25 修订现状；不做工期估计）；按 6.1 裁剪表与出口标准推进 |
| OQ-6 | Provider 优先级与默认模型？ | F.1–F.4 | **国内 provider 一等公民预置** + OpenAI / Anthropic + 本地 OpenAI 兼容端点 |
| OQ-7 | 是否需要企业 / 组织级策略？ | F.6、F.9、G.5 | **V1 不需要**，全部本地配置；策略下发接口预留 |
| OQ-8 | 遥测与隐私策略？ | F.4、NFR-O | **按工作区数据三模式（D60）；遥测仅本地，不上传**（v0.19 修订） |
| OQ-9 | 首期支持哪些语言？ | C.4、E.2 | **Rust、Go 第一批优先，TS/JS、Python 第二批**，四语言仍全数进 V1（v0.23 批次互换，见 4.3.1） |
| OQ-10 | 终端特性需求？ | G.3 | **PTY + shell 集成（V1）**；tmux 与 GPU 图形协议入 V2（v0.19 定案，不再「可裁剪」）；不含录制回放 |
| OQ-11 | Agent 默认落地策略？ | F.7、F.8 | **默认产出建议待确认**，不自动落地 |
| OQ-12 | 可信度标记与溯源？ | F.9、F.14 | **必须溯源**；可信度标记可选 |
| OQ-13 | opencode-rune 复用边界？ | 3.8、D20 | **仅作参照 + MIT 代码级复用**，不形成运行期依赖 |
| OQ-14 | 角色默认模型绑定？ | F.4、D26 | **静态档位建议 + 手工绑定**，不做自动路由 |
| OQ-15 | 角色切换上下文传递？ | F.21、FR-F22 | **结构化契约 + 滚动摘要** |
| OQ-16 | 自动更新的发布通道与签名密钥如何托管？灰度策略？ | FR-A13、A14、R29 | **已结论（D44，v0.19 修订）**：密钥托管在 CI，客户端只验签；渠道灰度入 V2 |
| OQ-17 | 指令文件是否需兼容其他工具既有约定（CLAUDE.md、.cursorrules 等）？ | FR-F28、F30 | **已结论（D45）**：AGENTS.md 为主 + 可配置额外文件名列表 |
| OQ-18 | MCP server 的来源信任与可见性如何管理（是否内置推荐清单）？ | FR-F29、F31、R26 | **已结论（D46）**：不做内置清单，来源锁定 + 显式信任 + 能力声明（签名仅可选增强；v0.27 修历史口径残留） |
| OQ-19 | 全文检索是否必须纯内置，还是接受 ripgrep 外部依赖？ | FR-C13、C15、NFR-P11、R31、R32 | **已结论（D47，v0.19 修订）**：V1 只 ripgrep 进程外；自研 trigram 索引入 V2 |


---

## 9. 附录

### 附录 A：术语表

| 术语 | 含义 |
| --- | --- |
| 仓库基线 | 本地 Git 仓库（main 分支）及其文件基线；远程组织 harnix-ide 与仓库 harnix-ide/harnix 待创建，建成后按 6.2 待办补齐公开可见性、默认分支 main 与 ruleset protect main（D68） |
| 逐字许可证原文 | 上游发布的许可证文件原文，不做任何措辞改动，以保证 SPDX 识别与法务引用准确 |
| IDE Server / harnixd | 无头 Rust 进程，承载全部业务能力 |
| 瘦客户端 | 仅渲染与采集输入的客户端（桌面 / 移动） |
| L1 / L2 / L3 插件 | 原生内嵌 / WASM 组件 / 进程外插件 |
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
| V1 / V2 | V1 为 1 人 + AI 可交付范围内的裁剪集合（只定顺序与出口标准，不定工期），V2 承接被裁剪项（见 6.1） |
| 滚动摘要 | 角色切换时携带的上下文压缩形式，与结构化契约共同构成交接内容 |
| 单写多读 | 同一 Server 同时只允许一个可写客户端，其余只读旁观（D35 / FR-A12） |
| 项目级指令文件 | 随仓库分发的 Markdown 约定，用于向 Agent 注入项目上下文（D31 / FR-F28） |
| AccessKit | 跨平台无障碍桥接层，rune 已接入，Harnix 复用（D30 / FR-A10） |
| cratesio: 前缀 | cargo owner 等命令中用于消歧 crates.io 账号名的前缀（D50） |
| 项目命名 | 产品名称 **Harnix**（无中文名，v0.20 改名、v0.21 补正，见 D63）：客户端 harnix、服务端 harnixd、项目级配置目录 .harnix/、crate 前缀 harnix-（事实根包 harnix-core）、crates.io 登录名 osenberg-x（显示名待改 harnix，消歧前缀 cratesio:osenberg-x）、GitHub 组织目标 harnix-ide |
| crate 命名 | 统一使用 `harnix-*` 前缀，规避 crates.io 上的同名精确名 |
| 数据三模式 | 工作区级出端策略（D60）：本地/私有端点、客户端代理、云端直连，默认最严 |
| M-1 | M0 之前的 Track 0 对照原型 + 五轨技术验证（拆 M-1a/M-1b，D59/D65/D67）：VS Code 对照（判据预注册）、rune+rune-edit IME 对接、rope（可行性闸门，降指标预注册）、russh、protobuf、沙箱（含冷缓存构建门槛）；兜底线 M1–M3 无 Agent |
| 写租约 | 单写多读下 Server 侧写权凭证（FR-A12）：客户端/Agent/审批代理三方统一记名 |

### 附录 B：参考资料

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

### 附录 C：变更记录

| 版本 | 日期 | 变更 |
| --- | --- | --- |
| v0.1 | 2026-12-10 | 首版。基于 19 条决策基线建立架构与功能需求骨架；第 8 章 12 项待确认 |
| v0.2 | 2026-12-10 | 修订 D08（不锁 rev，跟随上游 dev.N 快照 + 适配层 + 定期合并）、D16（命令权限改黑名单制，顾问与干活同权限）；新增 D20（opencode-rune 参照）、D21（V1 不支持 FTP）、D22（审批分级）、D23（合并节奏）；新增 3.8 参考实现节、FR-F15 / FR-F16、R16 / R17；关闭 OQ-1，修订 OQ-11，新增 OQ-13 |
| v0.3 | 2026-12-10 | 新增角色化模型路由体系：D24（角色化路由）、D25（角色与权限正交）、D26（四级模型绑定覆盖链）、D27（review 独立性不做强制约束）；新增 4.6 F.4 角色与模型路由节与 FR-F17–F26；3.8 补 OpenCode agents 对照表；更新 F.3 流程图、FR-F5 / F10 / F11 / F12、NFR-P10、M4 / M5 出口标准；新增 R18–R21、OQ-14 / OQ-15 |
| v0.4 | 2026-12-10 | 15 项待确认全部收口：新增 0.2 范围确认表；HarmonyOS 两端移出 V1（FR-A2 / A3、D03 / D19）；SVN 改第一方自研（FR-D5，新增 R22）；按可商业化预留签名与供应链（新增 R25）；新增 6.1 V1 / V2 裁剪表与推进顺序；新增 4.3.1 语言矩阵、F.1 预置 provider 清单、FR-G13（tmux）、FR-G14（GPU 图形协议）、FR-F27（溯源）；终端特性与语言范围按 OQ-10 / OQ-9 落地；新增 R23 / R24。<br>**补充定案**：新增 4.4.1「SVN 实现路径定案」，V1 采用命令行封装 + 内置官方 svn 二进制，方案 B（自研协议）推迟至 V2 并保留 SvnBackend 抽象替换点；新增 FR-D6（最小功能集）、FR-D7（仅 XML 解析）；R22 改写为 CLI 路线下的残余风险 |
| v0.5 | 2026-12-10 | 缺口收口：新增 0.3 缺口表（12 项确认 + 5 项自定）；新增 D28–D43（编辑器内核边界、国际化、无障碍、项目级指令、MCP、全局搜索、命令与键位、单写多读、配置体系、SVN 分发、自动更新、SDK 交付，及 protobuf / Provider 自研 / LSP-DAP 自研 / russh 四项自定决策）；新增 FR-A10–A13、FR-B10–B13、FR-C13–C14、FR-F28–F29、4.6 F.5 节、NFR-P11；新增 R26–R31、OQ-16–OQ-19；更新 M1 / M2 / M4 / M6 出口标准与 6.1 裁剪表 |
| v0.6 | 2026-12-11 | OQ-16～OQ-19 收口，19 项待确认全部关闭：新增 D44（更新签名与灰度）、D45（指令文件文件名兼容）、D46（MCP 信任模型）、D47（全文检索纯内置）；新增 FR-A14（更新签名与灰度）、FR-C15（纯内置检索）、FR-F30（文件名兼容）、FR-F31（MCP 信任）；全文检索改为自建 trigram 倒排索引并自研 .gitignore 语义，**移除 ripgrep 进程外路径**（3.7 选型、4.3 约束、NFR-P11 同步更新）；新增 R32（纯内置检索的实现与质量风险），R29 / R31 按结论修订；第 8 章 19 项全部标记已结论 |
| v0.7 | 2026-12-11 | 项目定名 **Strata**（客户端 strata / 服务端 stratad / 配置目录 .strata/，全文 NOVA → Strata）；全文检索由"纯内置"修订回 **ripgrep 进程外 + 自研 trigram 索引双路径**（D47、FR-C15、3.7 选型、4.3 约束、NFR-P11 同步）；R31 / R32 按新路径改写（分发链路含 svn + ripgrep 两个二进制；新增"两路结果一致性"风险）；OQ-19 结论同步修订；0.3 缺口表 G-17 同步标注 |
| v0.8 | 2026-12-11 | 项目定名改为 **北辰（Lodestar）**：中文名取《论语·为政》"譬如北辰，居其所而众星共之"之北辰——内核为枢、群星环拱，正合"一内核 + 多端多 Agent"的结构；英文名 Lodestar 取"引路之星"义，与"鸿蒙 / Harmony"同构为中文概念 + 英文单词；新增 1.5 命名与标识节与 D48；标识符统一为英文（客户端 lodestar / 服务端 lodestard / 配置目录 .lodestar/ / crate 前缀 lodestar-）；保留金声玉振 / Chorus、榫卯 / Tenon、格物 / Inquiry 三个备选；全文标识符由 Strata 机械替换为 Lodestar |
| v0.9 | 2026-12-11 | 完成命名占用核验（crates.io API + GitHub 实测）：**lodestar 精确 crate 名已被占用**（语义源码索引 / 向量检索 crate，111 次下载，未声明许可证；crates.io 名称发布后永久保留不可回收），18 个 lodestar-* 规划包名全部空闲，crates.io 账号命名空间 lodestar 空闲，github.com/lodestar 已被占用而 lodestar-ide 空闲；新增 1.5.1 核验节与 D49、R33；事实根包定为 lodestar-core；M0 首批动作新增"注册 crates.io 账号 lodestar 与 GitHub 组织 lodestar-ide" |
| v0.10 | 2026-12-11 | 命名可注册性确证与注册执行状态：依据已实施的 RFC 3946 确认 crates.io 用户名与 GitHub 用户名解耦，注册时可自选 crates.io 用户名，故 crates.io 的 lodestar 可被占用（与 github.com/lodestar 无关）；补充 crates.io 用户名合法性规则（字符集 / 长度 ≤39 / 连字符与下划线归一化唯一 / 保留名单）与因跨平台同名导致的 ⚠️ 标记及 cargo owner 消歧前缀 cratesio: 硬性规则；新增 1.5.2 节、D50、R34 与术语表条目；记录两处注册的真实状态（均未创建，阻塞于 GitHub 登录） |
| v0.11 | 2026-12-11 | 注册实测终态与登录名机制修正：GitHub 组织 lodestar-ide **已创建**（id 367601858，2026-12-10T22:53:16Z，API 已复核）；crates.io 账号显示名 **已同步为 lodestar**（改 GitHub 显示名 → 退出重登）；实测确认 crates.io **登录名绑定 GitHub 用户名**且设置页无改名入口，既有账号 id 439458 的登录名锁定 osenberg-x，据此修正 D49 / D50（owner 消歧前缀应为 cratesio:osenberg-x 而非 cratesio:lodestar）与 1.5.2 的消歧结论；记录 crates.io 邮箱仍缺失这一发布阻塞项与 R35；新增发布前置条件（邮箱验证 + publish token 由本人创建保管） |
| v0.12 | 2026-12-11 | 发布前置条件已满足，CI 凭据策略定案：crates.io 账号邮箱已验证（osenberg@qq.com Verified!）、publish token 已创建（publish-token，scopes 含 publish-new / publish-update / yank / change-owners / trusted-publishing，3 个月过期，crates.io 仅存哈希、值仅显示一次）；新增 D51（首选 Trusted Publishing OIDC，过渡期用 CARGO_REGISTRY_TOKEN 注入）与 R36（凭据到期与泄露风险）；状态表补记 token 与邮箱实测结果；发布前置条件段改写为已满足并附组织仓库初始化待办（LICENSE 待 OQ-4 决定） |
| v0.13 | 2026-12-11 | 仓库基线与分支保护落地：GitHub 组织 lodestar-ide 下创建公开仓库 lodestar-ide/lodestar（默认分支 main）；提交 README.md、LICENSE、NOTICE、.github/CODEOWNERS，并新增 vendor/licenses/{Apache-2.0.txt, ripgrep-LICENSE.txt} 供 NOTICE 引用；LICENSE 改用 Apache-2.0 逐字原文以修正 GitHub 的 SPDX 识别（原 NOASSERTION）；启用 ruleset "protect main"（Active，目标 = 默认分支，强制 PR + 1 审批、失效审批撤销、最近推送审批、会话解决、禁止创建/更新/删除目标分支与 force push，绕过列表留空，状态检查待 CI 就绪后启用）；新增 6.2 外部基线节、D52、R37 / R38；PR #1 待 1 个审批后合并 |
| v0.14 | 2026-12-11 | PR #1 审查并合并，仓库基线正式进入 main：完成正式评审（COMMENT 类型，记录逐字校验依据）后，以管理员绕过方式 squash 合并（merge_commit c5ed3ef5bfa0，2026-12-10T23:31:46Z）；main 现含 README.md / LICENSE（11357 B，逐字 Apache-2.0）/ NOTICE / .github/CODEOWNERS / vendor/licenses/{Apache-2.0.txt, ripgrep-LICENSE.txt}，GitHub 的 SPDX 识别已由 NOASSERTION 变为 Apache-2.0；**更正 v0.13 的判断错误**：ruleset 绕过列表为空时管理员同样被拦截，"管理员默认可绕过"不成立，实际表现为合并被 blocked。修复方式为按 D53 把 osenberg-x 加入绕过列表；R37 相应升级并降级为已缓解 |
| v0.15 | 2026-12-11 | 团队化与 Code Owners 强制评审落地：创建组织团队 @lodestar-ide/maintainers（Closed 可见，成员 osenberg-x，角色 Maintain），授予其对 lodestar-ide/lodestar 的 write 权限；CODEOWNERS 由 @osenberg-x 改为 @lodestar-ide/maintainers（427 字节，校验无错）；ruleset protect main 启用 require_code_owner_review（API 复核为 true）；新增 D54 / D55 与 R39，并记录 CODEOWNERS 有效性的三个前提（团队存在 / 公开可见 / 有 write 权限，且只能引用团队） |
| v0.16 | 2026-12-11 | CI 落地并启用必需状态检查：新增 .github/workflows/ci.yml（fmt / clippy / test 三个 job，clippy 带 -D warnings，concurrency 取消旧运行），并建立 M0 骨架：workspace 根 Cargo.toml（resolver 3 / edition 2024 / unsafe_code = forbid）、rust-toolchain.toml、Cargo.lock、首个 crate lodestar-core（文档模型 + 字节偏移 ↔ 行 / UTF-16 列映射，5 个单测）；本地以同名三条命令验证全绿后推送，GitHub Actions run 48676037200 全部 success；ruleset protect main 已启用 required_status_checks（fmt / clippy / test，integration_id 15368）作为 main 的合并门禁；README 同步说明当前只有 lodestar-core 存在；新增 D56 / D57、FR-A15 / A16、R40 |
| v0.17 | 2026-12-11 | 需求文档纳入仓库：本文档以 docs/requirements.md 形式进入主仓库并随代码版本化，README 增加索引链接；新增 D58；crates.io Trusted Publishing 暂缓（项目尚无发布内容），下一步转为按 M0 拆解实现代码 |
| v0.18 | 2026-12-11 | 一致性修正（不改变已锁定决策）：第 0 章决策计数 27→58 并按编号排序；第 2 章 FR 计数 76→99 及能力域计数同步（含新增原始需求 14 映射行）；FR-C14/C15 顺序对齐；修正移动端三端表述、P2 用户群 FTP 残留、1.5.1 发布账号表述、6.2 状态检查过时条目、第 6 章团队规模旧表述、R5 风险定位、附录 A 孤立分隔行、3.2 进程模型 ArkTS 残留与 3.1 架构图 HarmonyOS 标注；FR-A9 / FR-G12 跳号约定为不回填、新增编号自 FR-A17 / FR-G15 起。范围与安全模型的实质修订（M-1 spike、V1-lite 界定、命令权限模型、移动端 Web 先行、MCP 信任模型等）另行定案，见 review-verification-v0.17.md |
| v0.19 | 2026-12-11 | V1-lite 定案与安全模型替换（决策面）：新增 D59（M-1 门控）、D60（数据三模式）、D61（审计防篡改与凭据状态机）、D62（opencode-rune Agent 邻接模块复用）；修订 D03（移动改 Web/PWA 先行）、D09（渲染层分叉）、D16（黑名单制→沙箱+授予+硬阻断六层模型）、D20（模块级复用）、D26（覆盖链调序为全局→角色→项目→任务级）、D37（SVN 不内置、只探测引导）、D38/D39/D44（更新手动触发、SDK 只对内、灰度入 V2）、D46（MCP 取消签名强制改来源锁定+显式信任）、D47（检索 V1 只 ripgrep）；FR-A3/A5/A12/A13/A14、B1/B6/B13、C15、E4/E5、F2/F9/F10/F11/F12/F13/F15/F16/F19/F21–F25/F31、G13/G14 与 NFR-P3/P11、NFR-S 同步修订，新增 F.1 provider 运行时韧性与 3.3 协议演进条款、3.9 opencode-rune 复用专项调研（结论：Agent 核心不在该仓库、仍自研，邻接模块按纯/耦合分级复用）；里程碑重排为 M-1→M0 瘦身→M1→M2→M2.5 dogfood→M3→M4→V1 收尾，6.1 按 V1-lite 重排（supervisor、原生移动、tmux/GPU、自研索引、对外 SDK、灰度一律 V2）；风险 R9/R16/R22/R24/R29/R31/R32 修订并新增 R41（复用耦合）、R42（数据误配置）；6.2 待办增 DCO |
| v0.20 | 2026-12-11 | 项目改名：英文名 Lodestar→Harnix（D63），代码标识全量切换（客户端 harnix、服务端 harnixd、配置目录 .harnix/、crate 前缀 harnix-、事实根包 harnix-core），中文名北辰同步弃用（v0.21 补正）；1.5 命名节以 Harnix 复查重写（crates.io 的 harnix 与 harnix-* 抽测均空闲、github.com/harnix 已占用、harnix-ide 空闲，2026-12-11 实测），6.2 外部基线按迁移状态更新（现存 lodestar-ide 地址迁移完成前有效，harnix-ide 待创建、显示名待改 harnix）；历史决议 D48–D58 与既往 changelog 保留 lodestar 原名作史实，第三方占用的 lodestar 精确名/GitHub 用户名事实保留不改 |
| v0.21 | 2026-12-11 | 中文名弃用：产品名称统一为 Harnix（D63 补正），标题、1.1 定义、1.5 命名节（含备选表作废说明）与附录术语中的中文名品牌表述全部移除；原中文名仅保留在 D48 决议与 v0.8 changelog 的历史记录及弃用说明中，不再作为产品名使用 |
| v0.22 | 2026-12-11 | crate 发布定案（D64）：V1 零发布，全部 workspace crate 声明 publish = false、不上 crates.io，二进制经 Releases/安装器与自动更新器分发；仅 V2 对外 SDK 门面 crate（1–2 个）走 Trusted Publishing 发布（D51 启用时重新签发凭据，静态 token 不续期）；1.5.1 精确名登记时机与 R36 风险口径同步（R36 在 V1 不触发） |
| v0.23 | 2026-12-11 | 第二轮 Review 核实修订：新增 D65（沙箱三平台机制、fail-closed、读拒绝清单、环境清洗、执行面枚举、工作区信任门控；正交三轴与裁决优先级对标 Codex/Claude Code）；FR-A3/A12、FR-B8、FR-C3、FR-F9/F15、F.2 第 6/8/9 条、NFR-C、NFR-S 同步补条款；M-1 扩为 Track 0 + 五轨（第 2 轨 no-go 改缩减版内核清单见 R2，第 4 轨加键入往返延迟，第 5 轨沙箱）；M4 拆 M4a/M4b，定义 V1.0 首发线 = M1–M3+M4a；**语言优先级改为 Rust/Go 第一批、TS/JS+Python 第二批**（4.3.1/M2/M3/6.1/OQ-9 同步，集合不变）；一致性修正：1.5.2 组织状态纠错（harnix-ide 待创建、id 属 lodestar-ide）、本地模式统一为子进程、NOTICE 删 Subversion、0.1 补 v0.19 推翻行、F.4 与 D26 统一为回退全局默认、D08 补 2 人日数值、R34 排序修正、新增 R43；待确认的判断项见 review-verification-v0.21-round2.md |
| v0.24 | 2026-12-11 | 第三轮 Review 核实修订：新增 D66（构建画像/本地代理/沙箱外缓存重定向/凭据代理/授予模板与预算闭环）与 D67（审批令牌绑动作哈希、快照外存写前完成、审计脱敏加密导出水印）；F.2 新增第 10–12 条，FR-F9/F15/F16 修订并新增 FR-F32，3.1 不变量补 IME 例外与按键增量规则，FR-C3 补输入状态归属，NFR-P 复核扩 P6/P11、NFR-S 补六条（网络代理/凭据代理/令牌绑定/痕迹保护/OSC 52 关闭/人执行残余风险明示）；M-1 拆 M-1a/M-1b（第 5 轨可测门槛含冷缓存构建、Track 0 判据预注册、第 2 轨改可行性闸门+降指标预注册见 R2）、M4a 验收改效果受限口径、定义无 Agent 兜底线；一致性修正：D22 去黑名单前提、D65/R43 两档统一、.harnix 读拒绝精确到文件、1.5.1 结论 5 删不可执行的精确名登记、R33 标题对齐实测、0.1 补 D38/D39/D44 行、NFR-S 签名范围析清、附录 B 补一手来源、新增 R44–R47；判断项与未定案见 review-verification-v0.23-round3.md |
| v0.25 | 2026-12-11 | 删除全部工期估计（用户定案：工期估计对 1 人 + AI 开发无意义）：D59/M-1a/M-1b/Track 0 的全部周数、M2.5「两周」口径、D08 的 >2 人日绝对阈值一律删除，里程碑只保留顺序（M-1a→M0→M1→M2→M2.5→M3→M4a→M4b，M-1b 插在 M0 后 M4a 前）与出口标准，不承诺交付日期；D08 阈值改相对基线（首次演练耗时为基线，超 2 倍计超阈值，连续两次改低频同步）；团队前提由 3–5 人改为 1 人 + AI 开发并单线串行（OQ-5 两处、6.1 标题与引言、推进顺序、R23、SVN 理由、术语表同步；「里程碑内 2–3 人并行」「与 M0 并行」的人力并行假设删除）；R2「工期」措辞改工作量，SVN 方案对比的工期量级行改工作量量级。历史版本行（v0.19–v0.24）保留原貌作记录，其中的周数/人日数字自本版起作废 |
| v0.26 | 2026-12-11 | 复用复查增补（3.9）：IME 平台桥与字段级编辑实现位于 rune 上游 crates/rune-edit 而非 opencode-rune 应用层（TextEdit/Ime 事件/Clause/DisplayMap/撤销史/多光标/密钥掩码，经 rune 依赖获得）；opencode-rune 应用层 IME 面为 terminal-surface 的 grid preedit 渲染与分发、browser-pane 转发、composer 复用内置字段，仅终端面可参照；opencode-code-view 虚拟化代码/diff 渲染定级设计参照+纯函数可摘录；编辑器内核组合态改对标 rune-edit 语义实现，M-1 第 1 轨改为对接成本验证，rune-edit 字段模型不作编辑器文档模型（FR-C1/R2 口径同步收窄） |
| v0.27 | 2026-12-11 | 第四轮 Review 核实修订：单人前提落地——每里程碑加继续/转向预注册判据（第 6 章）、M1 出口加「能编辑自身源码（含 IME）」、M1 移除 L2/L3 骨架（FR-B1/6.1 同步，dogfood 后补）、SVN 整体入 V2 与 DAP 降可选尾巴现在定案（不等告急）、AI 开发三组件 proptest/模糊测试进 nightly（FR-A15）、新增 R48；rune-edit 对接三补：R17 改写为「不依赖渲染 API、IME 口径经适配层转换」、R1 已知缺陷清单加修复路径、M-1 第 1 轨预注册对接成本阈值与两条回退；移动场景三选一取收窄声明（1.3/FR-A3/NFR-S 同步，通勤场景入 V1.x）；D66 堵预热缝隙（缓存根 config.toml 不可信、预热独立只读快照）与 ssh-agent 按操作挂载；信任继承规则入 F.2 第 8 条；Track 0 判据模板与 D01 no-go 分支写入 M-1a；M-1b 出口拆机制/集成两层；兜底线更名（原「最低可发布线」，对内风险兜底专用名）；一致性修正：FR 计数 99→100/F 域 31→32、FR-C3 英文改韩、OQ-18 去签名校验、D16 两档命名、附录 C 变更行按升序重排、本科轨笔误修正 |
| v0.28 | 2026-12-11 | 仓库重置与本地重初始化（D68）：确认不存在 lodestar-ide/lodestar 仓库与任何组织基线，D52–D56 的远程部分、1.5.1/1.5.2/6.2 的现存组织与仓库表述全部作废并按实态改写（团队 / ruleset / CODEOWNERS / 必需检查改为建仓待办）；项目在本地按 harnix 命名重新初始化（harnix-core 首个 crate、publish=false、CI 工作流文件、Apache-2.0 逐字 LICENSE、本文移入 docs/）；既往 changelog 与 D48–D58 历史表述保留作史实，不回溯改写 |
| v0.29 | 2026-12-11 | 工具链升级至 Rust 1.100.1（D57 修订）：rust-toolchain 锁定 1.100.1、workspace 声明 rust-version 1.100、CI 三个 job 同步锁定 1.100.1；harnix-core 采用 1.100 新 API（`Vec::from_fn` 与 `str::trim_suffix` 重写行表构建，语义与测试不变）；启用 Cargo 1.100 lint（`unused_dependencies`）与依赖冷却（`.cargo/config.toml` 的 global-min-publish-age 3 天，对齐 NFR-S 供应链条款）；never type、Allocator、DropGuard、bool::toggle 等其余 1.100 API 当前无适用调用点，`conjure_zst` 与 UnsafeCell 非安全 API 受 unsafe_code = forbid 约束不采用，随相应模块落地时再引入 |
| v0.30 | 2026-12-11 | M-1a 预注册判据草案落地（新增 `docs/spikes/M-1a-preregistration.md`）：Track 0 能力清单三档定义与远程键入延迟分档（50/150ms）、D01 重审触发条件与 no-go 分支、第 1 轨对接成本阈值与回退 A/B 操作化、第 2 轨四级降标档位的可测口径与选用/停研规则、russh 与 protobuf 轨道通过线、opencode-rune 解耦评估判据、NFR-P1/P2/P3/P5/P6/P11 测量协议与判据修订规则；草案待所有者确认数值后冻结，冻结前不启动任何一轨测量 |
| v0.31 | 2026-12-11 | M-1a 预注册草案按复核修订（`docs/spikes/M-1a-preregistration.md` v2）：第 2 轨档位改回规格三档可组合的预设组合 A/B/C 并修正四档表述；russh 轨 ProxyJump 恢复必测口径（无环境标未测，不记通过）；NFR 出口与 5.1 对齐（P1/P2/P3/P5 在 M-1a 出数值，P6 为唯一可延期项）；语料生成器 `experiments/m1a/corpus_gen.py` 落地并冻结参数；Track 0 补扩展 API 可驱动性判据、往返计时为主测量方法、D01 触发限定核心项；Track 1 补录屏证据与差分归因、对接成本改行为判据；Track 4 补分档结论映射与预热规则；解耦 50% 分母按模块定义；环境表补存储与 GPU 并加脱敏。仍为草案，数值待所有者确认后冻结 |
| v0.32 | 2026-12-11 | 所有者拍板冻结 M-1a 预注册（`docs/spikes/M-1a-preregistration.md` v1.0）：远程往返 50/150ms、Track 1 行为判据表述、Track 4 的 2/8/16ms、打开停滞上限 250ms 按建议值冻结；第 2 轨撤销原三档备选降级（不设文件与行数上限），新增大文件渲染调研（`docs/spikes/track2-large-file-rendering-research.md`：rope 分块与摘要索引、分块/按需读入、视口虚拟化与行高估算、布局缓存与增量失效、长行横向裁剪、贵功能降级不拒绝文件），全规格（100MB/10万行/rope）为唯一目标，未达判该设计 no-go 不临时降配；R2 缓解措施与 M-1a 行同步改写，FR-C1/FR-C2 数值不变 |

---

> 下一步建议（v0.32）：决策计数 68 条；仓库已按 D68 在本地重新初始化（`harnix-core` 首个 crate、CI 工作流文件、Apache-2.0 逐字 LICENSE、`docs/requirements.md`，`publish = false`），无远程组织/仓库，`harnix-ide` 与 `harnix-ide/harnix` 待创建（建仓清单见 6.2，建成后回填地址、分支保护与必需状态检查）。1 人 + AI 单线，不排工期，只按顺序、出口标准与继续/转向判据验收。下一步按已冻结的预注册判据（v1.0）启动测量，再按顺序跑 Track 0 → 第 1/2 轨（rune-edit 对接 / rope 可行性闸门）→ 第 4 轨 protobuf → 第 3 轨 russh，产出 D01 ADR 后做 M0 剩余（harnixd 最小无头进程、协议 v1 hello、rune 适配层）；M-1b 沙箱轨在 M0 后、M4a 前完成，机制层与集成演示层分开裁决。兜底线为 M1–M3 无 Agent；V1.0 首发线 M1–M3+M4a。
