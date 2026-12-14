# NFR-P1 / NFR-P12 预检 / NFR-P3 实测报告

| 项 | 值 |
| --- | --- |
| 结论 | **NFR-P1 达标（`P95 = 593.62 ms < 1.5s`）；NFR-P3 原型达标（合计中位 `111.15 MiB < 600 MB`，注记不含完整 `harnixd` 外围线程）；NFR-P12 预检（重编辑原型 `P95 = 643.21 ms`，说明 M1 轻量模式需独立薄壳以压进 `500 ms`）** |
| 判据依据 | `docs/requirements/nonfunctional.md` 5.1 节；`docs/spikes/M-1a-preregistration.md` v1.1 第 7 节（已冻结） |
| 原型位置 | [experiments/m1a/track12/src/main.rs](file:///Users/xdo/ws/harnix/experiments/m1a/track12/src/main.rs)（真实 macOS Metal 窗口；与 Track 1/2 共用原型） |
| 测量日期 | 2026-12-14 |

## 环境记录（附录 A）

| 字段 | 值 |
| --- | --- |
| 日期与测量者 | 2026-12-14；AI 在真机 macOS Metal 桌面执行自动化实测 |
| 主机（CPU / 内存）与 OS 版本 | Intel(R) Core(TM) i5-1038NG7 CPU @ 2.00GHz；16 GiB RAM；macOS 26.5.1 (Build 25F80, x86_64) |
| 存储介质与型号 | 本机内置 PCI-Express NVMe SSD |
| GPU 型号与驱动版本 | Intel Iris Plus Graphics（动态显存上限 1536 MB，Metal 3） |
| 网络 | 本机离线测试 |
| `rune` 消费快照 rev | `anomalyco/rune` `dev` 分支 `ae4d6ab25fc0e73576005435a2f52af0942fe314`（搭配 `crop 0.4.3`） |
| 数据集与 SHA-256 | 1. 空工作区文件（0 B）：`/tmp/harnix-empty.txt`<br>2. `README.md`：sha256=`cf5d4e5b3dc070c06bd9f1ac757ff0c1197dbad30bd5bfee8e6c446efbd2b316`<br>3. 三目录 20 万行空闲内存数据集（共 `202` 文件 / `200,556` 行 / `15,333,586` B）：`repo-100k`（sha256=`e35e8c03c01c036da8d1515164b1100be1b53906fcaca172ebb1b869b98cbd83`）+ `lines-100k.txt`（sha256=`7881de67c6d1c1f3479e3784457301cb05705e32c55d86ad7116c5ceecd29ba6`）+ `crates/harnix-core/src/` |
| 测量命令 | `experiments/m1a/track12/target/release/harnix-track12-spike --measure-startup <file>`<br>`experiments/m1a/track12/target/release/harnix-track12-spike --measure-idle-rss repo-100k lines-100k.txt crates/harnix-core/src`<br>`experiments/m1a/track12/target/release/harnix-track12-spike --measure-daemon-rss repo-100k lines-100k.txt crates/harnix-core/src` |

> 测量口径说明：
> - **真实 Metal 首帧**：`--measure-startup` 在 `main()` 首行记时，拉起真实 macOS `rune::App` Metal 窗口；通过 `Tx::after_presented` 等待直到 **`PresentedOutcome::Presented(Some(Instant))`**（第 1 次尝试 Metal 跳过未上屏时返回 `Discarded` 会继续重试，不把未显示的帧算作完成，全部样本均在第 2 次 `Presented` 确认显示上屏后退出并计时）。
> - **着色器缓存命中口径**：按预注册第 7 节要求，每组先预热运行 1 次（使 Metal 着色器缓存与 OS 页缓存就绪），再连续测 10 次。

## 1. NFR-P1 冷启动（空工作区，目标 `< 1.5s`）

| 轮次 | 冷启到 `Presented` 耗时（ms） | RSS（KiB） | `Presented` 重试次数 |
| --- | --- | --- | --- |
| 预热 | 440.47 | 64,152 | 2 |
| 01 | 562.58 | 64,232 | 2 |
| 02 | 593.62 | 64,156 | 2 |
| 03 | 552.94 | 63,944 | 2 |
| 04 | 526.77 | 64,140 | 2 |
| 05 | 503.70 | 64,064 | 2 |
| 06 | 529.09 | 64,024 | 2 |
| 07 | 506.28 | 64,104 | 2 |
| 08 | 478.85 | 64,124 | 2 |
| 09 | 535.06 | 64,204 | 2 |
| 10 | 519.90 | 64,192 | 2 |

- **汇总**：`min = 478.85 ms`，`median = 527.93 ms`，**`P95 = 593.62 ms`**，`max = 593.62 ms`，中位内存 `62.63 MiB`。
- **对照 `NFR-P1`（`< 1,500 ms`）**：**通过**（P95 仅占目标预算的 `39.6%`，留有约 `906 ms` 余量供正式桌面壳初始化；注记本原型只含单编辑器视图，不含未来完整 IDE 侧边栏与配置读取）。

## 2. NFR-P12 预检（轻量模式参考：重编辑原型直接打开 `README.md`，目标 `P95 < 500 ms`）

用同一套**完整重编辑原型**直接打开 `README.md` 做参考基线：

| 轮次 | 启动到 `Presented` 耗时（ms） | RSS（KiB） | `Presented` 重试次数 |
| --- | --- | --- | --- |
| 预热 | 593.10 | 66,580 | 2 |
| 01 | 553.79 | 67,012 | 2 |
| 02 | 562.59 | 66,780 | 2 |
| 03 | 565.55 | 66,504 | 2 |
| 04 | 520.32 | 66,748 | 2 |
| 05 | 586.99 | 66,692 | 2 |
| 06 | 578.15 | 66,568 | 2 |
| 07 | 549.56 | 66,732 | 2 |
| 08 | 643.21 | 66,712 | 2 |
| 09 | 607.34 | 66,704 | 2 |
| 10 | 556.33 | 66,720 | 2 |

- **汇总**：`min = 520.32 ms`，`median = 564.07 ms`，**`P95 = 643.21 ms`**，`max = 643.21 ms`，中位内存 `65.15 MiB`。
- **工程含义**：NFR-P12 硬线随 **M1 轻量模式原型**验收（当前不卡 M-1a）。重编辑原型已经跑到 `564 ms`，M1 落地轻量模式时去掉 IDE 冗余控件与等待第 2 次 `Presented` 跳过首帧的初始化开销（参考首轮 `Discarded` 首帧发生在 `282.23 ms`），压进 `500 ms`（冲刺 `300 ms` 优档）具备明确空间。

## 3. NFR-P3 空闲内存（3 目录 / ≥20 万行稳态，目标本体 `< 600 MB`）

在同一批 3 个目录（`202` 个文件 / `200,556` 行 / `15,333,586` 字节）全部载入 `crop::Rope` 后，各自稳态驻留 3 秒并用 `ps -o rss=` 采样：

| 进程形态 | 轮次 1 (KiB) | 轮次 2 (KiB) | 轮次 3 (KiB) | 中位数 (MiB) | 最大值 (MiB) |
| --- | --- | --- | --- | --- | --- |
| 桌面客户端原型（真机 Metal 窗口） | 88,916 | 88,820 | 88,628 | **86.74 MiB** | 86.83 MiB |
| 无头服务端存储原型（纯 `Document` 持有） | 24,996 | 24,496 | 25,048 | **24.41 MiB** | 24.46 MiB |
| **双端原型合计** | — | — | — | **111.15 MiB** | **111.29 MiB** |

- **对照 `NFR-P3`（本体 `< 600 MB`）**：**通过**。当前原型双端合计中位 RSS 仅 `111.15 MiB`（为 600 MB 上限的 `18.5%`）。
- **诚实差距说明**：无头服务端原型只包含 `crop::Rope` 文档集合驻留，未包含正式 `harnixd` 的 `yamux`/控制面连接、文件监视（notify）、tree-sitter 语法树缓存与审计日志写入线程，预计进入 M1/M2 后需继续盯住增量（当前留有约 488 MB 余量）。
