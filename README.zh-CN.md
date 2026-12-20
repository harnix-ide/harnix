<p align="center">
  <img src="crates/harnix-desktop/assets/harnix-icon.png" width="96" alt="Harnix">
</p>

# Harnix

[English](README.md) | **简体中文**

[![CI](https://github.com/harnix-ide/harnix/actions/workflows/ci.yml/badge.svg)](https://github.com/harnix-ide/harnix/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

**Harnix 是一款以 Agent 为中心的跨平台原生 IDE，用 Rust 和 Rune 构建。** 无论在本机还是 SSH 远端，你和 Agent 都在同一个工作区里改代码、跑测试、审补丁。

## 为什么用 Harnix

- **Agent 为主，编辑器为辅。** 打开项目后，Agent 会话在工作台中央。你在会话里交代任务、跟进进度，需要看源码、审 Diff 或亲手改几行时，打开右侧面板就行。只打开单个文件时，默认直接进入轻量编辑器。
- **「万物皆插件」是 Harnix 的设计目标。** 内置功能也可以通过统一接口向命令面板注册命令。比如搜索“统计当前文档”，就能运行[文档统计模块](crates/harnix-workspace/src/modules.rs)。目前只支持随程序编译的官方模块，第三方插件、SDK 和插件市场[计划在 V2 提供](docs/requirements/plugins.md)。
- **Rust 原生内核。** 编辑器和服务端都编译为原生程序。Rust 的所有权检查能在编译时发现内存安全问题，无需垃圾回收器。打开超过 1 MiB 的本地 UTF-8 文件（无 BOM）时，[编辑器](crates/harnix-editor/src/document.rs)先显示前 256 KiB 的内容，其余部分在后台分块加载。
- **Rune 用 GPU 绘制桌面界面。** 桌面端无需内置浏览器。[代码视图](crates/harnix-desktop/src/ui.rs)只为视口附近的行构建界面，并复用未变化的行。即使文件有十万行，滚动时也不用每帧都给整份文件重新排版。

在 [macOS 上的十万行编辑器原型测试](docs/spikes/track-2-report.md)中，Rune 滚动时每帧的 CPU 处理耗时 P95 为 **8.89 毫秒**，键入时为 **10.94 毫秒**。测试在无窗口模式下运行，未计入 GPU 绘制和屏幕显示时间。

| 开发时遇到的问题 | Harnix 怎么处理 |
| --- | --- |
| **我和 Agent 正在改同一个文件** | 编辑器会告诉 Agent 哪些文件还没保存。即使在执行模式下，Agent 修改你还没保存的 `src/lib.rs` 或 `build.rs` 这类构建脚本，也要先交补丁供你审阅。若审批前磁盘内容有变，服务端会拒绝写入。[补丁审批测试](crates/harnixd/tests/m4a_agent.rs) |
| **远程测试跑到一半，SSH 断了** | 终端进程由远端 `harnixd` 托管。只要远端服务和进程仍在运行，重连后就能接回原终端，保留原来的 shell 环境。[断线重连实测](docs/reports/M3-remote-report.md) |
| **想撤销这轮改动，但保留排查思路** | 如果这一轮有写入前的快照，可以只恢复代码，保留对话。也可以只回退对话，或从历史消息分叉。快照保存在仓库外，不会在项目里生成 Git 提交。[会话与回退](docs/reports/M4b2c-session-compaction-report.md) |
| **想让不同模型写代码和做审查** | 可以给实现和审查角色分别指定模型、服务商和备用模型。在同一会话里用 `/role reviewer` 切到审查角色。两个角色使用同一模型时，默认会提醒你。[角色与模型](docs/reports/M4b2d-role-routing-report.md) |

[从源码运行](#快速开始) · [查看离线交互原型](docs/design/ui-prototype-v3.html) · [开发进度](#状态)（M4b-2e，尚未发布 1.0）

## 功能

桌面客户端 `harnix` 用 `rune` 显示界面、接收输入。服务端 `harnixd` 在本机或远端管理文件、语言服务、Git、终端和 Agent。打开单个文件时可以用轻量模式，无需启动服务端。

- **决定哪些改动要先审。** 输入 `/mode advisor`，Agent 的文件改动会先生成待审补丁，用 `/diff` 查看差异。切到 `/mode execute` 后，普通源码修改会先拍快照再写入。服务端用 HMAC 校验你批准的补丁，确保写入的是你审过的版本。
- **控制命令权限。** 如果测试需要临时目录，可以单独批准这项权限。命令需经过六层权限检查，可通过只读代理访问包缓存。macOS 和 Linux 提供系统沙箱，沙箱不可用时默认拒绝执行受限命令。Harnix 会对审计记录脱敏、加密，并提供完整性校验。[沙箱授权示例](docs/reports/M4b2e-diff-grant-report.md)
- **在远端工作。** 工作区指令、终端、可续传的文件传输和双向端口转发共用一条系统 `ssh` 隧道。没装 `harnixd` 的主机也可以单独使用 SFTP。
- **给 Agent 提供上下文。** 用 `@path:10-40` 引用文件片段，通过 MCP 接入工具。用 `/compact` 压缩长对话后，仍能搜索早期消息原文。支持 OpenAI 兼容接口和 Anthropic 原生接口。
- **日常编辑。** 支持文件树、命令面板、Tree-sitter 高亮、GFM Markdown 预览、Git 差异与冲突处理、ripgrep 全文搜索，以及按工作区隔离的 Rust、Go、TypeScript/JavaScript 和 Python 语言服务。

## 快速开始

### 前置要求

- [rustup](https://rustup.rs) — 仓库在 `rust-toolchain.toml` 里锁了 Rust 1.100.1，用 `cargo` 时会自动选对工具链。
- `rg`（ripgrep）在 `PATH` 里 — 服务端用它做全文搜索。
- 系统 `ssh` 客户端 — 只连远程工作区时才需要。
- `git` — Git 集成功能需要。

### 从源码构建

```sh
cargo build --release -p harnix-desktop -p harnixd --bins
```

构建产物是 `target/release/harnix`（桌面客户端）和 `target/release/harnixd`（服务端）。两个程序要放在同一目录：本地用的时候，客户端会自动找到同目录的 `harnixd` 并拉起来。

### 运行

```sh
target/release/harnix <path>                # 打开文件或文件夹（本地工作区）
target/release/harnix <file> --lite         # 轻量单文件模式，不起服务端
target/release/harnix --ssh <host> <path>   # 通过系统 ssh 连远程工作区
target/release/harnix --check-connect       # 冒烟测试：拉起同目录服务端并完成握手
```

### 预构建测试包

`Package desktop` 工作流（`.github/workflows/package.yml`）会构建 macOS（Apple Silicon 和 Intel）和 Windows x64 的测试包。在 GitHub 的 **Actions → Package desktop → Run workflow** 手动运行，或者推送 `v*` 标签触发，然后在那次运行的 **Artifacts** 里下载 zip。标签构建还会把压缩包附到对应的 GitHub Release。这些只是测试包：macOS 包用临时签名，没有做 Apple 公证；Windows 程序未签名。看 [docs/design/security-and-ops.md](docs/design/security-and-ops.md) 里的桌面端测试包一节。

## 项目结构

工作区共 8 个 crate：

| Crate | 是干什么的 |
| --- | --- |
| `crates/harnix-core` | 文本位置换算（字节偏移 ↔ 行 / UTF-16 列） |
| `crates/harnix-theme` | 界面色彩与布局令牌 |
| `crates/harnix-protocol` | yamux + protobuf 协议与运行信息文件 |
| `crates/harnix-editor` | 编辑器内核、文件后端、Tree-sitter 高亮、GFM Markdown 预览 |
| `crates/harnix-workspace` | 多语言字典、命令面板、快捷键映射、文件树、三级配置体系、L1 模块宿主 |
| `crates/harnix-agent` | 单 Agent 顾问内核：Provider 适配器、OS 沙箱、加密审计、影子快照 |
| `crates/harnixd` | 无头服务端：ripgrep 检索、Git、持久化 PTY、隔离 LSP、Agent 运行时 |
| `crates/harnix-desktop` | `rune` 桌面外壳：Agent 主视角、编辑器、审批审计抽屉、轻量单文件模式 |

实验验证代码在 `experiments/` 里，不进工作区，等 ADR 裁决批准后才搬进正式 crate。打包脚本在 `scripts/`，CI 和打包工作流在 `.github/workflows/`。

## 文档

- 用浏览器打开本地的[工作台原型](docs/design/ui-prototype-v3.html)，可以试用逐文件审阅、SSH 终端和手机布局。原型使用模拟数据，离线可用。交互细节见[界面设计](docs/design/ui-architecture.md)。
- 从头看 [docs/requirements.md](docs/requirements.md) — 规格已拆分，这一页是索引。
- 功能需求按模块在 `docs/requirements/`，技术机制在 `docs/design/`，全部决策在 [docs/decisions.md](docs/decisions.md)（D01–D69），变更历史在 [docs/history.md](docs/history.md)。
- 里程碑顺序和过关标准：[docs/requirements/milestones.md](docs/requirements/milestones.md)。
- CI、打包和 GitHub 运维细节：[docs/design/security-and-ops.md](docs/design/security-and-ops.md)。

## 开发

下面三条命令和 CI 用的是同一套，提交前都要跑过：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

提交要带 DCO 签名（`git commit -s`），见 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 状态

已按顺序完成：M-1a、M-1b 预研，M0 工作区与协议地基，M1 编辑器内核，M2 的 LSP/Git/PTY/检索/配置基础，M2.5 内部自用验收，M3 系统 SSH 远程开发，M4a 单 Agent 顾问模式首发线，M4b-1 日常可用版，以及 M4b-2 Agent 功能完备全线（MCP 托管、工具链与 `@`/`/` 输入、长对话压缩与会话回退、角色模型路由、Diff 审阅与授权升级闭环）。各阶段验收报告在 `docs/reports/`。

[桌面版发布计划](docs/requirements/desktop-release.md)分三阶段。先补齐日常开发需要的编辑、文件保护和工作区恢复功能，再从 macOS 公开测试推进到正式发布。第三阶段安排 Web/PWA 移动端、内置手动验签更新器、本机 Ollama 调优、图形化调试和内部插件文档。

目前主要在 macOS 上开发。CI 在 Linux 上跑工作区检查，打包流程验证 macOS 和 Windows 构建。Windows 和 Linux 的真机验证仍待补齐。

## 命名

Harnix 的客户端叫 `harnix`，服务端叫 `harnixd`。项目配置放在 `.harnix/`，工作区信任设置 `.harnix/workspace.toml` 只保存在本机。[仓库](https://github.com/harnix-ide/harnix)里的库使用 `harnix-*` 前缀。所有 crate 都设置了 `publish = false`（D64）。

## 许可证

Apache-2.0，见 [LICENSE](LICENSE)；第三方归属见 [NOTICE](NOTICE)。
