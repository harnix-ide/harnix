# AGENTS.md

本文件给在本项目里干活的人和 AI 看。内容不多，照着做就行。

## 说话和写字

- 文档、对话、代码注释等所有描述，都要用白话文，直接说清事情本身，不用 AI 化的说法。
- 不用套话和空话，不堆术语，不绕弯子。能一句话说清的，就不要写一段。
- 写完回头读一遍。听着别扭，就改短、改直白。

## 这个项目现在是什么样子

- Harnix 是一个跨平台 IDE：一个跑在远端或本机的服务端（`harnixd`），桌面端和移动网页端只是看和操作的界面。完整说法看索引页 `docs/requirements.md`（v0.33 起拆分结构：决策在 `docs/decisions.md`，需求在 `docs/requirements/`，技术机制在 `docs/design/`）。
- 现在仓库工作区有 12 个 crate（版本 `0.3.3`）：
  - `crates/harnix-core`：文本位置换算（字节偏移与行/UTF-16 列互转）。
  - `crates/harnix-theme`：界面色彩与布局令牌。
  - `crates/harnix-protocol`：`yamux` + protobuf v2 协议与运行信息文件。
  - `crates/harnix-editor`：编辑器内核、文件后端、Tree-sitter 高亮与 GFM Markdown 预览。
  - `crates/harnix-workspace`：多语言字典、命令面板、快捷键映射、文件树、三级配置体系与 L1 模块宿主。
  - `crates/harnix-plugin`：插件系统纯数据契约（清单解析、依赖拓扑排序、锁文件编解码、WIT 校验与策略判断；无磁盘/网络/渲染依赖）。
  - `crates/harnix-plugin-sdk`：内部插件 Rust SDK 门面与 `wit/` 契约（不发布到 crates.io）。
  - `crates/harnix-plugin-wasm`：L2 WASM 运行时与 Wasmtime 隔离宿主。
  - `crates/harnix-agent`：单 Agent 内核（OpenAI 兼容 / Anthropic 原生多供应商连接、自动模型目录与 Auto 模式、OS 沙箱与只读包缓存代理、六层命令权限、外部 `GIT_DIR` 影子快照与防篡改加密审计）。
  - `crates/harnix-win-sandbox`：Windows AppContainer 原生沙箱的极薄平台封装（按 D57 补注单独允许 `unsafe`）。
  - `crates/harnixd`：无头服务端，托管 ripgrep 检索、Git、持久化 PTY、工作区隔离 LSP（Rust/Go/TS/JS/Python）与 Agent 运行时。
  - `crates/harnix-desktop`：`rune` 桌面外壳，含 Agent 主视角、代码编辑器、审批审计抽屉、工作区切换、无项目模式与轻量单文件模式。
- GitHub 组织和仓库已建：`harnix-ide/harnix`（2026-12-13 创建并推送，细节见 `docs/design/security-and-ops.md`）。不要引用任何 lodestar 的地址，那些已经不存在（D68）。

## 动手之前先看什么

- 总规格索引：`docs/requirements.md`。全部已确认的决策（D01–D70）在 `docs/decisions.md`，功能需求按模块在 `docs/requirements/`，技术机制在 `docs/design/`。改了哪条决策，就回头查对应模块有没有跟着改。
- 里程碑与当前排期：历史里程碑看 `docs/requirements/milestones.md`，桌面版现行发布计划看 `docs/requirements/desktop-release.md`。
- 已签批裁决：M-1a 见 `docs/adr/0001-d01-product-form.md`（保留自研 `rune` + `harnixd` 路线），M-1b 见 `docs/adr/0002-m1b-sandbox-and-proxy.md`（沙箱与只读缓存代理）。UI 骨架见 `docs/design/ui-architecture.md`。
- 做实验验证的代码放在 `experiments/` 目录，不要直接塞进 workspace 的 crate。经过裁决批准复用之后，才搬进正式代码。

## 怎么验证改动

工具链锁在 Rust 1.100.1（见 `rust-toolchain.toml`）。下面三条命令和 CI（`.github/workflows/ci.yml`）用的是同一套，提交前都要跑过：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

## 几条硬规矩

- 工作区默认 `unsafe_code = "forbid"`，业务、核心与协议 crate 不要关，也不要绕过；目前只有 `crates/harnix-win-sandbox` 按 D57 补注作为极薄平台封装 crate 单独允许 `unsafe_code`（并保持 `unsafe_op_in_unsafe_fn = "deny"`）。后续如再有必须用 `unsafe` 的底层系统调用，同样单独拆极薄平台 crate 并单列审查。
- 所有 crate 都写了 `publish = false`，不往 crates.io 发东西（D64）。要改，先改规格。
- 提交时带上签名：`git commit -s`。要求见 `CONTRIBUTING.md`。
- 按里程碑和发布计划的顺序推进，不跳步：
  - 已完成：M-1a、M0、M-1b、M1、M2、M2.5、M3、M4a、M4b-1、M4b-2（至 M4b-2e）、桌面版第一阶段（`v0.2.0` / `v0.3.0` 真实开发任务验收通过，已发 `v0.3.1`、`v0.3.2`），以及 V2 插件系统 P0–P4、跨平台插件隔离、WASM 启动事件自动激活与第一方 SVN 插件桌面端全流程（默认保持 `declarative_only`，已发布 `v0.3.3`）。各阶段验收报告在 `docs/reports/`（M2.5 在 `docs/dogfood/M2.5-dogfood-report.md`，插件系统在 `docs/reports/plugin-p0.md`–`plugin-p4.md` 与 `docs/reports/plugin-review.md`）。
  - 当前阶段：按 `docs/requirements/desktop-release.md` 推进桌面版第二阶段（`v0.4.0` 代码智能、Git、搜索与 Agent 任务管理，实测记录见 `docs/reports/desktop-v0.4.0.md`；之后推进 `v0.5.0`–`v1.0.0` 公开测试、打包签名与正式发布）。
  - 后续扩展：第三阶段（M4b-3 的 Web/PWA 移动端、内置手动验签更新器、本机 Ollama 调优，以及 DAP 调试与内部插件文档）放到桌面版 `v1.0.0` 之后。
