# P1a 本地声明式插件验收

2026-12-28 · Harnix 0.3.2 · macOS x86_64 · Rust 1.100.1

验收范围见[任务索引](../superpowers/plans/2026-12-27-plugin-system-tasks.md)与[落地方案第 5 节](../superpowers/specs/2026-12-27-plugin-system-rollout-design.md#5-第一批怎样验收)。[评审助手样例和操作步骤](../../crates/harnixd/tests/fixtures/plugins/README.md)可在完整工作区重放。

## 自动化结果

下表列出的用例全部通过。格式和 Clippy 检查通过，工作区全量测试通过 528 项，失败 0 项。默认忽略的 1 项是两万文件索引性能测试。

| 编号 | 测试 | 核对内容 |
| --- | --- | --- |
| A01 | `cancel_and_limits`、`swap_after_preview`、`recover_at_each_boundary`、`installed_not_enabled` | 取消、源变化和超限时拒绝。启用写入失败时安装可恢复 |
| A02 | `shared_copy`、`installed_package_can_be_enabled_without_restart`、`project_recommendation_does_not_auto_enable_or_install` | 共享安装状态，独立启用。仅安装后可以直接启用，项目推荐不能授权 |
| A03 | `review_role_and_skill`、`review_from_two_windows` | 真实服务端使用两个客户端，旁观者被拒绝。模拟模型首次请求含命令和角色，读 Skill 后第二次请求才含正文标识 |
| A04 | `stale_child_skill`、`stale_after_reenable`、`review_restart_and_rollback` | 同版本重启后实例变化，旧请求失效。安装副本被篡改时只暂停受影响的包 |
| A05 | `same_request_race`、`queued_selection_and_unknown_result_keep_original_request` | 相同请求只建一次任务。结果未知时只查状态，禁止自动再发 |
| A06 | `scoped_names` | 原有短名优先，不同插件可通过全名区分 |
| A07 | `dynamic_keys_restore`、`l1_stays_local` | 保留用户改绑和内置命令，停用后移除插件键位 |
| A08 | `late_catalog`、`reconnect_resets_revision`、`stale_keeps_draft` | 拒绝旧响应，过期命令保留草稿和附件 |
| A09 | `restore_accent`、`invalid_query_preserves_previous`、`new_tabs_use_loaded_query`、`appearance_and_light_mode` | 停用后还原配色。新标签也应用高亮。错误查询保留旧规则，轻量模式隐藏管理入口 |
| A10 | `declarations_only`、`template_is_text` | 可执行入口不启用。模板文本不能自动运行 MCP 或读取文件 |

## 复测命令

```sh
cargo test -p harnixd --lib plugins
cargo test -p harnixd --test plugin_access --test plugin_install --test plugin_review
cargo test -p harnix-desktop --lib ui::tests_v3::plugins
cargo test -p harnixd --test m2_services workspace_access_grants_only_current_request_and_refuses_stale_writes -- --exact
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

## 范围和限制

- 使用临时目录和本机模拟模型。桌面验证使用状态和事件测试，双连接用例通过真实协议访问 `harnixd`。未在真实桌面上手动操作文件夹选择器，未验证真实供应商、Windows 或 Linux。
- 重启测试保留安装根和审计记录。旧客户端用空功能列表握手，仍能使用普通用户命令。未执行二进制降级或删除安装数据。
- 首次在沙箱中运行时，本机监听被拒绝。允许监听后，服务端插件单元测试全部通过。P1a-07 全量检查中，`lsp_real_rust_analyzer_nfr_p6_cached_goto` 曾在首次查询时超时，单项及全量复测均通过。
