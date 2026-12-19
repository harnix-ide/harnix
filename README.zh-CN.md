<p align="center">
  <img src="crates/harnix-desktop/assets/harnix-icon.png" width="96" alt="Harnix">
</p>

# Harnix

[English](README.md) | **简体中文**

[![CI](https://github.com/harnix-ide/harnix/actions/workflows/ci.yml/badge.svg)](https://github.com/harnix-ide/harnix/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

Harnix 是一个用 Rust 写的跨平台 AI 原生远程开发环境。它分两部分：无头服务端 `harnixd` 管工作区（编辑、语言服务器、Git、终端、搜索、Agent 运行时），桌面客户端 `harnix` 只是瘦壳（基于 `rune` 界面工具包），只负责显示和接收输入。同一套服务端既可以跟客户端一起跑在本机，也可以跑在远端机器上，通过一条系统 `ssh` 隧道连过来。

> 状态：开发进度到了 M4b-2e 里程碑（见[状态](#状态)）。这是 1.0 之前、还在活跃开发中的代码，不是成品。

## 功能

- **编辑器和工作区** — 文本模型（字节偏移与行、UTF-16 列互相换算）、Tree-sitter 语法高亮、GFM Markdown 预览、文件树、命令面板、快捷键映射、三级配置体系（用户级、项目级、工作区级）。只打开单个文件时用轻量模式，不起服务端。
- **服务端开发工具** — 按工作区隔离的 LSP（第一批 Rust、Go，第二批 TypeScript/JavaScript、Python，受 D65 信任模型门控）、Git 状态与差异和冲突处理、持久化 PTY 终端、ripgrep 全文搜索。
- **远程开发** — 工作区指令、终端、文件传输和端口转发共用一条系统 `ssh` 隧道。没有安装 `harnixd` 的主机可以单独使用 SFTP。远端的 `harnixd` 自动拉起或附加，断线重连后终端还活着。
- **Agent，审批在闭环里** — 单 Agent 顾问/执行双模式，接 OpenAI 兼容接口和 Anthropic 原生接口。命令在 OS 沙箱里跑，经过六层权限和只读包缓存代理；改动先排进待审补丁队列，你批准（HMAC 签名）后才生效；每一步都写进防篡改的加密审计，所有改动前自动做影子快照（外部 `GIT_DIR`），一键回滚。
- **Agent 工具链** — MCP 工具托管、输入框里的 `@` 文件引用和 `/` 命令、长对话压缩与会话搜索和回退/分叉、按角色的模型路由（带备用模型和预算）、Diff 高亮审阅和沙箱授权升级闭环。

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

还没做的：M4b-3（Web/PWA 移动端、验签更新器、本机 Ollama 调优）已推后，按需再跟进。目前主要在 macOS 上开发。CI 在 Linux 上跑工作区检查，打包流程会验证 macOS 和 Windows 构建。Windows 和 Linux 的真机验证仍待补齐。

## 命名

Harnix 的客户端叫 `harnix`，服务端叫 `harnixd`。项目配置放在 `.harnix/`，工作区信任设置 `.harnix/workspace.toml` 只保存在本机。[仓库](https://github.com/harnix-ide/harnix)里的库使用 `harnix-*` 前缀。所有 crate 都设置了 `publish = false`（D64）。

## 许可证

Apache-2.0，见 [LICENSE](LICENSE)；第三方归属见 [NOTICE](NOTICE)。
