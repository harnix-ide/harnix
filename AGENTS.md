# AGENTS.md

本文件给在本项目里干活的人和 AI 看。内容不多，照着做就行。

## 说话和写字

- 文档、对话、代码注释等所有描述，都要用白话文，直接说清事情本身，不用 AI 化的说法。
- 不用套话和空话，不堆术语，不绕弯子。能一句话说清的，就不要写一段。
- 写完回头读一遍。听着别扭，就改短、改直白。

## 这个项目现在是什么样子

- Harnix 是一个跨平台 IDE：一个跑在远端或本机的服务端（harnixd），桌面端和移动网页端只是看和操作的界面。完整说法看索引页 `docs/requirements.md`（v0.33 起拆分结构：决策在 `docs/decisions.md`，需求在 `docs/requirements/`，技术机制在 `docs/design/`）。
- 现在仓库里只有一个 crate：`crates/harnix-core`，里面是文本位置换算（字节偏移和行、UTF-16 列互相换算），有 5 个单元测试和 1 个 proptest 不变量测试。
- 还没有 GitHub 组织和远程仓库。目标是 `harnix-ide` 组织和 `harnix-ide/harnix` 仓库，待创建，见 `docs/design/security-and-ops.md`。不要引用任何 lodestar 的地址，那些已经不存在（D68）。

## 动手之前先看什么

- 总规格索引：`docs/requirements.md`。全部已确认的决策（D01-D68）在 `docs/decisions.md`，功能需求按模块在 `docs/requirements/`，技术机制在 `docs/design/`。改了哪条决策，就回头查对应模块有没有跟着改。
- M-1a 的预注册：`docs/spikes/M-1a-preregistration.md`，已冻结 v1.0。Track 0 正式测量在等测试主机，当前只有经验值（见 `docs/spikes/track0-report.md`）。
- 做实验验证的代码放在 `experiments/` 目录，不要直接塞进 workspace 的 crate。经过裁决批准复用之后，才搬进正式代码。

## 怎么验证改动

工具链锁在 Rust 1.100.1（见 `rust-toolchain.toml`）。下面三条命令和 CI 用的是同一套，提交前都要跑过：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

## 几条硬规矩

- workspace 里 `unsafe_code = forbid` 是关掉 unsafe 的开关，不要关，也不要想办法绕过它。
- 所有 crate 都写了 `publish = false`，不往 crates.io 发东西（D64）。要改，先改规格。
- 提交时带上签名：`git commit -s`。要求见 `CONTRIBUTING.md`。
- 里程碑的顺序和每一关的通过标准在规格第 6 章，按顺序来，不跳步。当前在 M-1a 预注册阶段。
