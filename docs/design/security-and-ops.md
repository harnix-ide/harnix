# 安全机制与仓库运维（技术）

这里装仓库怎么运作和安全机制怎么落地：CI 三条命令和状态检查怎么设、分支保护的目标配置、团队和 CODEOWNERS 的前提、发布账号的现行规则、更新包验签怎么走。安全类机制（沙箱两档、审批令牌、审计哈希链、脱敏加密、数据三模式落地）做一页汇总索引，细节在 `docs/design/agent.md` 和决策文件里，这里只给入口，不重复抄条文。

## 安全机制索引

- 沙箱机制与降级（复用 `openai/codex` 沙箱模块：Linux `bwrap`+`seccomp`/Landlock 兜底、Windows WSL2+`windows-sandbox-rs`、macOS `.sbpl`）、读拒绝、环境清洗、执行面枚举：见决策 D65、`docs/design/reuse-research.md` 3.10 节与 `docs/design/agent.md` 的命令权限部分。
- 构建通路、代理层只读 HTTP 缓存、凭据代理、授予画像：见决策 D66。
- Unix `0600` UDS 本地端点、流优先级防队头阻塞：见 `docs/design/protocol.md`。
- 审批令牌绑动作哈希、快照存沙箱外、审计写前脱敏：见决策 D67。
- 审计防篡改（序号哈希链、链头 checkpoint）与凭据保管状态机：见决策 D61。
- 数据出端三模式：见决策 D60；指标和承诺条文在 `docs/requirements/nonfunctional.md`。

## crates.io 用户名规则（原 1.5.2 前半）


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

## 发布账号的现行规则

**实测（2026-12-11）：crates.io 登录名绑定 GitHub 用户名，且既有账号无改名入口**

当前发布账号登录名为 xqumax（与 GitHub 用户名一致），显示名改名为 harnix 为迁移待办。据此确定 crates.io 的两条身份字段：

| 字段 | 来源 | 本项目取值 | 能否单独修改 |
| --- | --- | --- | --- |
| 登录名（login，crates.io 命名空间） | GitHub 用户名 | xqumax | 既有账号登录名锁定，改名要新建账号并在注册时自选（见下方说明） |
| 显示名（name） | GitHub 显示名 | 待改 harnix | **是**——改 GitHub 显示名后退出重登 crates.io 即同步（待办） |

由此修正一条操作规则：

- **对 crate 添加所有者的消歧前缀是 cratesio:xqumax**，与品牌改名无关（登录名不随品牌改，显示名改 harnix 后亦然）；原「不是 cratesio:lodestar」的消歧结论不变。
- 本账号 github_username_matches=true，不带名称不一致标记（该标记只会出现在 github.com/harnix 那位同名者身上）。
- 若未来发布账号必须以 harnix 作为 crates.io 登录名，只能新建账号并在注册时自选用户名；既有账号无此路径。
**发布前置条件（2026-12-11 已全部满足）**

- crates.io 账号邮箱：已添加并验证。
- crates.io publish token：已创建（publish-token，3 个月有效期）。
- token 值只在创建时显示一次，crates.io 仅存哈希——需由账号持有者本人保管（本地 cargo login 凭据或口令管理器），不进仓库、不进 CI 明文、不进聊天记录。

**CI 凭据策略（D51）**

首选 **crates.io Trusted Publishing（OIDC）**：由 GitHub Actions 以 OIDC 身份向 crates.io 换取短期发布凭据，CI 不需要长期 token，也就不存在 3 个月轮换问题——这与已建成的组织 `harnix-ide` 和仓库 `harnix-ide/harnix`（2026-12-13 创建）配套（trusted publisher 按 仓库 + workflow 维度配置）。当前 token 已具备 trusted-publishing scope，V2 对外发布时再按 D51/D64 配置。

在 Trusted Publishing 配置完成前，CI 暂用 CARGO_REGISTRY_TOKEN 环境变量注入 publish-token；因该 token 3 个月过期，需建立轮换提醒（见 R36）。

**GitHub 组织与仓库现状（2026-12-13 更新）**：组织 harnix-ide 和仓库 harnix-ide/harnix 已创建并推送（D68 的“待创建”只是当时的状态）；分支保护配置仍按本节待办后续办理。LICENSE 采用 Apache-2.0 逐字原文（D52 许可证部分继续有效，商业化复核见 OQ-4）。

---
## 6.2 本地基线（v0.28 重初始化，D68；取代 v0.13 外部基线）

v0.28 起本节以本地工作区实态为准。**不存在 `lodestar-ide/lodestar` 仓库，不存在任何 GitHub 组织、团队、ruleset 或 CODEOWNERS 基线**；旧组织 id、旧 CI 运行号、旧分支保护配置等一律作废，不再引用。GitHub 组织 `harnix-ide` 已于 2026-12-13 创建（Free 计划），仓库 `harnix-ide/harnix` 已创建并推送本地提交（见下表）；团队、ruleset 和 CODEOWNERS 仍按本节待办后续办理。

**GitHub 与 crates.io（当前状态）**

| 项 | 值 |
| --- | --- |
| GitHub 组织 | **已创建（2026-12-13）**：`harnix-ide`，Free 计划，归属个人账号 xqumax；创建前的空闲核验记录在 `docs/history.md` 的 1.5.1 节 |
| GitHub 仓库 | **已创建并已推送（2026-12-13）**：https://github.com/harnix-ide/harnix（Public，默认分支 main，空仓库创建后推送本地提交，远程 HEAD 与本地一致） |
| 本地仓库 | 本地工作区（git，main）跟踪 origin/main；后续推送以本地为准，远程是已建仓库的镜像 |
| crates.io 账号 | 个人账号不变：登录名 `xqumax`、显示名待改 `harnix`（见本文件“发布账号的现行规则”节）；与组织/仓库无关 |
| crates.io 凭据 | V1 零发布（D64），全部 crate `publish = false`；旧静态 publish-token 不续期，V2 对外发布时按 D51 重新签发并走 Trusted Publishing |

**仓库文件基线（本地已初始化）**

| 路径 | 说明 |
| --- | --- |
| `Cargo.toml` | workspace 根清单（resolver 3、edition 2024、`rust-version = "1.100"`、`workspace.lints` 含 `unsafe_code = forbid` 与 Cargo lint `unused_dependencies`；注：后续 OS 沙箱/PTY 等底层系统调用单独进极薄封装 crate 并单列审计，其余业务/核心/协议 crate 保持禁 `unsafe`） |
| `Cargo.lock` | 锁定 workspace 依赖（骨架阶段无外部依赖，本地构建生成） |
| `rust-toolchain.toml` | 锁定 Rust 1.100.1 + rustfmt / clippy 组件（D57 修订，v0.29） |
| `crates/harnix-core/Cargo.toml` | 首个 crate 清单（`publish = false`，D64） |
| `crates/harnix-core/src/lib.rs` | 文档模型基元：字节偏移 ↔（行，UTF-16 列）映射（`LineMap` / `TextPosition`），含 5 个单测及 1 个 proptest 不变量测试（FR-A15） |
| `docs/requirements.md` | 索引页（原单文件拆分后保留原路径，见顶部对照表） |
| `docs/decisions.md` | D01-D69 决策原文 |
| `docs/history.md` | 历史记录（变更记录、命名史实等） |
| `docs/requirements/*.md` | 需求侧 11 个模块文件 |
| `docs/design/*.md` | 技术侧 8 个模块文件 |
| `docs/spikes/M-1a-preregistration.md` | M-1a 预注册判据：Track 0–4 与 NFR 测量口径（已冻结 v1.1，v0.37 按审核修订） |
| `docs/spikes/track2-large-file-rendering-research.md` | 大文件渲染成熟方案调研（第 2 轨设计要求的依据，不设上限） |
| `experiments/m1a/corpus_gen.py` | M-1a 确定性语料生成器（参数已冻结，语料文件不入仓） |
| `README.md` | 产品定位、架构、仓库结构、标识符表与文档索引 |
| `LICENSE` | Apache-2.0 逐字原文（附录版权行为 Copyright 2026 The Harnix Authors） |
| `NOTICE` | 第三方归属说明；当前无随包分发的第三方二进制，老条目随远程基线一并作废 |
| `.github/workflows/ci.yml` | fmt / clippy / test 三个 job（clippy 带 `-D warnings`，concurrency 按 ref 取消旧运行），与本地三条命令同名同口径 |
| `CONTRIBUTING.md` | DCO（Signed-off-by）要求与本地验证命令（6.2 旧待办 5 已落地） |
| `vendor/licenses/Apache-2.0.txt` | Apache-2.0 逐字原文（NOTICE 引用） |

**尚未在 GitHub 生效的仓库配置（已建仓，按待办 3–4 补齐）**

*分支保护（目标配置，在已建仓库 `harnix-ide/harnix` 上以 ruleset `protect main` 落地）*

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
| 状态检查 | 在已建仓库上把 fmt / clippy / test 设为必需状态检查（context 与 job 名一致，见 R40） |

*团队与代码所有权（目标配置，在 `harnix-ide` 组织内落地）*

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
| 工作流 | `.github/workflows/ci.yml`（push 与 PR 均触发，job 名为 fmt / clippy / test 且保持稳定） |
| fmt | `cargo fmt --all -- --check` |
| clippy | `cargo clippy --workspace --all-targets -- -D warnings` |
| test | `cargo test --workspace --all-features` |
| 本地复现 | 三条命令与工作流完全一致，本地全绿才算基线成立；必需状态检查待按待办 4 在 `harnix-ide/harnix` 启用 |

**桌面端测试包**

推送 `v*` 标签会触发 [package.yml](../../.github/workflows/package.yml)：三个平台各自编译并打出绿色压缩包，运行完成后创建对应的 GitHub Release，把 ZIP 挂成附件，可在仓库 **Releases** 页面直接下载。也可以在 GitHub 的 **Actions → Package desktop → Run workflow** 手动触发，那种方式只把 ZIP 传到该次运行的 **Artifacts**，不创建 Release。

| 平台 | 下载文件 | 解压后怎么用 |
| --- | --- | --- |
| macOS Apple Silicon | `Harnix-macos-arm64.zip` | 打开 `Harnix.app` |
| macOS Intel | `Harnix-macos-x86_64.zip` | 打开 `Harnix.app` |
| Windows x64 | `Harnix-windows-x64.zip` | 把 `harnix.exe` 和 `harnixd.exe` 放在同一目录，运行 `harnix.exe` |

每个平台都会解压成品，运行 `harnix --check-connect`，确认客户端能拉起同包的服务端并完成握手。全文搜索需要本机装好 ripgrep，确保服务端能找到 `rg`。

这些包只供测试。Windows 的 ZIP 是绿色包，解压后两个 exe 放在同一目录直接运行 `harnix.exe`，不需要安装。macOS 使用临时签名，未做 Apple 公证，Windows 未签名，系统可能拦截打开。工作流不会推送更新。

**待办**

1. ~~**创建 GitHub 组织**~~ → **已完成（2026-12-13）**：`harnix-ide` 已创建，地址登记在本节与索引页现状段；`docs/history.md` 的核验表保持历史原样。
2. ~~**创建仓库**~~ → **已完成（2026-12-13）**：`harnix-ide/harnix`（Public、默认分支 main）已创建并推送本地 `main`，远程 HEAD 与本地一致。
3. **建团队与 CODEOWNERS**：创建 `@harnix-ide/maintainers`（Closed + write），再添加 `.github/CODEOWNERS` 指向该团队并确认文件页无 errors。
4. **配置分支保护**：按上表建 ruleset `protect main`，并把 fmt / clippy / test 设为必需状态检查；验证首次 CI 全绿后回填运行结果。
5. **crates.io 显示名**：把显示名改为 harnix（登录名 xqumax，见本文件“发布账号的现行规则”节）；V1 零发布期间不配置 Trusted Publishing、不续用静态 token（D64/D51）。
6. ~~**补贡献者合规**~~ → **已完成（v0.28 本地）**：`CONTRIBUTING.md` 已写明 DCO（Signed-off-by）要求；CI 的 DCO 检查待远程仓库建立后随工作流增补，在此之前不公开接受外部 PR 或由所有者逐个确认。

---
