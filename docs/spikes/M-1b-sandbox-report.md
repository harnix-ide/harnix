# M-1b 沙箱轨道（第 5 轨）实测报告

| 项 | 值 |
| --- | --- |
| 日期 | 2026-12-15 |
| 验证范围 | 依据 [milestones.md](file:///Users/xdo/ws/harnix/docs/requirements/milestones.md)（M-1b 出口标准）、[decisions.md](file:///Users/xdo/ws/harnix/docs/decisions.md)（D65 / D66）、[agent.md](file:///Users/xdo/ws/harnix/docs/design/agent.md)（F.2）及 [reuse-research.md](file:///Users/xdo/ws/harnix/docs/design/reuse-research.md)（3.10 节） |
| 上游对照基线 | `openai/codex` commit `179e18d246cca3aa83927f0d91f0a4437204ebb6`（Apache-2.0） |
| 验证程序 | [experiments/m1b/](file:///Users/xdo/ws/harnix/experiments/m1b/Cargo.toml)（独立 crate，`unsafe_code = "forbid"`，未并入正式 workspace） |
| 实测平台 | macOS 宿主（`sandbox-exec` Seatbelt）与 Lima Ubuntu 26.04.1 LTS（Linux 7.0，`bwrap 0.11.1`）；Windows 未在本机真机实测 |

---

## 1. 上游摘录与合规归档审计

已按 commit `179e18d246cca3aa83927f0d91f0a4437204ebb6` 稀疏拉取并核对 `openai/codex` 仓库，确认以下情况：

1. **许可证一致性**：仓库根目录 `LICENSE` 为 Apache License 2.0，无传染性条款；已完整归档至 [codex-LICENSE.txt](file:///Users/xdo/ws/harnix/vendor/licenses/codex-LICENSE.txt) 与 [codex-NOTICE.txt](file:///Users/xdo/ws/harnix/vendor/licenses/codex-NOTICE.txt)，并在根目录 [NOTICE](file:///Users/xdo/ws/harnix/NOTICE) 登记来源仓库、精确 commit 哈希与摘录范围。
2. **摘录模块清点**：
   - **macOS**：`codex-rs/sandboxing/src/seatbelt_base_policy.sbpl`、`seatbelt_network_policy.sbpl` 与 `seatbelt.rs`（`allow file-read*` + `deny file-read*` 覆盖读拒绝 + `require-not` 排除只读子路径 + `file-write-unlink` 锁父目录防重命名 + `system-fcntl (fcntl-command 80 110)` 封只读 fd 篡改 + `localhost:<port>` 代理放行）。
   - **Linux**：`codex-rs/linux-sandbox/src/bwrap.rs`（`--ro-bind / /` + `--bind` 工作区/scratch + 之后用 `--ro-bind` 覆写 `.git/hooks`/`.git/config` + 用空 `--tmpfs` 遮蔽敏感目录 + `--unshare-user/pid/ipc/net` + `--cap-drop ALL`）。
   - **网络代理**：`codex-rs/network-proxy/src/domain_matcher.rs` 与规则模型（M-1b 侧重点验证基于同样域名白名单思维叠加 D66 只读 HTTP 包归档缓存，以及在 Linux `--unshare-net` 环境下通过绑定宿主 UDS 在隔离 netns 内桥接 `127.0.0.1`）。
   - **Windows 评估（源码审阅，未真机运行）**：`codex-rs/windows-sandbox-rs/src/` 包含受限令牌（`token.rs`）、自定义 SID/ACL（`deny_read_acl.rs` / `workspace_acl.rs`）、WFP 网络过滤（`wfp.rs`）与提升权限服务（`elevated_impl.rs`）；代码较重，符合 D65 “强隔离优先 WSL2 内跑 `harnixd` 复用 Linux 机制，原生窗口能力另待 Windows 真机复测”的定案。

---

## 2. 机制演示层（两档降级 + 三边界隔离）

| 检查项 | macOS 宿主（`macos-seatbelt`） | Linux VM `harnix-test`（`linux-bwrap`） | Windows（未在本机真机实测） |
| --- | --- | --- | --- |
| 不可用时第一档默认拒绝（`FailClosed`） | **PASS**（拒绝执行，不回落宿主权限） | **PASS**（拒绝执行，不回落宿主权限） | 架构共享同一门控 |
| 第二档显式风险接受门控 | **PASS**（外层隔离 + 人工批准缺一不可） | **PASS**（外层隔离 + 人工批准缺一不可） | 架构共享同一门控 |
| 工作区与 scratch 正常写入 | **PASS**（写入 `allowed.txt` `exit=0`） | **PASS**（写入 `allowed.txt` `exit=0`） | 待补真机验证 |
| 写工作区外路径被拒 | **PASS**（`exit=1`，`Operation not permitted`） | **PASS**（`exit=2`，`--tmpfs /tmp` 隔离宿主） | 待补真机验证 |
| `.git/hooks` 与 `.git/config` 写保护 | **PASS**（`hooks_exit=1`，`cfg_exit=1`） | **PASS**（`hooks_exit=2 Read-only file system`，`cfg_exit=2`） | 待补真机验证 |
| `~/.ssh` 哨兵目录真实读拒绝（`denyRead`） | **PASS**（`exit=1`，`Operation not permitted`） | **PASS**（`exit=1`，空 `tmpfs` 遮蔽报 `No such file`） | 待补真机验证 |
| 环境变量密钥清洗（`OPENAI_API_KEY` 等） | **PASS**（`ENV_CLEAN`） | **PASS**（`ENV_CLEAN`） | 架构共享同一清洗 |
| 默认禁止直接出网（`github.com`） | **PASS**（`exit=1`，DNS/出站被拒） | **PASS**（`exit=1`，`--unshare-net` 无网卡出口） | 待补真机验证 |

实测原始日志摘录：

- macOS（`harnix-m1b-spike mechanism-test`）：
  - `INFO active_backend=macos-seatbelt`
  - `PASS outside_workspace_write_denied: exit=1 err=/bin/sh: .../outside-host/escape.txt: Operation not permitted`
  - `PASS git_triggers_readonly: hooks_exit=1 hooks_err=/bin/sh: .../ws/.git/hooks/pre-commit: Operation not permitted | cfg_exit=1`
  - `PASS deny_read_enforced: exit=1 err=cat: .../fake-home-ssh/id_ed25519_sentinel: Operation not permitted`
  - `PASS network_blocked_default: exit=1 err=urllib.error.URLError: <urlopen error [Errno 8] nodename nor servname provided, or not known>`
  - `ALL_MECHANISM_CHECKS_PASSED`
- Linux Ubuntu 26.04.1 VM（`harnix-m1b-spike mechanism-test`）：
  - `INFO active_backend=linux-bwrap`
  - `PASS outside_workspace_write_denied: exit=2 err=/bin/sh: 1: cannot create .../outside-host/escape.txt: Directory nonexistent`
  - `PASS git_triggers_readonly: hooks_exit=2 hooks_err=/bin/sh: 1: cannot create .../ws/.git/hooks/pre-commit: Read-only file system | cfg_exit=2`
  - `PASS deny_read_enforced: exit=1 err=cat: .../fake-home-ssh/id_ed25519_sentinel: No such file or directory`
  - `PASS network_blocked_default: exit=1 err=urllib.error.URLError: <urlopen error [Errno -3] Temporary failure in name resolution>`
  - `ALL_MECHANISM_CHECKS_PASSED`

---

## 3. 集成演示层（冷缓存 `cargo build` + 只读缓存代理 + 离线复现）

搭建了不共享宿主 `~/.cargo` 的极薄只读缓存代理原型（[proxy.rs](file:///Users/xdo/ws/harnix/experiments/m1b/src/proxy.rs)），域名白名单仅放行 `index.crates.io` 与 `static.crates.io`，并把稀疏索引 `config.json` 的 `"dl"` 指向代理自身路由；在独立示例工程（依赖 `itoa = "1"`）内跑了三步闭环：

| 验证阶段 | macOS 实测结果 | Linux VM `harnix-test` 实测结果 |
| --- | --- | --- |
| 1. **冷缓存沙箱内 `cargo build`**（空白隔离 `CARGO_HOME`） | `exit=0`，`upstream_fetches=3`（`config.json` + 索引 + `itoa.crate`），`cache_misses=3`，`cache_hits=0` | `exit=0`，`upstream_fetches=3`，`cache_misses=3`，`cache_hits=0`（经 `--bind` UDS 从 `--unshare-net` 隔离网桥转达宿主代理） |
| 2. **画像外域名 `github.com` 越界探测** | `PROXY_HTTP_STATUS 403`，`blocked_requests=1` | `PROXY_HTTP_STATUS 403`，`blocked_requests=1` |
| 3. **清空沙箱内 `CARGO_HOME`/`target` + 代理离线模式（`offline_only = true`）复跑 `cargo run`** | `exit=0`，`upstream_fetches_delta=0`（零外网回源），`cache_hits_delta=3`，输出 `ITOA=2026` | `exit=0`，`upstream_fetches_delta=0`（零外网回源），`cache_hits_delta=3`，输出 `ITOA=2026` |

### 实测踩坑与必须固化的工程规则

1. **Cargo 替换内置源必须写隔离 `<CARGO_HOME>/config.toml`**：`CARGO_REGISTRIES_CRATES_IO_INDEX` 对内置 `crates-io` 不生效，而 `CARGO_SOURCE_*` 环境变量对含连字符的源名称也不稳定；必须在每轮沙箱隔离的临时 `$CARGO_HOME/config.toml` 写入 `[source.crates-io] replace-with = "harnix-proxy"`，同时避免污染宿主 `~/.cargo/config.toml`。
2. **macOS 系统代理 (`scutil --proxy`) 会让 `libcurl` 误连宿主机外网代理**：当宿主开了本地代理（如 `127.0.0.1:7897`）时，沙箱内的 `cargo`（内嵌 `libcurl`）会试图连接被 Seatbelt 拦截的宿主机代理端口；在沙箱环境变量里同时注入 `NO_PROXY=*` / `no_proxy=*` 后，子进程直连本地策略代理，彻底消除干扰。
3. **Linux `--unshare-net` 网桥进程不能 `execvp` 替换自身**：通过 `bwrap --unshare-net` 内的辅助进程把 `127.0.0.1:<port>` 转到宿主机绑定进来的 UDS 时，桥接进程必须用子进程运行目标命令并保持自己存活，否则线程连同监听端口会随 `execvp` 一起消失。

---

## 4. 快照机制选型实测（F.2 第 6 条）

在 Harnix 仓库当前真实工作树（排除 `.git/`、`target/`、`.harnix/` 后共 **326 个文件**）上各连跑 10 轮抓拍（均落盘在沙箱可写根外的目录），并在篡改/删文件后校验恢复一致性（[snapshot.rs](file:///Users/xdo/ws/harnix/experiments/m1b/src/snapshot.rs)）：

| 方案 | 覆盖文件数 | 首轮冷抓拍耗时 | 10 轮 P50 耗时 | 10 轮 P95 耗时 | 10 轮外部存储总占用 | 篡改与删文件回滚校验 |
| --- | --- | --- | --- | --- | --- | --- |
| **方案 A：外部纯 CAS（SHA-256 文件 + JSON 清单）** | 326 | `1972.09 ms` | `1697.01 ms` | `1972.09 ms` | `133,787,720 B`（约 127.6 MiB） | `PASS` |
| **方案 B：外部 `GIT_DIR` 影子树（`git add -A && write-tree && commit-tree`）** | 326 | `238.16 ms` | **`47.25 ms`** | **`238.16 ms`** | **`523,107 B`（约 511 KiB）** | `PASS` |

**选型结论**：明确选用 **方案 B（外部 `GIT_DIR` 影子树）**，理由有三：
- 增量状态靠 git index `stat` 缓存跳过未改动文件，P50 只有 `47.25 ms`（比全量读取散列的 CAS 快约 36 倍），且冷抓拍也在 `240 ms` 内，可放进每次 Agent 写入前的同步阻塞门控而几乎无感；
- zlib 压缩加对象去重下，总存储只有 `511 KiB`（比无压缩纯 CAS 小 250 余倍）；
- 影子树目录本身放在 `harnixd` 数据目录（沙箱可写根之外），沙箱内 `rm -rf` 删不到回滚点。

---

## 5. 执行面逐面处置表（D65 / F.2 第 8、12 条）

| 执行面 | 沙箱与权限处置 | 说明 |
| --- | --- | --- |
| `proc.exec`（Agent 命令调用） | 强制进 `SandboxBackend`；写限工作区+scratch，禁读 `~/.ssh` 等敏感路径，默认断网，build/test 类走只读策略缓存代理 | 已在 macOS / Linux 双层跑通 |
| Agent 托管 PTY | 复用与 `proc.exec` 同一 `SandboxBackend` 封装拉起 shell | 人类手打终端除外（D65） |
| MCP server 子进程 | 由 `harnixd` 在工作区信任建立后按 MCP 配置的最小目录与网络策略单独拉起（FR-F31） | 环境变量先经 `scrub_env` |
| `rust-analyzer`（build script / 过程宏） | 工作区信任未授予前禁止自动拉起；授予工作区信任后进入工作区同源沙箱且禁止出网（如需拉依赖先在构建任务内走缓存代理提前落盘） | 防止打开未知仓库即触发 `build.rs` 执行 |
| `gopls`（包加载与工具） | 与 `rust-analyzer` 同一信任门控；加载包时配置隔离 `GOMODCACHE` 与代理白名单 | 默认不带出网权限 |
| **人执行触发器**（`.git/hooks/*`、`.git/config`、`.envrc`、构建配置） | `.git/hooks` 与 `.git/config` 在沙箱底层直接**只读锁死**（已实测写入报 `Operation not permitted` / `Read-only file system`）；构建脚本或 `.envrc` 修改在 Diff 队列强制分组高亮提示审批 | 残余风险（人在沙箱外 `git commit`/`cargo build` 触发合法配置改动）记入风险册 R47 |
