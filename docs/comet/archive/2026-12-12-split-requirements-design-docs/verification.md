---
generated_from_state_version: 11
---

# 验证

## 当前结果

- 结果: **已归档**
- 验证情况: **已完成检查，验证结果已确认**
- 目标周期: 1
- 迭代: 2
- 验证器尝试次数: 1
- 完成时间: 2026-12-12T00:43:28.492Z
- 摘要: 独立核查 A1-A8 全过：编号无丢失（含原 1.5.2 前半段 260-272 行逐字补回 docs/design/security-and-ops.md:16-28），6 处旧 1.5.2 引用已改指，其余 1.5.2 字样经语义判断为变更记录历史行或经索引对照表可达；索引页末尾改动清单 9 项（docs/requirements.md:114-128）与归属抽查记录 10 条（:130-145）与实际改动对得上；63 行未逐字保留全部落标题/文档头/6.2 清单/死引用改写/文末时点类别。

## 验收

| 编号 | 结果 | 来源 | 验收项 | 原因 |
| --- | --- | --- | --- | --- |
| A1 | passed | brief.md | A1：无丢失。用编号清单核对：68 条决策、100 条 FR、48 条风险、11 条 NFR-P 和 OQ/G 编号在新文档里一个不少，编号不变。 | 亲自以 git show HEAD:docs/requirements.md（1355 行）编号集对照新文档：D 条文行 68=68（docs/decisions.md）、FR 条文行 100=100（docs/requirements/ 各文件）、R 条目 48 条（docs/requirements/risks.md:9-56）、NFR-P 11 条（docs/requirements/nonfunctional.md）、OQ-1~19 与 G-01~17 均无缺失无新增；原 1.5.2 前半段 260-272 行逐字在 docs/design/security-and-ops.md:16-28（用户名合法性表在 24-28 行） |
| A2 | passed | brief.md | A2：按模块有归属。七个能力域在需求侧、技术侧都有对应文件或章，模块清单与第 2 章能力域总览对得上，没有无家可归的章节。 | docs/requirements.md:13-31 文档地图所列需求侧 11 文件+技术侧 8 文件全部存在；docs/requirements/overview.md:56-58 写七个能力域共 100 条 FR、:70 起原始需求映射表在；A-G 七域需求侧各有文件（platform/plugins/editor/vcs/debugging/agent/remote.md），技术侧对应文件齐 |
| A3 | passed | brief.md | A3：引用不断链。脚本检查仓库内全部相对链接和交叉引用，零死链；README、`AGENTS.md`、`docs/spikes/` 里的旧引用已同步。 | 自己跑检查：markdown 相对链接 2 个全存活，反引号路径引用 109 个中除 docs/spikes/M-1a-preregistration.md:15,168 两个 HEAD 已有的未来产出路径（track-N 报告、D01 ADR）外全存活且 spikes 未被本变更改动；6 处旧 1.5.2 引用已改指（docs/requirements/platform.md:23、docs/history.md:86-87、docs/design/security-and-ops.md:72,145,149）；其余 1.5.2 字样为 docs/history.md:141,142,154,159 变更记录历史行，README.md:51 的 see spec 1.5.2 经 README.md:3 索引页链接→docs/requirements.md:39 对照表→docs/design/security-and-ops.md:13 节可达；README.md:3,15-19 与 AGENTS.md:13,19 已同步新结构 |
| A4 | passed | brief.md | A4：原路径可达。`docs/requirements.md` 拆完仍可达且能说明新文档在哪（索引或正文按 Q2 定），任何旧链接点进来不落空。 | docs/requirements.md:1-5 是索引页并说明原单文件 v0.32 已拆，:7-31 地图可跳 decisions/history/requirements/design，:33-51 旧章节对照表说明每个旧位置去哪 |
| A5 | passed | brief.md | A5：历史可查。被推翻的假设、OQ 收口结论、变更记录、命名占用史实在新结构里找得到，且明确标为历史记录，不冒充现行口径。 | docs/history.md:3 开头声明本文件都是历史记录不代表现行口径；:5 被推翻假设表、:25 OQ 收口（0.2）、:44 缺口收口 G 表、:69 命名占用核验（1.5.1）、:100 第 8 章 OQ 收口表、:128 附录 C 变更记录均在 |
| A6 | passed | brief.md | A6：意思没变、说法变白话。逐条比对拆分前后正文：决策、需求条文、指标数字和验收口径的意思不变；允许的改动只有标题层级、归属搬动、交叉引用，以及按 `AGENTS.md` 白话规矩改说法、给术语加白话解释。差异清单逐项能说明改的是说法不是意思。 | 逐行对照 HEAD 原文 1355 行：非空行未逐字保留 63 行=47 标题行+16 非标题行；标题行中 45 行核心标题在新文件找到，仅总标题换成 docs/requirements.md:1、1.5.2 标题缩为 docs/design/security-and-ops.md:13（正文 16-28 逐字）；16 非标题行是文档头 8 行（改成 docs/requirements.md:3-5 状态段）、6.2 文件清单 1 行（改 docs/design/security-and-ops.md:84-88 五行）、死引用改写 6 行（见 A3）、文末时点行 1 行，无条文行丢失、指标数字未变（如 NFR-P5，docs/requirements/nonfunctional.md:15），与 docs/requirements.md:114-128 改动清单 9 项逐项对得上 |
| A7 | passed | brief.md | A7：分界一致。随机抽查每章归属是否符合 Q4 定的界线（例如协议机制在技术侧、验收口径在需求侧），抽查结果记录在案。 | docs/requirements.md:130-145 归属抽查记录 10 条在案；亲自复核落点全对：协议帧/多路复用 docs/design/protocol.md:7-10、NFR-P5 指标 docs/requirements/nonfunctional.md:15、命令权限十二点 docs/design/agent.md:30、里程碑判据 docs/requirements/milestones.md:24、SSH 通道 docs/design/remote.md:23、R43 docs/requirements/risks.md:51、SVN 定案 docs/design/plugins.md:44、FR-C1 docs/requirements/editor.md:11、分支保护/CODEOWNERS docs/design/security-and-ops.md:101,120、模型绑定覆盖链 docs/requirements/agent.md:73,118 |
| A8 | passed | brief.md | A8：仓库照常通过。`cargo fmt --check`、`cargo clippy -D warnings`、`cargo test` 三条命令仍全绿（存量代码未动）。 | 复用派发包 runtimeChecks 绑定证据：fmt-check、clippy-check、test-check 三条均 passed、exit_code=0；git status 确认 crates/、Cargo.toml、rust-toolchain.toml 无改动，存量代码未动 |

## 检查

| 检查 | 命令 | 工作目录 | 状态 | 退出码 | 耗时 |
| --- | --- | --- | --- | ---: | ---: |
| cargo fmt --check | fmt --all -- --check | . | passed | 0 | 628 ms |
| cargo clippy -D warnings | clippy --workspace --all-targets -- -D warnings | . | passed | 0 | 592 ms |
| cargo test | test --workspace --all-features | . | passed | 0 | 727 ms |

### Builder 报告的证据

以下为 Builder 报告，不等同于 Runtime 检查凭据或独立验收结果。

- cargo fmt --check: passed — 修复轮执行通过
- cargo clippy -D warnings: passed — 修复轮执行通过
- cargo test: passed — 6 passed
- 编号与死链脚本核对: passed — dead_refs=[]，决策/风险/NFR-P/OQ 无缺失，FR 条文行 100=100
- 逐行缺失核对: passed — 原文 1355 行对新文档：剩 23 行未逐字保留，全部是有意处理类别且已列入改动清单；原 260-272 段已补回
- 已知限制: 条文正文以原样搬迁为主，白话改写落在引言、术语解释、标题和结构行上；个别条文内部的旧章节号引用已逐处改指，索引页保留旧章节对照表兜底。
- 已知限制: docs/spikes 已冻结文档未改判据文字，其旧章节引用经索引页可达。

## 阻塞项

_无。_

## 风险与跳过的工作

- README.md:51 与 docs/spikes 冻结文档里的旧章节号引用靠 docs/requirements.md:33-51 对照表两跳可达，不是直达链接，日后改对照表要小心
- docs/spikes/M-1a-preregistration.md:15,168 的 track-N 报告与 D01 ADR 路径是将来产出文件、当前不存在，本次未改该冻结文档

## 之前的迭代

| 目标周期 | 迭代 | 尝试 | 结果 | 未解决项 | 摘要 | 完成时间 |
| ---: | ---: | ---: | --- | --- | --- | --- |
| 1 | 1 | 1 | fail | A3, A6, A7 | 编号、归属、原路径、历史和仓库三条命令通过，但 1.5.2 前半丢失且多处见 1.5.2 指不到、没有差异清单、没有抽查记录，A3/A6/A7 不通过。 | 2026-12-12T00:39:37.038Z |
| 1 | 2 | 1 | pass | — | 独立核查 A1-A8 全过：编号无丢失（含原 1.5.2 前半段 260-272 行逐字补回 docs/design/security-and-ops.md:16-28），6 处旧 1.5.2 引用已改指，其余 1.5.2 字样经语义判断为变更记录历史行或经索引对照表可达；索引页末尾改动清单 9 项（docs/requirements.md:114-128）与归属抽查记录 10 条（:130-145）与实际改动对得上；63 行未逐字保留全部落标题/文档头/6.2 清单/死引用改写/文末时点类别。 | 2026-12-12T00:43:28.492Z |



## 结论

独立核查 A1-A8 全过：编号无丢失（含原 1.5.2 前半段 260-272 行逐字补回 docs/design/security-and-ops.md:16-28），6 处旧 1.5.2 引用已改指，其余 1.5.2 字样经语义判断为变更记录历史行或经索引对照表可达；索引页末尾改动清单 9 项（docs/requirements.md:114-128）与归属抽查记录 10 条（:130-145）与实际改动对得上；63 行未逐字保留全部落标题/文档头/6.2 清单/死引用改写/文末时点类别。
