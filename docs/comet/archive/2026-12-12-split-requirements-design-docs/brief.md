# 目标

把现在混在一块的 `docs/requirements.md`（v0.32，D01-D68 共 68 条决策、100 条功能需求）拆成两套文档：需求设计文档管“要做什么、做到什么程度算数”，技术设计方案管“怎么做”。两套都按模块组织，内容一条不能丢，编号（D、FR、OQ、R）保持不变，互相能引用、查得到。拆完之后做任何一个模块的开发或查阅，不用再翻那份两千多行的大杂烩。

# 范围

包含：

- `docs/requirements.md` v0.32 全文的结构拆分（见下“来源覆盖”）。
- 拆分后的文件组织、原路径去留、交叉引用和索引，按下方待确认问题定。
- README、`AGENTS.md`、`docs/spikes/` 等处对 `docs/requirements.md` 的现有引用，跟着新结构同步改到仍可达的路径。

拆分后的组织定为：`docs/requirements.md` 留作索引页；68 条决策单独放 `docs/decisions.md`；历史材料单独放 `docs/history.md`；需求侧按能力域拆成 `docs/requirements/` 下 11 个模块文件；技术侧拆成 `docs/design/` 下 8 个模块文件。完整文件清单、各节去向和白话改写规矩见目标规格 `specs/documentation-structure/spec.md`。

不包含：产品决策和需求条文意思的改动。本次只改说法、补术语解释，不改任何一条决策、需求或指标的意思和数字（Q6 已定）。

## 来源覆盖

覆盖边界：`docs/requirements.md` v0.32 全文（含第 9 章附录和文末“下一步建议”），没有范围外豁免。全文已读完。目标文档的具体落点有几处取决于 Q1-Q4 的答案，先标 needs-clarification，确认后逐项改成 covered 并落到目标规格。

| 来源条目与位置 | 读取状态 | 保留内容 | 目标规格位置 | 验收 ID | 覆盖状态 | 原因或替换关系 |
| --- | --- | --- | --- | --- | --- | --- |
| S1：文档头、版本与状态表（开头至第 0 章前） | complete | 名称、版本、适用范围、当前状态口径 | `docs/requirements.md` 索引页的文档头 | A4 | covered | Q2 定为索引页保留原路径 |
| S2：第 0 章决策表 D01-D68 | complete | 68 条决策原文、编号和相互引用 | `docs/decisions.md` | A1、A7 | covered | Q3 定为单独决策文件，两边只引用编号 |
| S3：0.1 被推翻的原始假设表 | complete | 原说法、修正说法、推翻理由 | `docs/history.md` | A5 | covered | Q5 定为单独历史文件 |
| S4：0.2 范围确认 OQ-1 至 OQ-15 | complete | 每项结论和影响 | `docs/history.md` | A5 | covered | Q5 |
| S5：0.3 缺口收口 G-01 至 G-17 | complete | 每项结论和来源 | `docs/history.md` | A5 | covered | Q5 |
| S6：1.1–1.4 定位、用户与场景、范围边界 | complete | 一句话定义、Server+客户端理由、用户与场景、V1 内外范围 | `docs/requirements/overview.md` | A2 | covered | 需求侧总览模块 |
| S7：1.5 命名与标识三节（含 1.5.1 占用核验、1.5.2 crates.io 实测） | complete | 现行标识取值、占用结论、账号规则、史实 | 现行标识取值进 `docs/requirements/platform.md` 开头的命名节；占用核验与账号实测史进 `docs/history.md`；现行账号规则（登录名锁定、显示名待改、owner 前缀）进 `docs/design/security-and-ops.md` 的发布与仓库运维节 | A1、A5 | covered | 同节拆开：现行口径留现行文档，史实进历史文件 |
| S8：第 2 章能力域总览与原始需求映射 | complete | 七个能力域、条数、原始需求到 FR 的映射 | `docs/requirements.md` 索引页的总览节（模块清单以此为准） | A2 | covered | 索引页即总览入口 |
| S9：3.1 系统分层与不变量、3.2 进程模型 | complete | 分层图、五条不变量、六类进程 | `docs/design/architecture.md` | A2、A7 | covered | Q4：实现机制归技术 |
| S10：3.3 协议、3.4 SSH 底座 | complete | 帧格式、protobuf、多路复用、恢复、认证、SSH 通道 | 3.3 进 `docs/design/protocol.md`；3.4 进 `docs/design/remote.md` | A2、A7 | covered | 按主题拆到两个技术模块 |
| S11：3.5 插件三层、3.6 能力与权限模型 | complete | 三层技术与硬规则、能力三元组表 | `docs/design/plugins.md` | A2、A7 | covered | 技术侧插件模块 |
| S12：3.7 技术选型清单 | complete | 每个领域的选型、理由、风险 | `docs/design/architecture.md` 的选型节 | A2 | covered | 并入架构模块 |
| S13：3.8 参考实现对照、3.9 复用专项调研 | complete | opencode-rune 借鉴结论、复用定级表、复用纪律、IME 复查增补 | `docs/design/reuse-research.md` | A2 | covered | 调研类单独成文件 |
| S14：4.1 平台 FR-A1 至 FR-A16 与约束 | complete | 需求陈述、验收口径、域约束 | `docs/requirements/platform.md` | A1、A2 | covered | 需求侧平台模块 |
| S15：4.2 插件 FR-B1 至 FR-B13 与约束 | complete | 同上 | `docs/requirements/plugins.md` | A1、A2 | covered | 需求侧插件模块；宿主职责等机制句按 Q4 归 `docs/design/plugins.md` 并互引 |
| S16：4.3 编辑器 FR-C1 至 FR-C15、约束、4.3.1 语言矩阵 | complete | 同上加语言批次 | `docs/requirements/editor.md`；约束里的机制句（输入状态归属、渲染接口、内核解耦）归 `docs/design/editor.md` 并互引 | A1、A2、A7 | covered | 按 Q4 分流，语言矩阵留需求侧 |
| S17：4.4 版本控制 FR-D1 至 FR-D7、约束、4.4.1 SVN 定案 | complete | 同上加 SVN 方案对比与七条配套约定 | FR 条文进 `docs/requirements/vcs.md`；4.4.1 方案对比与实现约定进 `docs/design/plugins.md` 的 SVN 插件节（SVN 是插件形态）并互引 | A1、A2、A7 | covered | 按 Q4 分流 |
| S18：4.5 调试 FR-E1 至 FR-E5 与约束 | complete | 同上 | `docs/requirements/debugging.md`；受控求值等机制句归 `docs/design/agent.md` 并互引 | A1、A2、A7 | covered | 按 Q4 分流 |
| S19：4.6 Agent 体系 F.1-F.5（FR-F1 至 FR-F32、命令权限模型十二点、角色与模型路由、指令文件与 MCP） | complete | 全部条文含权限模型、覆盖链、交接契约 | 需求承诺面（FR 验收、角色定义、模型绑定覆盖链行为、数据三模式承诺）进 `docs/requirements/agent.md`；机制面（provider 语义层差异与降级、命令权限十二点、沙箱与构建通路、快照位置、MCP 托管）进 `docs/design/agent.md`；两边按编号互引 | A1、A2、A7 | covered | 混写最重的一块，按 Q4 逐条分流 |
| S20：4.7 远程 FR-G1 至 FR-G14 与约束 | complete | 同上 | `docs/requirements/remote.md`；实现约束句归 `docs/design/remote.md` 并互引 | A1、A2、A7 | covered | 按 Q4 分流 |
| S21：第 5 章 NFR（P1-P11、S、R、C、O） | complete | 全部指标、目标值、测量口径、安全承诺条款 | 指标值、目标和安全承诺条文进 `docs/requirements/nonfunctional.md`；达成机制归 `docs/design/security-and-ops.md` 并引用指标编号 | A2、A7 | covered | Q4：值归需求、达成方式归技术 |
| S22：第 6 章里程碑表、依赖顺序、继续/转向判据 | complete | 每里程碑交付物与出口标准、判据原文 | `docs/requirements/milestones.md` | A2 | covered | Q4：里程碑是对外的交付承诺，归需求侧 |
| S23：6.1 V1/V2 裁剪表与推进顺序、6.2 本地基线与待办 | complete | 裁剪决定、推进顺序、本地文件基线、建仓待办 | 裁剪表与推进顺序进 `docs/requirements/milestones.md`；6.2 本地基线、分支保护目标配置、团队与 CODEOWNERS 前提、CI 基线进 `docs/design/security-and-ops.md` | A2 | covered | 承诺部分归需求，仓库运维部分归技术侧 |
| S24：第 7 章风险登记册 R1 至 R48 | complete | 每条风险的影响、概率、缓解措施 | `docs/requirements/risks.md` | A1、A2 | covered | Q4：已知风险与缓解承诺归需求侧 |
| S25：第 8 章待确认问题 OQ-1 至 OQ-19 收口表 | complete | 问题原文、影响面、结论 | `docs/history.md` | A5 | covered | Q5 |
| S26：第 9 章附录 A 术语、B 参考资料、C 变更记录 v0.1-v0.32 | complete | 术语、资料链接、全部历史变更行 | 术语表和参考资料进 `docs/requirements.md` 索引页的共用附录节；变更记录进 `docs/history.md` | A1、A5 | covered | 术语两边共用，只放一份 |
| S27：文末“下一步建议（v0.32）”引用块 | complete | 当时点认定的下一步动作 | 无对应项 | — | background | 时点性内容，拆分后由新文档各自的当前状态取代，不单独保留 |
# 非目标

- 不改任何一条产品决策、功能需求、指标数值的说法（除非 Q6 另定）。
- 不写任何功能代码，不动 `experiments/` 和 `docs/spikes/` 已有实验文档的结论与数值。
- 不建 GitHub 组织和远程仓库，不改分支保护等待办事项的状态。
- 不新立需求文档之外的第二套编号体系。

# 约束与不变量

- 编号冻结：D、FR、OQ、R、G 的编号和条数不变；拆分前后靠编号对照查漏。
- 路径可达：拆完后仓库内对原 `docs/requirements.md` 路径的引用必须仍可达，或已同步改到新位置，不留死链。
- 用语规矩照 `AGENTS.md`：白话直说，不用 AI 腔的套话。
- 所有新文档进 git 随代码版本化（D58 的精神不变），中文撰写。

# 决定

- Q1 文件组织：两边都分模块。需求侧按 A-G 能力域拆文件，技术侧按主题拆文件，`docs/requirements.md` 做索引。
- Q2 原路径：保留 `docs/requirements.md` 作索引页，旧链接不落空。
- Q3 决策基线：D01-D68 单独放 `docs/decisions.md`，需求和技术两边只引用编号，不复制原文。
- Q4 分界：按谁验收分。用户或产品能验收的行为和数字归需求，实现机制归技术。NFR 指标值归需求、达成方式归技术；里程碑与风险登记册归需求侧；6.2 本地基线归技术侧运维部分。
- Q5 历史材料：单独放 `docs/history.md`，只链接不改原文，正文只留现行口径。
- Q6 内容：搬迁加白话改写。意思、编号、数字不变；说法按 `AGENTS.md` 改白话，技术术语第一次出现时用白话解释，术语本身保留。
- 分工：本次不拆子变更，单线一个变更做完。理由：交叉引用和索引互相牵连太紧，拆开协调成本高于收益。

# 开放问题

（无。六个问题已于 2026-12-12 确认，见“决定”。）

# 验收示例

- A1：无丢失。用编号清单核对：68 条决策、100 条 FR、48 条风险、11 条 NFR-P 和 OQ/G 编号在新文档里一个不少，编号不变。
- A2：按模块有归属。七个能力域在需求侧、技术侧都有对应文件或章，模块清单与第 2 章能力域总览对得上，没有无家可归的章节。
- A3：引用不断链。脚本检查仓库内全部相对链接和交叉引用，零死链；README、`AGENTS.md`、`docs/spikes/` 里的旧引用已同步。
- A4：原路径可达。`docs/requirements.md` 拆完仍可达且能说明新文档在哪（索引或正文按 Q2 定），任何旧链接点进来不落空。
- A5：历史可查。被推翻的假设、OQ 收口结论、变更记录、命名占用史实在新结构里找得到，且明确标为历史记录，不冒充现行口径。
- A6：意思没变、说法变白话。逐条比对拆分前后正文：决策、需求条文、指标数字和验收口径的意思不变；允许的改动只有标题层级、归属搬动、交叉引用，以及按 `AGENTS.md` 白话规矩改说法、给术语加白话解释。差异清单逐项能说明改的是说法不是意思。
- A7：分界一致。随机抽查每章归属是否符合 Q4 定的界线（例如协议机制在技术侧、验收口径在需求侧），抽查结果记录在案。
- A8：仓库照常通过。`cargo fmt --check`、`cargo clippy -D warnings`、`cargo test` 三条命令仍全绿（存量代码未动）。