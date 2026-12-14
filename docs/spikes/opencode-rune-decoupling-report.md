# `opencode-rune` 解耦评估实测报告（M-1a 第 6 节）

| 项 | 值 |
| --- | --- |
| 状态 | **`opencode-search` 与 `opencode-plugin-spec` 均通过（`go`）** |
| 判据依据 | `docs/spikes/M-1a-preregistration.md` v1.1 第 6 节；`docs/design/reuse-research.md` 3.9 节（D62） |
| 评估对象 | `anomalyco/opencode-rune`（commit `2f3114d433a17e55a5221431f8d2b3cc1d746713`，MIT） |
| 适配原型 | `experiments/m1a/opencode-reuse/`（独立 workspace，`#![forbid(unsafe_code)]`） |
| 测量日期 | 2026-12-14 |

## 1. 模块一：`crates/opencode-search`（可摘录实现验证）

### 依赖与隔离检查
- 原生依赖仅 4 个纯数据/Unicode 库：`icu_normalizer = "2"`、`icu_properties = "2"`、`memchr = "2"`、`unicode-segmentation = "1"`；零 `rune`、零 UI、零数据库、零网络依赖，全文件 `#![forbid(unsafe_code)]`。
- 适配方案：将 11 个内部算法模块（`arena.rs`、`file_rank.rs`、`fold.rs`、`fulltext.rs`、`fuzzysort.rs`、`model_search.rs`、`packed_paths.rs`、`path_index.rs`、`query.rs`、`slab.rs`、`tokenizer.rs`）以私有 `mod` 原样置于 `experiments/m1a/opencode-reuse/src/`，仅替换入口 `src/lib.rs` 暴露 Harnix 自有公共类型。

### 逐条判据对照

| 预注册判据 | 实测结果 | 实证依据 |
| --- | --- | --- |
| 1. 公共 API 签名零 `rune` / `opencode` 类型 | **通过** | `grep -nE "^pub (struct\|enum\|fn\|type\|const)"` 仅输出：`DocumentMatch`、`DocumentFinder`、`WorkspacePathFinder`、`fuzzy_filter_items`（0 个上游类型） |
| 2. 被摘录文件删除+改写行数占比 `≤ 50%` | **通过（`1.04%`）** | 原始 12 个文件共 `3,470` 行；11 个核心文件（`3,434` 行）`diff -rq` 显示 **0 行改动**；仅 `lib.rs`（原 `36` 行）替换为适配层（按原 `lib.rs` 全改计 `36 / 3470 = 1.04%`，按 `diff -u` 增删双侧总行数 `125` 计亦仅 `3.60%`） |
| 3. 许可证登记表齐备 | **通过** | 见下表，MIT 原文已入 `vendor/licenses/opencode-rune-LICENSE.txt` 并登记入 `NOTICE` |
| 单测验证 | **通过** | `cargo test --manifest-path experiments/m1a/opencode-reuse/Cargo.toml --offline`：`2 passed, 0 failed`（覆盖英文/重音折叠/中文文档内查找、路径模糊索引、命令面板模糊排序） |

## 2. 模块二：`crates/opencode-plugin-spec`（仅取模式，不摘代码）

- **结构验证**：读取 `/tmp/opencode-rune-ref/crates/opencode-plugin-spec/` 源码（`Cargo.toml`、`src/lib.rs`、`src/main.rs`），其仅依赖 `serde` / `serde_json` 并 `#![forbid(unsafe_code)]`。核心模式为：**单一 `contract.json` 真相源 → 代码生成（Rust 类型 + JSON Schema + 文档）+ `--check` CI 漂移校验**。
- **判据对照**：
  - 第 1 条（不引入上游类型）：只借鉴“单一清单生成 + `--check` 防漂移”模式，不摘录其 `PsychoScript` / `ui.*` 节点表，公共 API 零上游类型；
  - 第 3 条（许可证登记）：已登记来源与 MIT 许可证信息。
- **与 v0.37 对齐**：Harnix V1 已取消 L2/L3 第三方插件宿主（D05/D39），该模式留待 V2 开放第三方插件 SDK 契约时使用，不在 V1 强行建 `contract.json` 生成器。

## 3. 复用登记表

| 来源仓库 | 模块 | Commit | 许可证 | 归档路径 | 结论 |
| --- | --- | --- | --- | --- | --- |
| `anomalyco/opencode-rune` | `crates/opencode-search` | `2f3114d433a17e55a5221431f8d2b3cc1d746713` | MIT | `vendor/licenses/opencode-rune-LICENSE.txt`、`NOTICE` | **`go`（可摘录进内部搜索适配层）** |
| `anomalyco/opencode-rune` | `crates/opencode-plugin-spec` | `2f3114d433a17e55a5221431f8d2b3cc1d746713` | MIT | 同上 | **`go`（V2 按模式参照）** |
