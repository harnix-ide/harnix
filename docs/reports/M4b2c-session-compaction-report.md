# M4b-2c 阶段验收报告：长对话两阶段无损压缩、会话检索与四动作回退/分叉

日期：2026-12-17
状态：已完成并验收

## 1. 做了什么

按复核定案的 [milestones.md](file:///Users/xdo/ws/harnix/docs/requirements/milestones.md) 推进 M4b-2c，在零新增外部 crate 的前提下补齐了以下三块核心能力：

1. **两阶段无损上下文压缩（FR-F12）**：
   - 在 [runtime.rs](file:///Users/xdo/ws/harnix/crates/harnix-agent/src/runtime.rs) 中把原简单工具截断升级为两阶段压缩，压缩状态独立保存在 `AgentSession.compaction`（`anchor_message_index` / `pruned_before_index` / `summary`），磁盘上的 `session.messages` 全量保留原文不销毁。
   - **第一阶段（保 Prompt Cache 批处理折叠）**：活跃上下文超过 65% 且在安全尾（最多 4 轮 / 25% 窗口）之前可一次回收大块老工具输出时，推进并固化 `pruned_before_index`，两次推送之间模型前缀完全不变。
   - **第二阶段（五段结构化摘要 + 本地确定性兜底）**：超过 75% 或手动触发 `/compact [重点]` 时调模型生成五段摘要；若模型超时/失败，自动走 `build_local_fallback_summary` 本地兜底不卡主任务。每次压缩均记入防篡改加密审计 `context_compacted`。

2. **轻量索引与全会话检索**：
   - `save_session` 改用紧凑 JSON 并同步原子维护 `sessions/index.json`，列表直接读索引；
   - 新增 `search_sessions`，优先匹配索引标题与触及文件，未命中再按更新时间倒序扫描完整 `messages` 原文（可搜到已被压缩折叠的早期记录）并返回命中片段。

3. **四动作历史节点回退/分叉 + 快照清理修复**：
   - 升级 [snapshot.rs](file:///Users/xdo/ws/harnix/crates/harnix-agent/src/sandbox/snapshot.rs) 的 `restore_git_shadow`，恢复旧文件同时精确移除目标快照之后新建的文件（不碰 `.harnix/` 等排除目录）。
   - `AgentSession` 按轮记录 `turn_checkpoints`（含该轮首次写前外部快照 ID）。新增 `branch_session` 支持四个明确动作：`fork`（新会话不重算原 token、不碰文件）、`rewind_conversation`（仅回退对话，跨过压缩锚点时自动失效摘要防复读）、`restore_code_only` 与 `rewind_both`（强制 `is_trusted_input = true`，恢复前先自动拍 `pre-rewind` 保底快照）。
   - 在 [messages.rs](file:///Users/xdo/ws/harnix/crates/harnix-protocol/src/messages.rs)、[agent.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/agent.rs)、[client.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/client.rs) 与 [ui.rs](file:///Users/xdo/ws/harnix/crates/harnix-desktop/src/ui.rs) 完成协议（tag `86..=91`）、左侧会话搜索框、`/compact` 命令与时间线节点操作按钮接入。

## 2. 验证结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --offline --workspace --all-targets -- -D warnings`：0 警告通过
- `cargo test --offline --workspace --exclude harnixd --all-features && cargo test --offline -p harnixd --lib --all-features`：沙箱内全量通过（含 `snapshot::tests::restore_removes_post_snapshot_files_and_keeps_excluded`、`runtime::tests::compaction_search_fork_and_rewind_invariants` 与桌面端 UI 测试）
- `cargo test --offline -p harnixd --tests --all-features -- --test-threads=1`：放行沙箱全量通过，含 [m4b2c_session_ops.rs](file:///Users/xdo/ws/harnix/crates/harnixd/tests/m4b2c_session_ops.rs) 端到端测试与防篡改加密审计链验真
