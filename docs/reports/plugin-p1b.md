# 插件分发与更新验收

2026-12-29 在 macOS 26.5.1（x86_64）运行。Harnix 0.3.2，Rust 1.100.1，Git 2.43.0。基线为 `3b3126b`，范围见 [P1b 计划](../superpowers/plans/2026-12-28-plugin-p1b-distribution.md)。每次服务端测试均使用临时用户目录。

## 实测结果

| 任务 | 代表用例 | 观察结果 |
| --- | --- | --- |
| B01 | `unopened_workspace_keeps_v1`、`corrupt_lock_stays_read_only` | 保留旧选择，损坏的锁拒写 |
| B02 | `upgrade_a_keep_b`、`dependency_group_is_atomic`、`busy_writer_holds_switch` | A 切换时 B 的实例不变，依赖组整体切换，正在写入时不抢占 |
| B03 | `only_selected_package`、`case_collision_rejected`、`links_and_escape_rejected`、`git_ref_is_pinned` | 从本地测试仓库和归档中选包，校验固定提交，拒绝重名和越界文件 |
| B04 | `sibling_only_change`、`template_changed_same_manifest`、`one_fetch_per_repo`、`moved_tag_is_reviewed` | 同一仓库只取一次，兄弟目录变化不触发更新，模板变化和移动的标签需要复核 |
| B05 | `old_approval_after_handoff`、`duplicate_confirm_once`、`blocked_after_restart`、`expired_feed_preserves_block` | 控制权变化后旧票据失效，重复确认只提交一次，重启和规则过期都不会自行解禁 |
| B06 | `link_requires_dev_mode`、`reload_bad_query_keeps_old`、`exit_dev_stops_link` | 重载前校验查询，错误时保留原副本，退出开发模式停用链接 |
| B07 | `distribution_needs_catalog`、`legacy_projection`、`observer_cannot_change`、`schema_rejects_project_policy`、`late_remote_reload`、`preview_diff_and_cancel` | 四种握手组合符合预期，旁观者不能改配置。过期响应被丢弃，取消不会确认 |
| B08 | `check_matches_install`、`check_reports_actual_manifest_and_field`、`pack_is_reproducible`、`new_check_pack_round_trip` | 检查定位备用清单，改变文件顺序和无关文件后产物相同，重新导入摘要一致 |
| B09 | `distribution_restart_and_rollback`、`reconnect_queries_dropped_confirmation`、`revoked_version_stays_blocked`、`disable_distribution_preserves_catalog` | 见下方的双工作区与回退记录 |

在临时 HOME 下运行本机构建的两个二进制。未确认的安装退出码为 1，复核摘要后提交退出码为 0，重新列出时显示已启用。`new`、`check`、`pack` 均返回 0，未生成安装目录和运行信息。模板打包与 `add` 预览的内容摘要均为 `3370998fd1a1398733cf958cfd1422a44c1cc05e8fed00b22942118da63d3b0e`。操作步骤见[夹具说明](../../crates/harnixd/tests/fixtures/plugins/README.md)。

## 双工作区与回退记录

- 用同一个服务端、两个工作区和 A 的旁观连接运行。两个工作区先安装 1.0.0，只有 A 升级。A 的旧命令失效，旁观者收到目录通知。本机模拟模型收到 `review 1.1.0 src/lib.rs`。B 的目录保持原样。正常重启后 A 为 1.1.0，B 为 1.0.0。A 回退后获得新的 1.0.0 实例，审计文件保留原有内容。
- 提交后只等目录变化，丢弃未读的确认回包。新连接拿到控制权后用原号查询，状态为 `completed`。服务重启后同一请求为 `unknown`，客户端需核对目录。
- 单独重放封禁场景。按内容摘要禁用 1.0.0 后，A 回退失败，B 的 1.0.0 暂停，A 继续使用 1.1.0。
- `power_loss_at_each_commit` 在对象复制后、写锁后、切换指针前、切换指针后和通知前让测试子进程退出。退出码均为 73。前三处重新打开得到旧批次，后两处得到新批次。逐次核对授权、对象摘要、目录和审计可读性。此项模拟进程退出，未测试真实断电。
- 在宿主的插件根下创建空文件 `plugins/disable-distribution`，重启后只协商目录功能。锁文件字节不变。移走标记再重启即可恢复分发。另从 `3b3126b` 导出旧代码到临时目录，只在旧版 `store.rs` 的测试模块加入 `legacy_rejects_distribution_lock`。用格式 2 的空账本打开 `Store`，导入评审助手后尝试 `install` 和 `prune_unreferenced_objects`，两者均拒绝，文件原样保留。运行 `cargo test --locked --offline -p harnixd --lib legacy_rejects_distribution_lock`，1 项通过。未运行完整的旧版桌面程序。`unnegotiated_plugin_requests_fail_while_normal_commands_work`、`custom_slash_commands_load_render_and_skip_builtin_collisions` 和 `l1_stays_local` 分别验证旧客户端、原有用户命令与本地 L1。

## 复查命令

```sh
cargo test -p harnixd --test plugin_versions --test plugin_switch --test plugin_sources --test plugin_updates
cargo test -p harnixd --test plugin_policy --test plugin_link --test plugin_management --test plugin_author
cargo test -p harnixd --test plugin_distribution
cargo test -p harnixd --lib power_loss_at_each_commit
cargo test -p harnixd --test plugin_access --test plugin_install --test plugin_review
cargo test -p harnix-plugin --test contract
cargo test -p harnix-desktop --test plugin_cli --test m3_remote
cargo test -p harnix-desktop --lib ui::tests_v3::plugins
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

分发集成 4 项、异常退出 1 项、原访问与安装及评审流程 9 项、桌面插件 15 项（含远端参数准备单测）、契约 4 项均通过。全分支评审及复审修复共补增 16 项回归用例，格式检查和 Clippy 返回 0。全工作区测试 610 项通过，0 项失败。默认忽略 1 项索引性能测试 `bench_20050_files_cold_refresh_and_first_search`。

注：并行执行 `cargo test --workspace --all-features` 时，`m4b2b_tools_context` 中 3 个依赖 `rust-analyzer` 索引的用例曾出现资源争用超时（单线程重跑 3/3 通过）；改用 `--no-fail-fast -- --test-threads=2` 全量跑完 610/610 通过。

## 全分支评审修复（`3b3126b..3f54d5a` 后补修）

- 依赖链局部撤销与取消令牌同步：撤销或损坏被依赖插件时只暂停命中包及其传递依赖链，保留无关插件；`replace_batch` 按完整候选实例集同步取消令牌；`check_running` 同时核对活动状态与传递依赖。
- 作者工具显式公钥验签：`check_dir_with_keys` / `pack_dir_with_keys` 及 `--trust-key <publisher>=<hex>` 支持校验已签名包，且在剔除无关文件后重新验签；`pack` 支持 `--out` 与 `--trust-key` 任意顺序，并在 CLI 帮助中列出 `--trust-key`。
- 定向回退：`rollback <id>` 只回退指定插件及其关联依赖组（无记录、旧记录已卸载或旧版依赖缺失时统一返回 `NO_ROLLBACK`），不再误回退其他插件。
- 归档型静态索引升级：允许同源且同基准目录前缀（可兼容末尾版本目录如 `v1.0.0`）的 `.hpx` / `.tar.gz` 下载路径随版本号变化，跨源、跨组织、跨仓库、跨目录与非归档换仓仍判 `source_changed`。
- 设置页更新状态与错误清理：展示 `warning`、`deprecated`、`review`、`source_changed`、`removed`、`failed` 及原因，仅对可直更状态显示更新按钮，状态前缀随界面中英文切换；确认收到确定性业务错误后清理 `original`，保留 `RESULT_UNKNOWN` / `PLUGIN_STALE`。
- 远端宿主路径与状态查询：桌面远端连接强制清空 `local_proof` 且不读本机凭据，允许显式远端宿主路径交由服务端白名单校验；`ManageOp::Status` 归为只读访问级别，控制权交接后原发起人仍可查询自己的请求结果。
- 归档兼容、重复键与杂项文件容错：去掉 `tar.entries().raw(true)` 以支持 PAX 与 GNU 长路径归档，非 Unix 仅在选中包内含可执行文件时拒绝；`trust.json` 与撤销规则载荷校验重复键；遍历 `plugins/workspaces/` 时跳过非目录杂项文件（如 `.DS_Store`）。
- 授权范围收窄：`grant` / `revoke` 支持 `--scope <范围>`（协议内 `资源.动作@范围`），通过 `scope_within` 拒绝放宽范围、越界路径与 `workspace/` 空尾路径。

## 覆盖范围

- 同仓库多包更新、签名规则、开发链接和双工作区服务端分别测试。双工作区用本地目录，未连接公开仓库或在线索引。Git 限制检查耗时、临时仓库占用和展开大小，不能精确计量传输字节。
- 桌面端验证了状态处理和请求内容，未手动打开窗口或操作文件选择器。远端用例受环境开关控制，未实测 SSH 真机或外部模型。没有在 Linux 或 Windows 上运行这批测试。
- 作者命令使用本机配套程序，不读取安装宿主的发布者密钥。无法验证的签名会被拒绝。声明包没有独立进程，界面不提供单包进程统计。
- 设置页与 CLI 均已支持多来源发现与安装（目录、Git、离线包、静态索引）、三层配置校验合并（用户 `plugins/config.json` → 项目 `.harnix/plugins.json` → 工作区）及工作区级配置编辑，设置页同时展示内置 L1 模块。`update` 不带目标时列出候选，指定 ID 后再预览。请求号已改为进程内单调计数加随机后缀，打包 `skills/` 保留非 `.md` 文本参考文件。
