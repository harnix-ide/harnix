# ADR 0002：M-1b 沙箱底座、只读缓存代理与外部快照选型

| 项 | 值 |
| --- | --- |
| 日期 | 2026-12-15 |
| 状态 | **已签批（2026-12-15 所有者确认，M-1b 关闭，按顺序推进 M1；原生 Windows 路径未在本机实测，暂按第一档封顶）** |
| 依据 | [M-1b-sandbox-report.md](file:///Users/xdo/ws/harnix/docs/spikes/M-1b-sandbox-report.md)、[decisions.md](file:///Users/xdo/ws/harnix/docs/decisions.md)（D65 / D66）、[milestones.md](file:///Users/xdo/ws/harnix/docs/requirements/milestones.md)、[risks.md](file:///Users/xdo/ws/harnix/docs/requirements/risks.md)（R43 / R44 / R46 / R47） |

---

## 1. 裁决与定案

1. **沙箱底层路线成立，保留 `SandboxBackend` 适配层 + `openai/codex` 按模块摘录方案**：
   - **macOS**：采用 `sandbox-exec`（Seatbelt）+ 摘录 `codex-rs` 策略规则，确认了写限工作区、`.git/hooks`/`.git/config` 只读锁死、`~/.ssh` 哨兵读拒绝、环境变量清洗、默认断网以及经只读缓存代理冷/热 `cargo build`。
   - **Linux**：采用 `bwrap`（User/Mount/PID/IPC/Net Namespace）+ `seccomp` 路线，确认了空 `tmpfs` 真 `denyRead`、`--ro-bind` 覆写 `.git/hooks`/`.git/config`、以及 `--unshare-net` 下通过绑定 UDS 与轻量网桥在隔离 netns 内跑通冷/热 `cargo build`。
   - **Windows**：本机无 Windows 环境，**未做真机运行验证**。按 M-1b 出口标准，WSL2 内运行 `harnixd` 直接复用 Linux `bwrap` 路径；**原生 Windows（`windows-sandbox-rs`）在未补真机测试前按第一档“无沙箱默认拒绝”封顶**，并维持风险册 R43 跟踪项，不阻塞后续 M1–M3（非 Agent 编辑与远程化主链）。
2. **只读 HTTP 包归档缓存代理（D66）落地方式定案**：
   - 采用**沙箱外独立只读缓存代理 + 每轮隔离 `<CARGO_HOME>/config.toml` 源替换**，取消宿主共享可写 `~/.cargo`，并将代理域名白名单严格限定在纯包下载域名（拒绝 `github.com` 与 `CONNECT` 隧道）；macOS 侧须同步注入 `NO_PROXY=*` 防止 `libcurl` 回连宿主系统代理。
3. **写前快照定案选用外部 `GIT_DIR` 影子树**：
   - 按 Harnix 326 文件工作树实测结果（外部 `GIT_DIR` 影子树冷抓拍 `238.16 ms`、P50 `47.25 ms`、占用 `511 KiB` vs 纯 CAS P50 `1697.01 ms`、占用 `127.6 MiB`），V1 正式进入 M4a 时采用存放于沙箱可写根之外的独立 `GIT_DIR` 影子树作为强制写前快照机制（排除 `target/`、`node_modules/`、`.harnix/`）。
4. **合规归档已就绪**：
   - 已在 [codex-LICENSE.txt](file:///Users/xdo/ws/harnix/vendor/licenses/codex-LICENSE.txt)、[codex-NOTICE.txt](file:///Users/xdo/ws/harnix/vendor/licenses/codex-NOTICE.txt) 与 [NOTICE](file:///Users/xdo/ws/harnix/NOTICE) 归档 `openai/codex` commit `179e18d246cca3aa83927f0d91f0a4437204ebb6`（Apache-2.0）。

---

## 2. 对后续里程碑的影响

- **M1–M3（主线开发）**：按原依赖链推进，M-1b 验证完全隔离在 [experiments/m1b/](file:///Users/xdo/ws/harnix/experiments/m1b/Cargo.toml)，不影响现有 5 个正式 crate。
- **M4a（Agent 顾问模式入口条件）**：macOS 与 Linux 双层均已通过机制与冷缓存构建门控，可进入 M4a；若届时仍未在真机 Windows 验证原生 `windows-sandbox-rs`，则 Windows 原生端保持只允许 WSL2 模式或第一档默认拒绝，直到补齐真机测试后解除限制。

---

## 3. 签批栏

- [x] **同意按上述结论定案 M-1b 沙箱与快照选型（M-1b 关闭，允许按顺序先推进 M1 本地编辑器与工作区闭环）**
- [ ] **补充修改意见**：________________________________________________
