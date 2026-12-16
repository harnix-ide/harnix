# M4b-2b 阶段验收报告：Agent 工具链升级与 `@`/`/` 上下文输入

日期：2026-12-16
状态：已完成并验收

## 1. 做了什么

按调整后的 [milestones.md](file:///Users/xdo/ws/harnix/docs/requirements/milestones.md) 路线推进 Agent 核心能力第二站（M4b-2b）：

1. **Agent 工具链升级**：在 [runtime.rs](file:///Users/xdo/ws/harnix/crates/harnix-agent/src/runtime.rs) 与 [lib.rs](file:///Users/xdo/ws/harnix/crates/harnix-agent/src/lib.rs) 中补齐并升级以下内建工具：
   - `fs_read`：支持 `start_line` / `end_line` 分段读取并输出带行号格式（单次上限 400 行 / 64KiB）。
   - `fs_search`：优先调用 `rg` 并支持 `regex`、`glob`、`case_sensitive`、`max_results`，无 `rg` 时自动回退到内置过滤搜索。
   - `fs_delete`：`Advisor` 模式、人执行触发器或脏缓冲区文件生成 `[删除请求]` 待审补丁；`Execute` 模式先拍写前外部影子快照再删除文件，并写入 `file_deleted` 审计与事件。
   - `git_status` / `git_diff` / `git_log`：工作区内只读 `git --no-optional-locks` 工具，拒绝越界相对路径。
   - `lsp_diagnostics` / `lsp_symbols`：通过 `AgentLspBridge` 接口把 [agent.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/agent.rs) 与 [lib.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/lib.rs) 中工作区隔离的 `LspManager` 接给 Agent。

2. **`@` 文件引用与 `/` 快捷命令**：
   - 后端 `expand_at_mentions` 自动展开消息中的 `@path` / `@path:start-end`（跳过邮箱、`..`、`.git/`、`.env` 等敏感路径），附加 `<referenced_context>` 后送入模型并在 `task_started` 审计事件中记录 `referenced_paths`。
   - 桌面端 [ui.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/ui.rs) 在输入框上方增加 `/` 与 `@` 实时补全候选条，并直接响应 `/clear`、`/new`、`/mode`、`/role`、`/diff`、`/undo`、`/mcp`、`/help`。

## 2. 验证结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --offline --workspace --all-targets -- -D warnings`：0 警告通过
- `cargo test --offline --workspace --all-features`：全量通过，含新增：
  - `harnix_agent::runtime::tests::fs_read_range_search_delete_and_at_mentions`
  - `harnix_desktop::ui::tests::headless_runtime_renders_editor_palette_markdown_and_ime`（覆盖 `/` 命令分发与 `@` 补全）
  - [m4b2b_tools_context.rs](file:///Users/xdo/ws/harnix/crates/harnixd/tests/m4b2b_tools_context.rs) 端到端测试（`@src/lib.rs:1-2` 自动展开 + `fs_read` + `fs_search` + `git_status` + `git_log` + `lsp_symbols` + 审计链验真）
