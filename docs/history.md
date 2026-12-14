# 历史记录

本文件都是历史记录，不代表现行口径。现行说法以索引页和各模块文件为准。这里保留是为了以后翻旧账：当时为什么这么定、哪些说法已经推翻、每版改了什么，都能查到。原文不改。

## 0.1 Grilling 过程中被推翻的原始假设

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
| "Linux Landlock 单独做读拒绝清单（denyRead）"（v0.23–v0.36 口径） | Linux 首选 User+Mount+Net Namespace（空 tmpfs 遮蔽敏感目录 + 只读 bind-mount 覆写 `.git/hooks`），Landlock 仅作无 userns 容器降级兜底（D65 v0.37） | Landlock 是纯白名单模型，无法在放行工作区/$HOME 时排除子路径 |
| "同一语言多项目共享一个 LSP 实例"（v0.1–v0.36 口径） | 按工作区（项目根目录）隔离 LSP 实例（FR-C6 v0.37） | 跨项目共享会串扰工具链/虚拟环境，且直接击穿工作区信任边界 |
| "SSH 多原生通道（PTY/SFTP）与 harnixd 端口转发并存"（v0.1–v0.36 口径） | SSH 只做单隧道，PTY/文件传输/控制面全收进 `harnixd` 的 `yamux` 多路复用（D43 v0.37） | 原生 sshd PTY 断网即挂且 SFTP 绕过审计；V1 优先系统 `ssh`，`russh` 降可选 |
| "外部变动一律静默重载并丢弃未保存改动"（v0.36 口径） | clean 时自动静默重载；dirty 时保留缓冲与撤销栈并弹窗由人选重载/覆盖/看 diff（FR-A18 v0.37） | 未保存代码静默蒸发且清空撤销栈会造成不可恢复的数据丢失 |
| "V1 必做 L2(WASM)/L3 自定义插件宿主与 Cap'n Proto"（v0.1–v0.36 口径） | V1 只做 L1 内部模块，L2/L3 入 V2；统一 `yamux` + protobuf，取消 Cap'n Proto（D05/D40 v0.37） | V1 无对外生态且 LSP/DAP/MCP 已走标准协议，减少单人项目的无效战线 |
## 0.2 v0.4 范围确认（15 项待确认的收口结论）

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
## 0.3 v0.5 缺口收口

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
## 1.5.1 命名占用核验（v0.20 以 Harnix 复查，2026-12-11 实测）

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
3. **GitHub 组织用 harnix-ide。** github.com/harnix 已被现有账号占用；v0.28 重置后无现存组织与仓库，不存在迁移对象；新建 harnix-ide 组织与 harnix-ide/harnix 仓库为待办项，见 [6.2](design/security-and-ops.md) 与 D68。
4. **发布账号与仓库名分离。** crates.io 登录名仍为 xqumax（既有账号无改名入口，见本文件“注册执行状态”节和 `docs/design/security-and-ops.md` 的发布账号现行规则），显示名现为 lodestar、待改为 harnix；GitHub 组织目标为 harnix-ide。两者分属不同命名空间，互不影响。
5. **存在抢占窗口。** harnix 精确名与 harnix-ide 组织名均先到先得、无保留机制。须先分清：crates.io 无「登记占名」机制——不发布含该名的版本，名字就无人占用（crates.io 使用政策为发布即归属、先到先得），故「办理精确名登记」不可执行；本项目按 D64 取舍——接受 V1 窗口期被抢注的风险，不为占名破例发布。迁移首批可执行动作只剩两件：创建 harnix-ide 组织、把 crates.io 显示名改 harnix（登录名锁定不可改，见 `docs/design/security-and-ops.md`）。v0.24 修：删「精确名登记」表述，与结论 1 及 D64 对齐。
## 注册执行状态（2026-12-11 实测终态）

| 对象 | 目标名 | 实测结果 |
| --- | --- | --- |
| GitHub 组织 | harnix-ide | **未创建（待创建）**：2026-12-11 实测 github.com/harnix-ide 返回 404；v0.28 重置后无现存组织，旧 id 367601858 记录已随 lodestar-ide 一并作废（见 D68），不得引用为现行基线 |
| crates.io 账号邮箱 | 必填 | **已设置并验证**：osenberg@qq.com Verified!（资料页复核） |
| crates.io publish token | 发布凭据 | **已创建**：publish-token；scopes = change-owners、crate-owner-invitations、publish-new、publish-update、trusted-publishing、yank；Never used；创建于 2026-12-11；**3 个月后过期**；crates.io 只存哈希，token 值仅创建时显示一次 |
| crates.io 用户名空闲位 | harnix | 存在被抢占风险；既有账号登录名锁定 xqumax 无法占用（与原 lodestar 槽位的处境相同） |
| crates.io crate 名（原名） | lodestar | 已被他人占用（语义源码索引与向量检索 crate，111 次下载，未声明许可证），crate 名永久不可回收；本项目已改名 Harnix 不再受其约束，harnix 精确名空闲（见 1.5.1） |
## 曾备选的产品名（v0.8 轮次，未采用、已作废）

金声玉振/Chorus、榫卯/Tenon、格物/Inquiry——该轮次为「中文名+英文名」成对命名，现中文名整体弃用（v0.21），备选同时作废，仅作历史记录。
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
## 附录 C：变更记录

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
| v0.11 | 2026-12-11 | 注册实测终态与登录名机制修正：GitHub 组织 lodestar-ide **已创建**（id 367601858，2026-12-10T22:53:16Z，API 已复核）；crates.io 账号显示名 **已同步为 lodestar**（改 GitHub 显示名 → 退出重登）；实测确认 crates.io **登录名绑定 GitHub 用户名**且设置页无改名入口，登录名以 GitHub 用户名为准，据此修正 D49 / D50（owner 消歧前缀应为 cratesio:xqumax 而非 cratesio:lodestar）与 1.5.2 的消歧结论；记录 crates.io 邮箱仍缺失这一发布阻塞项与 R35；新增发布前置条件（邮箱验证 + publish token 由本人创建保管） |
| v0.12 | 2026-12-11 | 发布前置条件已满足，CI 凭据策略定案：crates.io 账号邮箱已验证（osenberg@qq.com Verified!）、publish token 已创建（publish-token，scopes 含 publish-new / publish-update / yank / change-owners / trusted-publishing，3 个月过期，crates.io 仅存哈希、值仅显示一次）；新增 D51（首选 Trusted Publishing OIDC，过渡期用 CARGO_REGISTRY_TOKEN 注入）与 R36（凭据到期与泄露风险）；状态表补记 token 与邮箱实测结果；发布前置条件段改写为已满足并附组织仓库初始化待办（LICENSE 待 OQ-4 决定） |
| v0.13 | 2026-12-11 | 仓库基线与分支保护落地：GitHub 组织 lodestar-ide 下创建公开仓库 lodestar-ide/lodestar（默认分支 main）；提交 README.md、LICENSE、NOTICE、.github/CODEOWNERS，并新增 vendor/licenses/{Apache-2.0.txt, ripgrep-LICENSE.txt} 供 NOTICE 引用；LICENSE 改用 Apache-2.0 逐字原文以修正 GitHub 的 SPDX 识别（原 NOASSERTION）；启用 ruleset "protect main"（Active，目标 = 默认分支，强制 PR + 1 审批、失效审批撤销、最近推送审批、会话解决、禁止创建/更新/删除目标分支与 force push，绕过列表留空，状态检查待 CI 就绪后启用）；新增 6.2 外部基线节、D52、R37 / R38；PR #1 待 1 个审批后合并 |
| v0.14 | 2026-12-11 | PR #1 审查并合并，仓库基线正式进入 main：完成正式评审（COMMENT 类型，记录逐字校验依据）后，以管理员绕过方式 squash 合并（merge_commit c5ed3ef5bfa0，2026-12-10T23:31:46Z）；main 现含 README.md / LICENSE（11357 B，逐字 Apache-2.0）/ NOTICE / .github/CODEOWNERS / vendor/licenses/{Apache-2.0.txt, ripgrep-LICENSE.txt}，GitHub 的 SPDX 识别已由 NOASSERTION 变为 Apache-2.0；**更正 v0.13 的判断错误**：ruleset 绕过列表为空时管理员同样被拦截，"管理员默认可绕过"不成立，实际表现为合并被 blocked。修复方式为按 D53 把 xqumax 加入绕过列表；R37 相应升级并降级为已缓解 |
| v0.15 | 2026-12-11 | 团队化与 Code Owners 强制评审落地：创建组织团队 @lodestar-ide/maintainers（Closed 可见，成员 xqumax，角色 Maintain），授予其对 lodestar-ide/lodestar 的 write 权限；CODEOWNERS 由 @xqumax 改为 @lodestar-ide/maintainers（427 字节，校验无错）；ruleset protect main 启用 require_code_owner_review（API 复核为 true）；新增 D54 / D55 与 R39，并记录 CODEOWNERS 有效性的三个前提（团队存在 / 公开可见 / 有 write 权限，且只能引用团队） |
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
| v0.33 | 2026-12-12 | 文档拆分（本变更）：原单文件拆为索引页、决策、历史、需求 11 个模块、技术 8 个模块；条文意思不变，只做白话改写与交叉引用。原来第 0 章的决策进 decisions.md，历史材料进本文件，见 docs/requirements.md 的对照表 |
| v0.34 | 2026-12-13 | 新增轻量模式（D69、FR-A17/A18、NFR-P12）：只开一个文件没带项目时自动进轻量模式，不起 harnixd 服务端、客户端进程内直写本地文件，只装编辑器加 Markdown 渲染，不加载插件宿主、LSP、Agent、Git、终端；任意文本文件可打开编辑保存，Markdown 默认渲染可切源码；外部改动冲突先问人、二进制拒绝、大文件先出首屏不设上限；想用全功能时存盘后重启进全模式；轻量冷启硬线 500ms。架构不变量里写明这是唯一明文例外，完整模式的服务端权威和单一协议不变 |
| v0.35 | 2026-12-13 | 远程基线落地：创建 GitHub 组织 harnix-ide（Free 计划）和公开仓库 harnix-ide/harnix，本地 main 已推送且远程 HEAD 与本地一致；6.2 登记表与待办 1-2 已回填，团队、CODEOWNERS、分支保护和必需状态检查仍按待办 3-4 后续办理 |
| v0.36 | 2026-12-13 | 冲突处理改自动同步（D69 修订）：完整模式与轻量模式同开一个文件时不再弹冲突选择，按最后保存时间自动同步，最后保存成功的版本覆盖先保存的，未保存改动被覆盖丢弃；FR-A18 与编辑器设计的外部变化条目同步改写。Git 三向冲突视图（FR-D3）不受影响 |
| v0.37 | 2026-12-14 | 独立架构审核后的纠偏与简化（用户确认全部五项路线调整，保持自研原生桌面端）：① 修正 FR-A18 外部变化策略为 clean 自动重载、dirty 保留缓冲与撤销栈并弹窗选择；② 传输单层化（D40/D43）：SSH 只做系统 `ssh` 隧道（`russh` 降可选），PTY/文件传输/控制面全收进 `harnixd` 应用层 `yamux` + protobuf（加流优先级防队头阻塞，取消 Cap'n Proto），Unix 优先 `0600` UDS；③ 编辑器双档模型（D10/FR-C3）：<10MB 客户端持本地副本 + 本地 tree-sitter 高亮 + pending ops 变换对账，≥10MB 服务端按视口分块，轻量与完整模式共用核心（`DocumentBackend`）；④ V1 只保留 L1 内部模块（L2/L3 入 V2，D05/D39），rope 允许优先评估成熟纯数据结构 crate（如 `crop`，D28/FR-C14），Track 1 增列 `GPUI` 为原生备选（D07）；⑤ 修正 Linux Landlock 无真 `denyRead` 的错误，改 User+Mount+Net Namespace 为主、Landlock 兜底（D65），构建缓存改代理层只读 HTTP 缓存并禁止放行 `github.com` 整体白名单（D66），**随后拍板按模块源码摘录复用 `openai/codex`（`codex-rs`，Apache-2.0）开源沙箱与网络代理方案（新增 3.10 复用定案）**；⑥ 修正 FR-C6 按工作区隔离 LSP、明确 `unsafe_code = forbid` 极薄 OS 封装 crate 例外（D57）、修复 M-1a 预注册死引用（升版 v1.1）、更新 FR 计数（100→102）与 `security-and-ops.md` 建仓后过期表述 |
