# ADR 0001：产品形态裁决（D01）与 M-1a 出口定案

| 项 | 值 |
| --- | --- |
| 日期 | 2026-12-14 |
| 状态 | **已签批（2026-12-14 所有者确认，M-1a 正式关闭；按所有者决定先完成轻量 UI 原型确认后再启动 M0）** |
| 依据 | [requirements.md](file:///Users/xdo/ws/harnix/docs/requirements.md)、[decisions.md](file:///Users/xdo/ws/harnix/docs/decisions.md)（D01 / D10 / D40 / D43 / D57 / D59 / D62 / D68 / D69）、[M-1a-preregistration.md](file:///Users/xdo/ws/harnix/docs/spikes/M-1a-preregistration.md) v1.1 |

---

## 1. 裁决结论（直接回答 D01）

1. **保留自研路线，不转向 VS Code 扩展形态**：继续执行 **`harnixd`（无头 Rust 服务端）+ 自研原生桌面客户端（`rune` + `crop`）+ Web/PWA 移动瘦客户端**的三层架构（D01 维持不变）。
2. **保留预注册 `no-go` 兜底路线**：
   - **桌面渲染层兜底（Track 1 回退）**：如果在 **M1 出口** 前的跨平台中文/日文/韩文完整 IME 矩阵实测中，`rune + rune-edit` 出现无法通过适配层绕过的组合态缺陷、或必须自建第二套 `DisplayMap` 视觉映射，按预注册第 2 节二选一触发：**回退 A**（视口复用 `TextEdit` 模型 + 大文件分块外挂）或 **回退 B**（评估切换至原生桌面备选 `GPUI`）。
   - **整体形态兜底（D01 转向开关）**：按 [milestones.md](file:///Users/xdo/ws/harnix/docs/requirements/milestones.md) 第 6 章，未来任意时刻只要连续两个里程碑只还架构债、没有可感知进度，即刻停止自研编辑器内核与桌面壳，保留 `harnixd`、协议、Agent、沙箱与审计底座，以 [probe-extension](file:///Users/xdo/ws/harnix/experiments/track0/probe-extension/README.md) 为起点转向“VS Code 扩展 + `harnixd`”。

---

## 2. 裁决依据：五轨与解耦子任务实测总表

> 下表只写入各分轨报告中实际跑出的数字和真实状态；未实测项标明原因与后续约束，不以经验值冒充实测结论。

| 轨道 / 子任务 | 结论 | 关键实测数据与证据 | 分轨报告 |
| --- | --- | --- | --- |
| **Track 0：VS Code 对照原型** | **已准备待桌面实操（不触发 D01 重审）** | 本机已备齐轻量 Linux VM `harnix-test`（Ubuntu 26.04.1 LTS）、仓库镜像与探针扩展（`/tmp/harnix-probe.vsix`），但六项桌面交互（vim/top/diff/F12/120fps 延迟分档）尚未在 GUI 上运行；2026-12-12 经验预判核心三项可达、扩展 API 预期“需变通”（终端输出难回读、无 UI 树），未触发转向红线 | [track0-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track0-report.md) |
| **Track 1：`rune + rune-edit` IME** | **macOS 英文/中文通过；余项并入 M1 硬门** | macOS 真机实测英文与简体中文拼音**零跳字、零吞字**；初测光标偏移已定位为原型乘法估算误差并用 `TextHighlight::caret` + `rune::text::advance` 修复，经所有者复测确认光标紧跟字尾，**未触发**“复制 `DisplayMap`”回退阈值。日语/韩语、Win11 微软拼音与场景录屏列为 **M1 出口强制补齐项** | [track-1-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track-1-report.md) |
| **Track 2：全规格大文件编辑器内核** | **`go`** | `file-100mb`（104.9 MB / 137.5 万行）：首屏 `1.00 ms`、后台流式全量 `110.46 ms`、10ms 心跳停滞 `2.12 ms`（`< 250ms`）；`singleline-5mb`（单行 5.24 MB）：可见列裁剪 `0.024 ms`、停滞 `1.28 ms`；`lines-100k` 真实 `rune::Runtime` 1800 帧滚动 `P95 = 8.889 ms`，1000 次键入+帧优化后 `P95 = 10.937 ms`（`< 16ms`）；全部语料编辑/撤销/O(log N) 坐标换算通过 | [track-2-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track-2-report.md) |
| **Track 3：系统 `ssh` 单隧道 + UDS** | **`go`** | 在 Lima 2.2.1 Ubuntu 26.04.1 VM 上 5 项全过：10 次冷连 `P95 = 310.88 ms`（`median 258.16 ms < 2s`）；同隧道并发 Control(20次) + PTY + 4 MiB 文件上传（SHA-256 一致）下远端 `0600` UDS 仅 **`1`** 条 `sshd-session`；`known_hosts` 篡改返回 `255` 硬拒绝；`ssh-agent`（`250.36 ms`）与单 VM 双跳 `ProxyJump`（`492.11 ms`，登记 M3 独立双机跳板复测）通过；`SIGKILL` 杀隧道 2s 重连后远端 PTY `bridge_pid=8606`/`bash_pid=8607`/环境变量原样存活 | [track-3-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track-3-report.md) |
| **Track 4：`yamux` + protobuf 防队头阻塞** | **`go`** | `0600` UDS + `yamux 0.13.10`（4 KiB 分片）+ `prost 0.13.5`：握手与未知字段前向保留通过；3 轮×1000 次 P95 中位数：stub `0.0507 ms`、`crop::Rope` `0.0608 ms`、10ms 终端干扰 `0.0492 ms`、58.7 MiB 高压洪水干扰 `0.1204 ms`（全部远低于 `≤ 2 ms`）；64 KiB 快照 `P95 = 0.2995 ms` | [track-4-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track-4-report.md) |
| **`opencode-rune` 解耦评估** | **`go`** | `opencode-search`（commit `2f3114d`）：11/12 核心算法文件 0 改动，改动率 `1.04%`（`≤ 50%`），公共 API 零上游类型，单测 `2 passed`，MIT 许可已入 [vendor/licenses/opencode-rune-LICENSE.txt](file:///Users/xdo/ws/harnix/vendor/licenses/opencode-rune-LICENSE.txt) 与 [NOTICE](file:///Users/xdo/ws/harnix/NOTICE)；`opencode-plugin-spec` 仅作 V2 契约生成模式参照 | [opencode-rune-decoupling-report.md](file:///Users/xdo/ws/harnix/docs/spikes/opencode-rune-decoupling-report.md) |

### 为什么支持保留自研路线（架构判断）

1. **核心技术风险已消解**：原架构评审最担心的三个风险——“100MB/单行 5MB 大文件渲染会假死”、“`rune` 虚拟列表全量键分配拖垮 60fps”、“SSH 通道拥塞或终端刷屏队头阻塞编辑器键入”——在 Track 2 与 Track 4 中均已实测打穿，且找到了明确工程解法（`crop` O(log N) 摘要 + 流式载入 + 横向可见列裁剪 + `virtual_rows_key_with` + `rune::memo` + `yamux` 4 KiB 分片防阻塞）。
2. **远程持久化能力是自研形态的护城河**：Track 3 实测验证了“客户端进程被 `SIGKILL` 强杀后，远端 `harnixd` 托管的 PTY 和状态完整存活，2 秒内通过新系统 `ssh` 单隧道原样接回”，且不增加额外 `sshd` 会话。
3. **单兵节奏可控**：无商业交付 deadline 压力，且 V1 已通过 v0.37 彻底砍掉 L2(WASM)/L3 插件宿主、共享服务端同步和冗余自研底层协议。

---

## 3. NFR-P 复核定稿汇总（依据规格第 5.1 节与预注册第 7 节）

| 编号 | 指标 | 规格目标 | M-1a 实测值 | 状态与口径说明 | 证据报告 |
| --- | --- | --- | --- | --- | --- |
| **NFR-P1** | 冷启动 | `< 1.5s` | `median = 527.93 ms`<br>**`P95 = 593.62 ms`** | 达标。真机 macOS Metal 窗口空工作区 10 次至 `Presented`（缓存命中口径）；原型未含完整侧边栏，余量约 `906 ms` | [nfr-p1-p3-report.md](file:///Users/xdo/ws/harnix/docs/spikes/nfr-p1-p3-report.md) |
| **NFR-P2** | 大文件渲染 | 10 万行稳定 60fps | 1800 帧滚动 `P95 = 8.889 ms` | 达标。真实 `rune::Runtime` + 30s 滚动脚本，心跳最大停滞 `2.65 ms` | [track-2-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track-2-report.md) |
| **NFR-P3** | 空闲内存 | `< 600 MB`（客户端 + `harnixd`） | 客户端 `86.74 MiB` + 服务端原型 `24.41 MiB` = **`111.15 MiB`** | 原型达标（3 目录 / 200,556 行稳态）。服务端原型仅含 `crop::Rope` 文档集驻留，不含未来完整 `harnixd` 外围线程，留有约 `488 MB` 余量 | [nfr-p1-p3-report.md](file:///Users/xdo/ws/harnix/docs/spikes/nfr-p1-p3-report.md) |
| **NFR-P4** | SSH 建连 | `< 2s` | 10 次冷连 `median = 258.16 ms`<br>**`P95 = 310.88 ms`** | 达标（本机 Lima `vz` VM 环境；系统 `ssh -L` + `yamux` + `ControlResp`） | [track-3-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track-3-report.md) |
| **NFR-P5** | 键入延迟 | `P95 < 16 ms` | 传输 `0.061–0.120 ms` + 布局渲染 `10.937 ms` ≈ **`11.06 ms`** | 达标（本地 UDS + `yamux` 哪怕在 58.7 MiB 终端洪水下也仅占 ~0.12 ms；<10MB 文件客户端本地直接编辑并做异步版本对账，FR-C3） | [track-2-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track-2-report.md)、[track-4-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track-4-report.md) |
| **NFR-P6** | LSP 跳转 | `P95 < 300 ms` | **未测（按规格 5.1 合法延期）** | M-1a 无 LSP 客户端原型；登记于 **M2 入口** 复核定稿 | [nonfunctional.md](file:///Users/xdo/ws/harnix/docs/requirements/nonfunctional.md) |
| **NFR-P11** | 全文搜索 | `P95 < 1s`（10 万行仓库） | 36 次冷启 `rg` `p50 = 32.189 ms`<br>**`P95 = 47.475 ms`** | 达标（`ripgrep 15.2.0` on `repo-100k`，最高单次命中 57,694 行仍仅 51.388 ms） | [nfr-p11-ripgrep-report.md](file:///Users/xdo/ws/harnix/docs/spikes/nfr-p11-ripgrep-report.md) |
| **NFR-P12** | 轻量模式冷启（D69） | `P95 < 500 ms`（`< 300 ms` 为优） | 重编辑原型预检 `README.md`：`median = 564.07 ms`，`P95 = 643.21 ms` | 预检仅作参考；硬验收随 **M1 轻量模式薄壳** 落地（去掉重 IDE 面板并避免首帧丢弃，可进 500ms） | [nfr-p1-p3-report.md](file:///Users/xdo/ws/harnix/docs/spikes/nfr-p1-p3-report.md) |

---

## 4. 批准迁入正式代码（M0 / M1）的原型复用清单

按 [M-1a-preregistration.md](file:///Users/xdo/ws/harnix/docs/spikes/M-1a-preregistration.md) 第 0.2 节，以下原型代码与第三方 crate **正式获批迁入 M0/M1 产品 crate**（仍须遵守 D57 `unsafe_code = forbid` 与 D64 `publish = false`）：

1. **文档内核与坐标契约**：`crop 0.4`（启用 `utf16-metric`），迁入 [doc.rs](file:///Users/xdo/ws/harnix/experiments/m1a/track12/src/doc.rs) 的流式 256 KiB 首屏预读 + 后台 512 KiB UTF-8 安全分块合并逻辑（含本轮修复的 0 字节空文件边界防护）及 [layout.rs](file:///Users/xdo/ws/harnix/experiments/m1a/track12/src/layout.rs) 的超长行可见列裁剪 + 高亮规模降级标记。
2. **`rune` 视口与 IME 适配**：强制使用 `El::virtual_rows_key_with`（栈缓冲零堆分配）+ 行级 `rune::memo`；编辑器光标与系统候选窗定位复用 `TextHighlight::caret` + `rune::text::advance`；所有上游 `rune::Ime` / `Clause` 事件收口在 [ime_adapter.rs](file:///Users/xdo/ws/harnix/experiments/m1a/track12/src/ime_adapter.rs) 风格的自有边界内。
3. **IPC / 多路复用 / SSH 隧道底座**：`yamux 0.13`（`set_split_send_size(4096)` 防队头阻塞 + 单 `poll_fn` 驱动）、`prost 0.13` 长度前缀帧（含 `Hello` 版本区间协商）与 `0600` Unix Domain Socket；系统 `ssh` 子进程单隧道需默认传 `ServerAliveInterval` / `ServerAliveCountMax` 并在正常断开时发 `SIGTERM`。
4. **搜索与内部检索模块**：V1 全仓检索直接进程外调用 `ripgrep`（D47）；文内查找/文件路径模糊索引允许正式摘录 `experiments/m1a/opencode-reuse/` 已通过解耦检验的 `opencode-search` 模块（已归档 MIT 许可证与 `NOTICE`）。

---

## 5. 后续里程碑承接与未闭项清单

1. **签批进入 M0 后立即启动**：搭建 Cargo workspace、建立 `harnixd` 最小无头守护与 `harnix` 原生桌面壳，打通 `0600` UDS + `yamux` + `prost` 的 `Hello` 链路。
2. **M1 出口硬门（Track 1 余项）**：必须补齐 **日语（Kana）或韩语（한국어）** 第二输入法、**Windows 11 微软拼音**、预注册脚本场景（Clause 分段 / Esc 取消 / 折行定位）录屏留档，以及 **NFR-P12 轻量模式冷启 `< 500 ms`** 实测；若在任一目标平台遇到不可修复的 IME 硬伤，严格按第 1 节回退 A/B 处置，不带病进入 M2。
3. **M-1b 沙箱验证（M0 之后、M4a 之前）**：直接复用已就绪的本机 `harnix-test` Ubuntu 26.04.1 LTS 虚拟机（已装 `bubblewrap 0.11.1` 和 `iproute2`）实测 `openai/codex` 沙箱模块摘录与 `codex-network-proxy` 冷缓存 `cargo build`。
4. **M2 / M3 登记复测点**：M2 入口补齐并定稿 **NFR-P6（LSP 跳转 `< 300ms`）**；M3 入口在**独立双机跳板环境**复测 `ProxyJump`。
5. **可选核验（不阻塞 M0）**：如所有者希望留存 Track 0 实测数据，可在当前已就绪的 VS Code + `harnix-test` VM 上打开工作区跑一遍 `Harnix Probe: Run All Checks`（如需模拟真实 LAN 延迟可用 VM 内 `tc netem` 注入）并将结果回填至 [track0-report.md](file:///Users/xdo/ws/harnix/docs/spikes/track0-report.md)。
