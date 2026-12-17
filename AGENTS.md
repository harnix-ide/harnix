# AGENTS.md

本文件给在本项目里干活的人和 AI 看。内容不多，照着做就行。

## 说话和写字

- 文档、对话、代码注释等所有描述，都要用白话文，直接说清事情本身，不用 AI 化的说法。
- 不用套话和空话，不堆术语，不绕弯子。能一句话说清的，就不要写一段。
- 写完回头读一遍。听着别扭，就改短、改直白。

## 这个项目现在是什么样子

- Harnix 是一个跨平台 IDE：一个跑在远端或本机的服务端（harnixd），桌面端和移动网页端只是看和操作的界面。完整说法看索引页 `docs/requirements.md`（v0.33 起拆分结构：决策在 `docs/decisions.md`，需求在 `docs/requirements/`，技术机制在 `docs/design/`）。
- 现在仓库工作区有 8 个 crate：`crates/harnix-core`（文本位置换算）、`crates/harnix-theme`（界面色彩与布局令牌）、`crates/harnix-protocol`（`yamux` + protobuf 协议与运行信息文件）、`crates/harnix-editor`（编辑器内核、文件后端、Tree-sitter 高亮与 GFM Markdown 预览）、`crates/harnix-workspace`（多语言字典、命令面板、快捷键映射、文件树、三级配置体系与 L1 模块宿主）、`crates/harnix-agent`（单 Agent 顾问模式内核：OpenAI 兼容/Anthropic 原生双类适配器、OS 沙箱与只读包缓存代理、六层命令权限、外部 `GIT_DIR` 影子快照与防篡改加密审计）、`crates/harnixd`（无头服务端，托管 ripgrep 检索、Git、持久化 PTY、工作区隔离 LSP 与 Agent 运行时）和 `crates/harnix-desktop`（`rune` 桌面外壳，含 Agent 顾问主视角、代码编辑器、审批审计抽屉与轻量单文件模式）。
- GitHub 组织和仓库已建：`harnix-ide/harnix`（2026-12-13 创建并推送，细节见 `docs/design/security-and-ops.md`）。不要引用任何 lodestar 的地址，那些已经不存在（D68）。

## 动手之前先看什么

- 总规格索引：`docs/requirements.md`。全部已确认的决策（D01-D69）在 `docs/decisions.md`，功能需求按模块在 `docs/requirements/`，技术机制在 `docs/design/`。改了哪条决策，就回头查对应模块有没有跟着改。
- M-1a 裁决：`docs/adr/0001-d01-product-form.md`（已签批，保留自研 `rune` + `harnixd` 路线；预注册规范见 `docs/spikes/M-1a-preregistration.md` v1.1）。UI 骨架见 `docs/design/ui-architecture.md`。
- 做实验验证的代码放在 `experiments/` 目录，不要直接塞进 workspace 的 crate。经过裁决批准复用之后，才搬进正式代码。

## 怎么验证改动

工具链锁在 Rust 1.100.1（见 `rust-toolchain.toml`）。下面三条命令和 CI 用的是同一套，提交前都要跑过：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

## 几条硬规矩

- 业务、核心与协议 crate 保持 `unsafe_code = forbid`，不要关，也不要想办法绕过它；后续 OS 沙箱/PTY 等底层系统调用若必须用 `unsafe`，单独收进极薄的平台封装 crate 并单列代码审查清单（D57 补注）。
- 所有 crate 都写了 `publish = false`，不往 crates.io 发东西（D64）。要改，先改规格。
- 提交时带上签名：`git commit -s`。要求见 `CONTRIBUTING.md`。
- 里程碑的顺序和每一关的通过标准在规格第 6 章，按顺序来，不跳步。M-1a（已签批 ADR 0001）、M0（工作区地基、协议握手、无头 `harnixd` 与桌面首帧联调）、M-1b（Codex 沙箱与只读缓存代理预研，已签批 ADR 0002）、M1（本地编辑器内核、完整工作台/轻量模式与 macOS 联调验收，Windows/Linux 与日韩输入法真机矩阵待跨平台补测）、M2（LSP 第一批 Rust/Go 与 D65 信任隔离、Git 状态差异与冲突引擎、持久化 PTY 与 OSC 52 过滤、ripgrep 全文检索、GFM 渲染与三级配置体系）、M2.5（内部 dogfood 与阻塞缺陷清零，验收报告见 `docs/dogfood/M2.5-dogfood-report.md`）、M3（系统 SSH 单隧道、统一分片传输与纯 SFTP 工具模式、双向端口转发、断线重连与 PTY 保活、LSP 第二批，验收报告见 `docs/reports/M3-remote-report.md`）、M4a（单 Agent 顾问模式首发线：双类 Provider、OS 沙箱与只读包缓存代理、待审补丁队列与 HMAC 审批、防篡改加密审计与外部检查点、任务溯源与分层指令加载，验收报告见 `docs/reports/M4a-agent-advisor-report.md`）、M4b-1（日常可用版：异步多轮 Session、`Advisor/Execute` 双模式、`fs_list`/`fs_edit`、优先云端 DeepSeek/Claude/OpenAI/兼容接口与 0600 凭据存储、桌面端会话管理与 Markdown/折叠卡片 UI，全量 83 项测试通过，验收报告见 `docs/reports/M4b1-daily-driver-report.md`）、M4b-2a（MCP stdio 工具托管与指纹锁定，验收报告见 `docs/reports/M4b2-mcp-report.md`）、M4b-2b（工具链与 `@`/`/` 上下文输入）、M4b-2c（长对话压缩与会话检索回溯）与 M4b-2d（角色模型路由与 `.harnix/agents/*.md` 配置 UI、备用回退与预算提示，验收报告见 `docs/reports/M4b2d-role-routing-report.md`）已完成；当前 M4b-2 收尾聚焦 M4b-2e（Diff 高亮审阅与沙箱画像升级闭环），Web/PWA 移动端、内置手动验签更新器及本机 Ollama 调优推后至 M4b-3 按需跟进。
