# Harnix 插件系统 P1b 分发与更新实现计划

> **给执行者**　按任务逐项勾选 `- [ ]`。按用户选择使用 `superpowers:subagent-driven-development` 或 `superpowers:executing-plans`。每项都要阅读全局约束和对应的规格。

**Goal**　同一用户的两个工作区可以独立安装、升级、重启恢复和回退同一个声明式插件，操作可核查，撤销后旧授权不会复活。

**Architecture**　`harnix-plugin` 维护纯数据与判断，`harnixd` 持有安装记录、不可变对象、工作区批次和审批。桌面与 CLI 通过同一套管理 RPC 操作宿主，作者命令只处理显式指定的本地文件。

**Tech Stack**　Rust 1.100.1、Tokio、prost、serde_json、semver、sha2、ring、rune。沿用工作区 reqwest，归档和 Schema 依赖在对应任务审查后加入。

**Spec**　[落地方案第 7 节](../specs/2026-12-27-plugin-system-rollout-design.md#7-p1b-分发更新与回退) · [V2 规格第 3、4、6 节](../../design/plugin-system-v2.md) · [P1a 验收](../../reports/plugin-p1a.md) · [Winc 调研](../../reports/winc-plugin-research.md) · [任务索引](2026-12-27-plugin-system-tasks.md)

## Global Constraints

- 起点为 `main` 的 `3b3126b`。P0、P1a 已通过自动化验收。P1b 的实测范围见[验收记录](../../reports/plugin-p1b.md)。Rust edition `2024`，工作区版本 `0.3.2`，沿用 `unsafe_code = "forbid"`、`publish = false` 和桌面发布顺序。说明和注释写白话中文，界面沿用中英切换。
- `PROTOCOL_VERSION_MIN/MAX = 2`，插件 API 测试版本 `1.0.0`。保留 `plugin_catalog_v1` 和原有 110–119 号消息。新入口需同时协商 `plugin_distribution_v1`。不开放 Hook、MCP、WASM、外部进程或插件 UI。宿主读取 Git 不得执行仓库内程序。
- 每个包最多 1,024 个文件、单文件 1 MiB、总量 8 MiB，票据有效 5 分钟。每次来源最多 64 个候选、8,192 项，接收和展开分别不超过 64 MiB。复用更严格的各资源限制。控制响应不得超过 `harnix_protocol::MAX_FRAME_BYTES`，列表分页，单条超限明确报错。
- 文件从仓库根算，任务中的花括号列出同目录文件。新模块在所属 `mod.rs` 或 `lib.rs` 登记。测试只用临时宿主根、自建测试密钥、固定时钟、本机模拟源和模拟模型，不能访问真实用户目录、真实供应商或公网。
- 每项先写有名测试，记录首次失败原因。示例断言里的局部值由该项夹具提供。筛选结果为 0 项不算通过。每项提交前依次运行 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --all-features`。三条都返回 0，再只暂存本项文件，运行 `git diff --cached --check`，执行该项的 `git commit -s`。
- B01–B09 对应下方九项。01 → 02 建立本机升级闭环，03 → 04 增加来源，05 统一确认与撤销，06 接入开发模式，07 开放管理入口，08 补作者工具，09 整体验收。01–06 通过宿主测试使用新路径，不提前在正式握手中宣告分发能力。

## Review Focus

1. 从未重新打开的旧工作区仍引用 1.0.0，迁移和回收不能删除它。B01 测 `unopened_workspace_keeps_v1`。
2. 指针已切换但通知没发出就停机，恢复只能选中完整新批次。B02 测 `restart_before_broadcast`。
3. 同一提交包里有两个大小写不同的同名文件，跨平台不能覆盖。B03 测 `case_collision_rejected`。
4. 同一人失去控制权又拿回来，旧确认仍需失效。B05 测 `old_approval_after_handoff`。
5. 远端重载结束前窗口切换项目，旧目录不能覆盖新项目或清空草稿。B07 测 `late_remote_reload`。

---

## 文件与交付边界

| 所在位置 | 本阶段改动 |
| --- | --- |
| `crates/harnix-plugin/src/` | 兼容旧锁、表达精确安装记录和来源，继续使用原有清单、依赖与能力判断。 |
| `crates/harnixd/src/plugins/` | 安装、批次、来源获取、更新比较、可信策略、开发重载与管理分发。文件操作、网络和签名验证都在这里。 |
| `crates/harnix-protocol/src/` | 追加管理消息与协商。不得传递宿主句柄、完整凭据或可任意执行的回调。 |
| `crates/harnix-desktop/src/` | 复用已有 `harnix` 二进制，进入桌面启动流程前分派 CLI。设置页沿用现有插件客户端。 |
| `crates/harnixd/tests/` | 复用 `support/plugins.rs` 的 `PluginHarness`、现有 `acme.review` 和 `acme.appearance`。只在临时目录生成变体。 |

### Task 1 P1b-01 多版本记录与旧锁迁移

**文件**　改 `crates/harnix-plugin/src/{lib,lock}.rs`、`crates/harnixd/src/plugins/{store,scope,mod}.rs`。新建 `crates/harnix-plugin/tests/lock_v2.rs`、`crates/harnixd/src/plugins/store/records.rs` 和 `crates/harnixd/tests/plugin_versions.rs`。

**接口**　沿用 `PackageRef`、`LockSource`、`decode_lock`。新增 `InstallRecord`，含 `package: PackageRef`、`source: LockSource`、可选子目录、所有者与仓库 ID、签名状态与独立签名材料、`dependencies: BTreeMap<String, String>`、`installed_ms: u64`。新增 `InstallLedger { schema_version: u32, revision: u64, records: BTreeMap<String, InstallRecord> }`。记录号是稳定的不透明字符串。同一来源、提交、包和依赖组合重复登记返回原号。

- [x] 写 `migrate_v1_once`、`unopened_workspace_keeps_v1`、`same_bytes_separate_trust` 和 `corrupt_lock_stays_read_only`。用 P0 格式 1 样例及实际本地复制记录。A、B 同用 1.0.0，关闭 B 后 A 登记 1.1.0，回收并重启。

```rust
assert_eq!(first_migration, second_migration);
assert_eq!(recovered_b.version, "1.0.0");
assert_eq!(ledger.records.len(), 2);
assert_ne!(official_record_id, third_party_record_id);
assert_eq!(corrupt_after, corrupt_before);
```

- [x] 运行 `cargo test -p harnix-plugin --test lock_v2` 和 `cargo test -p harnixd --test plugin_versions`，确认缺少新格式和登记接口。
- [x] 在 `lock.rs` 实现 `decode_ledger(bytes: &[u8]) -> Result<InstallLedger, Diagnostic>`、`encode_ledger(ledger: &InstallLedger) -> Result<Vec<u8>, Diagnostic>`。格式 1 通过原解码器读取，按旧 ID 稳定映射。保留 `LOCK_SCHEMA_VERSION = 1` 用于原解码器，新增 `LEDGER_SCHEMA_VERSION = 2`。拒绝重复键、未知版本、悬空依赖和冲突记录。保留 P0 的格式 1 编解码与文档样例。
- [x] 在 `records.rs` 实现 `Store::read_ledger(&self) -> Result<InstallLedger, PluginError>`、`Store::register(&self, staged: StagedPackage, record: InstallRecord, expected_revision: u64) -> Result<String, PluginError>`。验证声明与暂存副本相符，先写完整对象再提交记录。首次改写前持久保存格式 1 备份，失败保留原件。重用对象时分别核验各记录的签名。安装、恢复、目录构建和回收使用同一账本。原 P1a 导入继续拒绝不同版本的隐式替换。
- [x] 重跑两条定向命令及 `cargo test -p harnix-plugin --test contract`。确认旧样例、重复迁移、未打开工作区和损坏记录均通过，无法读全引用时停止回收。
- [x] 执行全局检查，提交 `git commit -s -m "feat(plugin): 保存多个安装版本并兼容旧锁记录"`。

### Task 2 P1b-02 按工作区切换、回退和回收

**文件**　新建 `crates/harnixd/src/plugins/{batch,switch}.rs` 和 `crates/harnixd/tests/plugin_switch.rs`。改 `crates/harnixd/src/plugins/{mod,store,scope,agent,journal}.rs`。

**接口**　使用 B01 的 `Store::read_ledger`、`Store::register` 和现有 `resolve(packages: &[Package], host_api: &Version) -> Result<LoadOrder, ResolveError>`。定义 `WorkspaceBatch` 保存规范根、批次号、目录版本、ID 到记录号的映射、授权和上一批引用。定义 `SwitchPlan` 保存预期批次、账本版本、目标记录集、待登记候选的私有句柄、依赖和授权差异。新增 `PluginHost::switch_batch(&self, ctx: &RequestContext, plan: SwitchPlan) -> Result<u64, PluginError>`，返回新目录版本。

- [x] 写 `upgrade_a_keep_b`、`restart_before_broadcast`、`rollback_fresh_instance`、`busy_writer_holds_switch`、`dependency_group_is_atomic`。给对象写完、账本写完、指针替换前后和广播前各加一个测试故障点。另测卸载被依赖包时列出引用者。 故障点放在 `batch.rs` 的 `#[cfg(test)]` 单元测试里。集成测试用正式宿主接口，不依赖库的测试专用符号。

```rust
assert_eq!((a_version, b_version), ("1.1.0", "1.0.0"));
assert_eq!(b_before, b_after_switch);
assert_ne!(rollback_instance, original_instance);
assert_eq!(after_restart_batch, committed_batch);
assert_eq!(busy_result.unwrap_err().code, "SWITCH_BUSY");
```

- [x] 运行 `cargo test -p harnixd --test plugin_switch`，确认旧的单版本路径无法完成独立切换。
- [x] 实现 `Store::commit_batch(&self, root: &Path, expected: u64, next: &WorkspaceBatch) -> Result<(), PluginError>`。先写同一文件系统内的完整批次并同步，再原子替换 `current`。第一次没有指针时才读取 P1a 的 `enabled.json` 和 `grants.json`。指针指向坏记录时隔离并报告，不能读回过期授权。批次只保留上一次可回退选择，回退时按当前策略重新求值。
- [x] 实现 `switch_batch`。按目标工作区验证完整依赖集、权限、贡献冲突和帧大小。先挡住旧实例新请求，锁外等待写入退出。超时不切换。提交前复查控制权、授权和版本，成功后更新快照、取消旧句柄并广播。回退也走同一路径。停用、卸载和 `prune_unreferenced_objects` 核对所有批次、依赖和在途引用。
- [x] 运行 `cargo test -p harnixd --lib plugins::batch`，重跑定向用例及 `cargo test -p harnixd --test plugin_versions --test plugin_review`。确认所有故障点只恢复旧批或新批，目录与授权没有混用。
- [x] 执行全局检查，提交 `git commit -s -m "feat(harnixd): 按工作区切换和回退插件版本"`。

### Task 3 P1b-03 Git、离线包和多插件来源

**文件**　改 `Cargo.toml`、`Cargo.lock`、`crates/harnixd/Cargo.toml`、`crates/harnixd/src/plugins/{mod,import,verify}.rs`。新建 `crates/harnixd/src/plugins/{source,source/git,source/archive}.rs`、`crates/harnixd/tests/{plugin_sources,support/plugin_sources}.rs`。

**接口**　新增 `SourceSpec` 表示目录、Git 地址与 ref、离线文件。新增 `Candidate` 保存规范相对目录、固定来源与单包检查结果。使用现有 `ImportLimits`、`verify_package(staged: &Path, policy: &VerifyPolicy) -> Result<VerifiedPackage, VerifyError>`。新增 `Importer::discover(&self, source: &SourceSpec) -> Result<Vec<Candidate>, PluginError>` 和 `Importer::stage_candidate(&self, item: &Candidate, policy: &VerifyPolicy) -> Result<StagedPackage, PluginError>`。

- [x] 写 `only_selected_package`、`case_collision_rejected`、`source_limits`、`git_ref_is_pinned`、`links_and_escape_rejected`。生成两个有效包和一个清单损坏的包。分别构造单包、仓库、`plugins/`、归档、分支和标签。对全局上限逐项测边界和超出 1。

```rust
assert_eq!(candidates.len(), 3);
assert_eq!(installed_ids, ["acme.review"]);
assert_eq!(installed_commit, preview_commit);
assert!(case_collision.is_err() && escaped.is_err());
assert_eq!(leftover_stages, 0);
```

- [x] 运行 `cargo test -p harnixd --test plugin_sources`，确认缺少多来源枚举与归档支持。
- [x] 在 `source.rs` 统一发现和选择。扫描约定层级，选中后才生成私有副本。对普通文件、重复路径和来源总量做检查。每个候选保留独立错误。所有路径必须经宿主确认所属机器和允许目录。本机沿用本地证明，远端拒绝未配置的目录。
- [x] 在 `source/git.rs` 实现 `resolve_git(url: &str, reference: &str) -> Result<String, PluginError>`。支持 `github:owner/repo#tag` 与 HTTPS Git URL，明确显示解析的 ref。通过参数数组调用宿主 Git，隔离用户与仓库配置、禁用交互、钩子和子模块。只读固定提交中的树和普通文件，不检出或执行脚本。对下载、枚举和文件读取设置预算和取消清理，测试用本地仓库适配器，不在正式入口开放本地 Git 协议。
- [x] 在 `source/archive.rs` 实现 `extract_package(input: &mut dyn Read, dest: &Path, limits: &ImportLimits) -> Result<(), PluginError>`。审查后通过 workspace 接入 `flate2` 和 `tar`。两种扩展名共用流式解包器，先检查条目类型、规范路径、大小和累计实际字节，再以新建模式写文件。按包内可执行位与实际内容复核摘要。取消、超限或校验失败时移除本次暂存。
- [x] 重跑定向命令及 `cargo test -p harnixd --lib plugins::import`。确认相同内容经三种来源得到同一内容摘要，来源身份仍不同。
- [x] 执行全局检查，提交 `git commit -s -m "feat(harnixd): 从 Git 和离线包选择并核验声明插件"`。

### Task 4 P1b-04 静态索引与精确更新检查

**文件**　新增 `crates/harnix-plugin/src/registry.rs`、`crates/harnixd/src/plugins/updates.rs`、`crates/harnixd/tests/plugin_updates.rs`、`crates/harnixd/tests/fixtures/plugins/index.json`。改两个 crate 的 `src/lib.rs`、`crates/harnixd/src/plugins/{mod,source,source/git}.rs`、`crates/harnixd/Cargo.toml` 和 `Cargo.lock`。

**接口**　用 B01 的 `InstallRecord` 和 B03 的 `SourceSpec`。新增 `IndexEntry` 对应第 7.4 节，`parse_index(bytes: &[u8]) -> Result<Vec<IndexEntry>, Diagnostic>`。新增 `UpdateOffer`，包含当前记录号、候选来源和版本、期望摘要、索引版本、状态及差异。新增 `PluginHost::check_updates(&self, ctx: &RequestContext, ids: &[String]) -> Result<Vec<UpdateOffer>, PluginError>`，空列表检查当前工作区全部已选记录。

- [x] 写 `sibling_only_change`、`template_changed_same_manifest`、`one_fetch_per_repo`、`registry_offline_keeps_lock`、`source_changed_during_check`。模拟索引缺失、重复条目、同版本变内容、标签移动和本地包自报更新 URL。

```rust
assert_eq!(repository_fetches, 1);
assert!(!review_offered_for_sibling_change);
assert!(template_change_requires_review);
assert_eq!(lock_before_check, lock_after_check);
assert_eq!(local_copy_network_calls, 0);
```

- [x] 运行 `cargo test -p harnixd --test plugin_updates`，确认尚无索引和更新比较入口。
- [x] 在纯数据层验证版本、重复键、来源、规范路径、完整提交和内容摘要。索引只接受受支持的来源和状态。宿主用现有 workspace `reqwest` 拉取用户选择的 HTTPS 索引，限制大小、超时和跳转。按来源与访问身份分组，复用同一轮的下载，失败不切换到其他来源。
- [x] 按原 ref 和子目录树判断变化。固定提交不追分支。只缓存检查结果，清单可复用时仍检查其他文件。响应迟到时对照原安装记录，来源已变则丢弃。按 B02 的依赖组显示差异，选择更新时通过 B03 重新核实候选字节。
- [x] 重跑定向命令与 `cargo test -p harnixd --test plugin_sources`。同库两个包只下载一次，跳过一个独立包不阻塞另一个。
- [x] 执行全局检查，提交 `git commit -s -m "feat(plugin): 按原来源和插件子目录检查更新"`。

### Task 5 P1b-05 确认票据、来源身份与可信撤销

**文件**　新建 `crates/harnixd/src/plugins/{policy,approval}.rs` 和 `crates/harnixd/tests/plugin_policy.rs`。改 `crates/harnixd/src/plugins/{mod,import,verify,scope,switch,agent,journal}.rs`、`crates/harnix-plugin/src/{trust,capability}.rs`。

**接口**　用 B04 的 `UpdateOffer`、B02 的 `SwitchPlan` 和既有 `CapabilityGrant`。新增 `ChangePreview` 保存可展示差异、期限和票据，私有候选只留在宿主。新增 `PluginHost::prepare_change(&self, ctx: &RequestContext, plan: SwitchPlan) -> Result<ChangePreview, PluginError>`、`PluginHost::confirm_change(&self, ctx: &RequestContext, ticket: &str, request_id: &str) -> Result<u64, PluginError>`。

- [x] 写 `old_approval_after_handoff`、`owner_changed_after_preview`、`revoke_wins_switch`、`blocked_after_restart`、`expired_feed_preserves_block`、`duplicate_confirm_once`。在确认前后用屏障控制撤销顺序，分别测试签名错误、版本倒退、过期、同号不同动作和同摘要换来源。

```rust
assert!(old_ticket.is_err() && moved_owner.is_err());
assert_eq!(published_generations, 1);
assert!(!blocked_target_can_run && !blocked_target_can_rollback);
assert!(unrelated_version_can_run);
assert_eq!(inherited_grants, 0);
```

- [x] 运行 `cargo test -p harnixd --test plugin_policy`，确认 P1a 票据还不能绑定完整升级差异。
- [x] 在 `policy.rs` 实现 `PolicyStore::accept_signed(&self, bytes: &[u8], now_ms: u64) -> Result<u64, PluginError>`。复用 `ring` 验证独立受信公钥对原始载荷的签名。拒绝歧义字段、未知规则、无效时间和非递增版本。原子保存最后可信版本、命中范围和显式解除记录。规则和密钥只能来自宿主可信配置。离线包和 Git 不得因传输方式跳过官方或企业验签。
- [x] 在 `approval.rs` 实现预览与确认。绑定第 7.3 节各字段，校验警告确认、授权范围和撤销版本。按用户、工作区和请求号复用 `RequestLog`，同号不同摘要拒绝。重复确认先查结果再取票据。审批期间不持写许可。预览只持有暂存副本，不调用 `register`。确认后重新取得许可并核对代次，登记精确记录号，再以新账本版本调用 B02 的 `switch_batch`。来源不明或换主须重新选源。审计只写身份、差异摘要、动作和结果。
- [x] 将撤销检查接入恢复、启用、切换、回退和 Agent 实际读取。新封禁先阻止命中调用，再取消任务并发布暂停状态。解除封禁不自动启用。重跑定向命令及 `cargo test -p harnixd --test plugin_access --test plugin_review --test plugin_switch`，确认旁观连接、旧提示和旧 Skill 都不能越权。
- [x] 执行全局检查，提交 `git commit -s -m "feat(plugin): 复核升级确认并隔离被撤销的安装记录"`。

### Task 6 P1b-06 开发链接和显式热重载

**文件**　新建 `crates/harnixd/src/plugins/development.rs` 和 `crates/harnixd/tests/plugin_link.rs`。改 `crates/harnixd/src/plugins/{mod,source,scope,approval,agent}.rs`。

**接口**　为 B03 的 `SourceSpec` 增加 `Link(PathBuf)`。复用 B05 的 `prepare_change` 和 `confirm_change`。新增 `PluginHost::preview_reload(&self, ctx: &RequestContext, id: &str) -> Result<ChangePreview, PluginError>`。退出开发模式沿用 B02 的工作区批次提交。

- [x] 写 `link_requires_dev_mode`、`reload_bad_query_keeps_old`、`reload_rejects_late_callback`、`exit_dev_stops_link`。同 ID 的发行包在 B 运行，A 链接同 ID 开发包。先写坏的 Rust 查询，再修复并新增能力。

```rust
assert_eq!(after_bad_reload, old_instance);
assert_ne!(after_good_reload, old_instance);
assert!(late_callback.is_err() && new_grant_requires_confirmation);
assert_eq!(b_release_before, b_release_after);
```

- [x] 运行 `cargo test -p harnixd --test plugin_link`，确认缺少按工作区隔离的开发选择。
- [x] 只允许宿主用户为指定工作区显式开启开发模式。规范化宿主绝对路径并复用 B03 的导入根检查。项目配置不能开启。开发授权单独保存，不沿用发行授权，不绕过强制验签。显式重载时复制完整副本，复核清单、主题、高亮和所有依赖。
- [x] 候选失败保留仍可信的旧实例。成功后一次切换并拒绝迟到回调。退出开发模式时停用全部开发实例，不能自动改用同名发行包。重跑定向命令及 `cargo test -p harnixd --test plugin_policy --test plugin_switch`，确认没有直接从可变路径加载。
- [x] 执行全局检查，提交 `git commit -s -m "feat(harnixd): 按工作区重载已核验的开发插件"`。

### Task 7 P1b-07 统一管理协议、CLI 和设置页

**文件**　改 `crates/harnix-protocol/src/{lib,messages,messages/plugins,mux}.rs`、`crates/harnixd/src/{lib,plugins/mod,plugins/rpc,plugins/journal}.rs`、`crates/harnix-desktop/src/{main,lib,client,client/plugins,remote,ui,ui/plugins,ui/tests_v3/plugins}.rs`。新建 `crates/harnixd/src/plugins/{management,config}.rs`、`crates/harnixd/tests/plugin_management.rs`、`crates/harnix-desktop/src/{plugin_cli,ui/plugin_settings}.rs` 和 `crates/harnix-desktop/tests/plugin_cli.rs`。配置校验依赖改 `Cargo.toml`、`crates/harnixd/Cargo.toml` 和 `Cargo.lock`。

**接口**　调用 B02–B06 的宿主入口。新增 `PluginHost::manage(&self, ctx: &RequestContext, req: &PluginManageReq) -> Result<PluginManageResp, PluginError>`。定义 `PluginManageReq` 含工作区、请求号、操作枚举、目标记录号、来源选择、票据、预期目录版本、分页游标和操作所需参数。响应按类型返回列表、详情、候选、差异、票据、提交结果或状态。不要把整个配置、票据或密钥放入目录通知。

#### 7a 协议和服务端

- [x] 在 `messages/plugins.rs` 写 `distribution_needs_catalog`，在集成测试写 `legacy_projection`、`observer_cannot_change`、`lost_reply_queries_only`、`schema_rejects_project_policy`。用真实握手覆盖空能力、仅目录、只报分发和两项全报。

```rust
assert!(!distribution_without_catalog);
assert_eq!(legacy_visible_versions, ["1.0.0"]);
assert_eq!(observer_writes, 0);
assert_eq!((commits, status_lookups), (1, 1));
assert!(!project_can_enable_dev_mode);
```

- [x] 运行 `cargo test -p harnix-protocol distribution_needs_catalog`、`cargo test -p harnixd --test plugin_management`，确认缺少新协商或管理分发。
- [x] 新增 `FEATURE_PLUGIN_DISTRIBUTION_V1`。在当前分支复核未占用后，为请求和响应分配 120、121，同步更新 oneof 标签列表和导出。保持旧能力的行为。新消息分别处理 `List`、`Inspect`、`Discover`、`CheckUpdates`、`Preview`、`Confirm`、`Cancel`、`Status`。预览内用独立操作枚举区分安装、切换、回退、卸载、启停、授权、开发模式、重载和配置写入。拒绝未知操作与互斥字段。
- [x] 在 `rpc.rs` 接入 `classify`、`workspace_root_of` 和 `check_plugin_access`。只读连接只能浏览获准的缓存摘要，状态查询另验发起者和当前权限。新操作复用 B05 的请求登记，避免重复登记。旧客户端管理动作需要唯一确定记录，否则提示升级客户端。双能力和宿主就绪时才宣告新入口。
- [x] 在 `config.rs` 实现 `resolve_plugin_config(schema: &serde_json::Value, layers: &[ConfigInput]) -> Result<serde_json::Value, PluginError>`。每个 `ConfigInput` 带层级、路径和插件 ID 下的配置。按用户、项目、工作区顺序合并，逐层和最终结果都校验。审查后选用 `jsonschema` 的离线配置，禁止外部引用取文件或联网。拒绝项目设置策略、凭据、启用状态和授权，错误返回来源、文件和字段。凭据不进入普通配置。
- [x] 重跑两条命令及 `cargo test -p harnixd --test plugin_access`。确认旧消息、旁观权限、断线去重和非法配置均通过。

#### 7b 命令行和桌面

- [x] 在 CLI 测试写 `noninteractive_never_silently_confirms`、`cli_uses_same_ticket`，桌面测试写 `late_remote_reload`、`preview_diff_and_cancel`、`legacy_and_lite_hide_distribution`。断言取消后没有确认请求，SSH 不发送本机路径、证明或本机凭据。

```rust
assert_eq!(cli_change, desktop_change);
assert_eq!((implicit_confirms, local_proof_bytes_sent_over_ssh), (0, 0));
assert_eq!((current_root, draft.as_str()), ("/b", "保留草稿"));
```

- [x] 运行 `cargo test -p harnix-desktop --test plugin_cli` 和 `cargo test -p harnix-desktop --lib ui::tests_v3::plugins`，确认缺少管理命令和设置页。
- [x] 在 `plugin_cli.rs` 实现 `run_plugin_cli(args: &[String]) -> i32`。在 `main.rs` 的 `parse_launch_args` 前处理 `harnix plugin`。支持 `list`、`inspect`、`add`、`remove`、`update [id] [--check]`、`rollback`、`enable`、`disable`、`reload`、`grant`、`revoke` 和 `dev on|off`。管理请求用 `--workspace` 明确工作区，连接同一宿主并订阅。变更在同一连接中预览和确认，非交互模式要求提供与预览一致的变更摘要。没有控制权时提示接管，不自动接管。断线后只查原号。
- [x] 新增 `SettingsSection::Plugins` 和 `build_plugin_settings(s: &DesktopState, p: &Palette) -> El`。按已安装、当前工作区启用、可更新、已暂停分组，详情显示实际运行位置、来源、版本、风险、签名、授权、配置、日志和可用的资源统计。纯声明包不伪造进程统计。预览显示逐包变化与依赖组，支持跳过、取消、确认和复查结果。复用 `PluginUi` 按连接、根和版本过滤响应。远端只呈现宿主允许的来源。轻量、断连、仅 SFTP 和未协商客户端隐藏新增管理入口。
- [x] 重跑 CLI 和桌面用例，并执行 `cargo test -p harnix-desktop --test m3_remote`。记录依赖外部环境而跳过的场景。核对设置页和 CLI 的拒绝原因、审计与结果一致。
- [x] 执行全局检查，提交 `git commit -s -m "feat(plugin): 让设置页和 CLI 共用插件管理协议"`。

### Task 8 P1b-08 创建、检查和可复现打包

**文件**　新建 `crates/harnixd/src/plugins/author.rs`、`crates/harnixd/tests/plugin_author.rs`。改 `crates/harnixd/src/{main,plugins/mod,plugins/source/archive}.rs`、`crates/harnix-desktop/src/plugin_cli.rs`、`crates/harnix-desktop/tests/plugin_cli.rs`、`crates/harnixd/tests/fixtures/plugins/README.md`。

**接口**　复用 B03 的发现、解包和实际文件校验。新增 `create_template(dir: &Path, id: &str) -> Result<(), PluginError>`、`check_dir(dir: &Path) -> Result<Vec<Diagnostic>, PluginError>`、`pack_dir(dir: &Path, output: &Path) -> Result<String, PluginError>`，打包返回内容摘要。由同版本 `harnixd` 二进制的本机一次性 `--plugin-author` 分支调用，避免给桌面正式依赖增加整个服务端。

- [x] 写 `new_check_pack_round_trip`、`pack_is_reproducible`、`check_matches_install`、`no_activation_or_side_effect`。打乱创建顺序、改变时间戳，加入未引用文件、隐藏凭据、指向包外的链接和带执行声明的样例。

```rust
assert_eq!(first_archive_bytes, second_archive_bytes);
assert_eq!(pack_digest, installed_digest);
assert_eq!(check_error_code, preview_error_code);
assert_eq!((started_programs, network_calls, install_writes), (0, 0, 0));
```

- [x] 运行 `cargo test -p harnixd --test plugin_author`，确认缺少作者工具。
- [x] 在 B07 的 CLI 入口先分派 `new <dir> --id <id>`、`check <dir>`、`pack <dir> --out <file.hpx>`。通过安装目录内已验证的配套二进制传递参数，缺失时报告错误。服务端在启动守护进程之前返回。模板只创建新目录和最小声明命令，拒绝覆盖。检查逐包报告文件、字段、错误码和可用行列。无安装、授权和执行副作用。
- [x] 打包只接受单个声明包。按清单引用和允许的说明、许可证、独立签名收集文件。剔除宿主缓存和无关文件，拒绝链接、重名及包内输出路径。按规范路径排序，固定 tar、gzip 时间戳与所有者，保留规范可执行位。对实际打包目录再执行检查与验签，不能沿用剔除文件之前的签名结果。原子发布到未占用的输出路径。
- [x] 重跑作者用例和 `cargo test -p harnix-desktop --test plugin_cli`。构建两端后以新目录运行三条命令，用 B03 导入产物。确认作者命令退出后没有新增桌面窗口、守护进程或用户安装记录。
- [x] 执行全局检查，提交 `git commit -s -m "feat(plugin): 创建检查并可复现地打包声明插件"`。

### Task 9 P1b-09 双工作区验收与回退演练

**文件**　新增 `crates/harnixd/tests/plugin_distribution.rs`、`docs/reports/plugin-p1b.md`。改 `crates/harnixd/src/plugins/batch.rs` 的测试模块、`crates/harnixd/tests/support/{plugins,plugin_sources}.rs`、`crates/harnixd/tests/fixtures/plugins/README.md`、本计划与[任务索引](2026-12-27-plugin-system-tasks.md)。若发现缺陷，在所属任务文件中加失败用例并修复。

**接口**　复用 `PluginHarness::start(tag: &str, features: &[String]) -> Self`、`restart(&mut self) -> io::Result<()>`、B03 的模拟源和 B07 的管理 RPC。在测试支持文件添加 `PluginHarness::attach_observer(&self, root: &Path) -> io::Result<(MuxClient, MuxStream)>`，保留 A 与 B 两个工作区的写入连接，另接旁观者。只在测试中提供故障注入和主动停机。

- [x] 写 `distribution_restart_and_rollback`、`revoked_version_stays_blocked`、`disable_distribution_preserves_catalog`。另在 `batch.rs` 单元测试写 `power_loss_at_each_commit`。重放落地方案第 7.1 节，断开确认回包，切换新旧客户端。区分正常重启、进程异常退出和真实断电。

```rust
assert_eq!((a_after_restart, b_after_restart), ("1.1.0", "1.0.0"));
assert_eq!(a_after_rollback, "1.0.0");
assert!(old_target_rejected && blocked_rollback_rejected);
assert_eq!((duplicate_commits, legacy_distribution_messages), (0, 0));
assert!(l1_works && audit_prefix_preserved);
```

- [x] 运行 `cargo test -p harnixd --test plugin_distribution`，确认现有双连接夹具缺少第三个旁观连接或故障入口。
- [x] 补齐测试夹具。在单独临时根启动真实服务端，安装两版评审助手，用模拟模型检查实际命令内容。正常回退和已封禁回退分开重放。在 B02 的单元测试故障点通过当前测试二进制的子进程模拟异常退出，父进程重新打开同一宿主根，核对磁盘选择、授权、实际摘要、审计和目录。故障注入不能当作真实断电实测。
- [x] 演练关闭 `plugin_distribution_v1`，保留 `plugin_catalog_v1`、现有对象、批次和风险记录。确认旧客户端、原用户命令和 L1 可用。单独验证旧服务端遇到新格式拒写，不跨版本删除数据。
- [x] 重跑本项命令及 `cargo test -p harnixd --test plugin_access --test plugin_install --test plugin_review`、`cargo test -p harnix-desktop --lib ui::tests_v3::plugins`、`cargo test -p harnix-plugin --test contract`。在报告逐项列出 B01–B09 的测试名、平台、版本、实际输出、已知限制和未实测项。桌面手动选择、SSH 真机与跨平台结果分别记录。
- [x] 运行 `cargo test -p harnixd --lib power_loss_at_each_commit`，确认命中该用例并通过。执行全局检查。只有对应证据齐全的项目才可勾选。验收失败时关闭新增入口并复测 P1a。通过后提交 `git commit -s -m "test(plugin): 验收跨工作区升级与撤销后的恢复行为"`。P1c 另行评审。
