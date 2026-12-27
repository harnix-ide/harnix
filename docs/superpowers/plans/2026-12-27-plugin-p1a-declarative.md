# 插件 P1a 实施计划 · 在工作台使用本地评审助手

> **给执行者**　逐项勾选 `- [ ]`。由用户选定执行方式后，使用 `superpowers:subagent-driven-development`（推荐）或 `superpowers:executing-plans` 执行。

**Goal**　让用户在本机导入 `acme.review`，在一个工作区选择角色、执行命令、按需读取 Skill。停用后，旧窗口和子代理都不能继续使用旧实例。

**Architecture**　`harnixd` 共享安装副本，为每个工作区分别发布不可变目录。Agent 在真正使用时重新核对贡献来源。桌面端缓存显示信息和已校验的界面声明，所有插件命令交给服务端展开。

**Tech Stack**　Rust、Tokio、prost、serde_json、sha2、Tree-sitter、rune，复用仓库的 Agent、L1、工作区订阅和审计机制。

**Spec**　[落地方案第 1、4–6 节](../specs/2026-12-27-plugin-system-rollout-design.md) · [前置计划 P0](2026-12-27-plugin-p0-contracts.md) · [V2 插件规格](../../design/plugin-system-v2.md) · [任务索引](2026-12-27-plugin-system-tasks.md)

## Global Constraints

- Rust `1.100.1`、edition `2024`、工作区版本 `0.3.2`。沿用工作区 lint、`unsafe_code = "forbid"` 和 `publish = false`。文档、注释、提示用白话中文，桌面文案沿用中英切换。
- `PROTOCOL_VERSION_MIN/MAX = 2`，仅双方协商 `plugin_catalog_v1` 后使用插件消息。保留原有 L1、用户命令和轻量模式。插件 API 测试版本为 `1.0.0`。
- 本计划属于 V2，沿用[桌面发布顺序](../../requirements/desktop-release.md)。路径从仓库根算。测试用临时用户目录、工作区和密钥，禁用外网，不读取真实用户配置。
- 每项提交前依次运行 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --all-features`。三条都返回 0 后，只暂存该项列出的改动，执行 `git diff --cached --check` 和该项的签署提交命令。定向测试必须实际命中列出的用例。
- 先核对前置计划产出的 `docs/reports/plugin-p0.md` 中 C01–C06 的实际结果。P0 未通过时保持正式协商关闭。P1a 只做本地副本和纯声明包。Git、开发链接、更新、完整管理页、外部程序均留给后续阶段。
- 所有测试先用同一份评审助手。模型只连 `127.0.0.1` 的模拟服务。测试宿主与正式宿主使用同一套权限、验证和分发代码。不要通过跳过审批或替换目录检查让测试通过。

## Review Focus

1. 预览后目录中的普通文件被换成链接，确认不得读取包外文件或覆盖安装。任务 1 测 `swap_after_preview`。
2. 安装已落盘，工作区启用记录写入失败。重启后可以直接重试启用。任务 2 测 `installed_not_enabled`。
3. 模板带 `/mcp:` 或 `@文件名` 时不会产生额外请求或读取。任务 3 测 `template_is_text`。
4. 两个窗口同时重试，或回包前断线，服务端只创建一个任务。任务 4 测 `same_request_race`。
5. 切换项目后，旧工作区更高版本的目录迟到。不能清空草稿或覆盖新目录。任务 7 测 `late_catalog`。

---

## 文件和顺序

| 任务 | 主要文件 | 交付 |
| --- | --- | --- |
| 1–2 | `crates/harnixd/src/plugins/{import,store,scope,mod,rpc}.rs` | 导入、恢复、启停、审计 |
| 3–4 | `crates/harnix-agent/src/{contributions,runtime}.rs`、`crates/harnixd/src/{agent,plugins/agent}.rs` | 目录、命令、角色、Skill、任务与重试 |
| 5–6 | `crates/harnix-workspace/src/{commands,modules,keymap}.rs`、主题和编辑器 | 动态命令、键位、配色和高亮 |
| 7–8 | `crates/harnix-desktop/src/{client,remote,ui}.rs`、`ui/plugins.rs` | 协商、导入确认和双窗口操作 |
| 9 | `crates/harnixd/tests/plugin_review.rs`、`docs/reports/plugin-p1a.md` | 重放、旧端兼容和回退 |

对应设计稿提交组 04–08。每个任务末尾单独提交。计划新增的参数值集中列在负责它们的任务里，便于评审调整。

<a id="p1a-01"></a>

### 任务 1　对选中的目录生成可确认的副本（A01、A10）

**文件**　建 `crates/harnixd/src/plugins/import.rs`、`crates/harnixd/tests/plugin_install.rs`、`crates/harnixd/tests/fixtures/plugins/acme.review/{harnix-plugin.json,commands/check.md,skills/impact/SKILL.md,roles.json}`。改 `crates/harnixd/src/plugins/{mod,verify}.rs`、`crates/harnixd/tests/support/plugins.rs`。

**接口**　使用 P0 的 `verify_package(staged: &Path, policy: &VerifyPolicy) -> Result<VerifiedPackage, VerifyError>`。`import.rs` 提供 `Importer::preview(&self, ctx: &RequestContext, source: &Path) -> Result<Preview, PluginError>`、`confirm(&self, ctx: &RequestContext, ticket: &str) -> Result<StagedPackage, PluginError>`、`cancel(&self, client: u64, ticket: &str) -> Result<(), PluginError>`。`mod.rs` 定义 `RequestContext`，由服务端填入宿主用户、连接 ID、规范根、目录版本和控制权代次。`PluginError` 有 `code` 和可显示的 `message`。

- [x] 复制 V2 第 2.4 节第一份清单和设计稿第 4.1 节的角色 JSON。命令正文用「按评审清单检查 $ARGUMENTS，给出文件位置和验证建议。」。Skill 的 frontmatter 填 `impact`、`检查受影响的调用方`，正文含 `REVIEW_IMPACT_BODY`。断言清单与 P0 样例解析结果一致。写 `swap_after_preview`、`cancel_and_limits`、`declarations_only`。测试把已预览的文件换成链接、目录或同名不同内容，按系统支持的方式分别验证。

```rust
assert_eq!(preview.id, "acme.review");
assert_eq!(preview.contributions.len(), 3);
assert!(importer.confirm(&ctx, &preview.ticket).is_err());
assert!(!lock_path.exists());
assert_eq!(external_reads, 0);
assert_eq!(unsupported.code, "RUNTIME_UNAVAILABLE");
assert!(!marker.exists());
```

- [x] 服务端内部断言放 `import.rs` 的单元测试。集成文件通过 `support/plugins.rs` 校验真实包结构和未协商时的拒绝行为。运行 `cargo test -p harnixd --lib plugins::import`，确认 `Importer` 不存在。
- [x] 枚举普通文件，先查类型和长度，在私有暂存目录内按相对路径复制并核验实际字节。拒绝链接、特殊文件、目录替换、路径逃逸，复制期间再查身份。采用可注入的 `ImportLimits`，首版建议 1024 个文件、单文件 1 MiB、总计 8 MiB、票据 5 分钟。逐项测等于和超出边界。包总限额不放宽原有各类资源上限。预览可以展示需要运行时的包，P1a 在启用前统一拒绝 Hook、MCP、WASM、进程和所有回调入口。
- [x] 用 `getrandom` 生成单次票据，绑定上下文、来源、摘要、过期时间。确认时原子取走票据，复核源、暂存内容和授权。取消、超时、断线、复制失败都清理暂存。测试注入时钟和复制故障，断言 `assert!(importer.confirm(&other, &ticket).is_err())` 和无遗留文件。
- [x] 重跑 `cargo test -p harnixd --lib plugins::import` 与 `cargo test -p harnixd --test plugin_install`，全部通过。
- [x] 按全局检查后运行 `git commit -s -m "feat(plugin): 预览本地声明包并核对一次性导入票据"`。

<a id="p1a-02"></a>

### 任务 2　保存安装记录，按工作区启用和恢复（A01、A02、A10）

**文件**　建 `crates/harnixd/src/plugins/{store,scope,journal}.rs`。改 `crates/harnixd/src/{lib,access,plugins/mod,plugins/rpc}.rs`、`crates/harnixd/tests/{plugin_install,support/plugins}.rs`。内部故障注入用 `#[cfg(test)]`，不为正式进程增加测试开关。

**接口**　使用 `Importer::confirm`、P0 的 `decode_lock`、`build_catalog`、`transition` 与 `Access::watched_root`。`store.rs` 定义 `Store::install(&self, staged: StagedPackage) -> Result<PackageRef, PluginError>` 和 `recover(&self, root: &Path) -> Result<Vec<VerifiedPackage>, PluginError>`。`mod.rs` 提供 `PluginHost::open(home: &Path) -> Result<Self, PluginError>`、`snapshot(&self, root: &Path) -> Arc<WorkspaceCatalog>`、`apply(&self, ctx: &RequestContext, req: &PluginApplyReq) -> Result<PluginApplyResp, PluginError>`。`WorkspaceCatalog` 保存 revision、P0 快照、包状态与只读资源。

- [x] 写 `installed_not_enabled`、`shared_copy`、`recover_at_each_boundary` 和 `suspend_tampered`。在复制、安装记录、启用记录、广播各步前后注入故障并重开。同 ID 的不同版本或来源不可替换，第二个工作区不能继承启用。分别核对锁文件字节、使用中的目录和 Git 状态。

```rust
assert!(reply.installed && !reply.enabled);
assert_eq!(host.snapshot(&a).revision, old_revision);
assert_eq!(reopened.snapshot(&a).enabled_ids(), ["acme.review"]);
assert!(reopened.snapshot(&b).enabled_ids().is_empty());
assert_eq!(copies_on_disk, 1);
assert_eq!(git_after, git_before);
assert_eq!(bad_lock_before, bad_lock_after);
```

- [x] 先在启用失败时检查旧目录，再成功重试并重启后检查 `reopened`。运行 `cargo test -p harnixd --lib plugins::store`，确认缺少持久化接口。
- [x] 在 `store.rs` 以用户 `~/.harnix` 为根，Windows 取 `USERPROFILE` 下同名目录。`PluginHost::open` 的参数显式传入该根，测试传临时根。持久化目录不得从可清理的 `XDG_RUNTIME_DIR` 推导。使用 `plugins.lock.json`、`plugins/objects/<sha256>/`、`plugins/workspaces/<规范根摘要>/enabled.json`。规范根与选中摘要一同保存，授权另存。所有安装写入按用户串行化，文件落盘采用同目录临时文件、同步和原子替换。先完成只读副本再写安装记录，再单独提交启用记录。重复安装复用同一 `PackageRef`。无引用副本不加载，回收前查所有工作区。锁损坏时只读保留，副本异常只隔离受影响实例，禁止从源目录自动恢复。
- [x] 在 `scope.rs` 用 `PluginScope` 持有实例、目录条目与取消句柄。锁外验证和构造候选，提交前核对版本、控制权代次、授权和依赖。成功后替换快照并发通知。失败保留旧快照。停用先挡住新请求，持久化后使旧引用失效、取消排队调用、按所有者撤项。写入失败仅恢复仍可信的旧实例。重启后重新生成 instance_id。`enabled_ids(&self) -> Vec<String>` 用于列出当前可用的包。
- [x] 在 `journal.rs` 复用 `TamperEvidentAuditLog::open/append` 单写者和脱敏规则，记录安装、启停、许可变动、拒绝和结果。只记动作和参数摘要，排除票据、凭据和模板。高风险前置记录失败时阻止副作用。加 `audit_failure`，断言 `assert_eq!(writes, 0)` 并验证解密后的记录不含测试密钥。
- [x] 在 `run_daemon_until` 创建 `Arc<PluginHost>` 交给 `ServerState` 和 `AgentManager`。默认 runtime 使用用户插件根。注入自定义临时 runtime 的测试使用其下的 `plugin-home`，不得回退到真实主目录。宿主初始化失败时保留编辑器和已有 L1。`rpc.rs` 接入目录、预览、取消和应用。目录编码超过 `harnix_protocol::MAX_FRAME_BYTES` 时在发布前拒绝本次启用。用 `generate_and_write_token` 在私有 runtime 目录生成独立 `plugin-import.token`，仅本机选择目录时携带 `local_proof`，用 `constant_time_eq` 校验，不放进 SSH 启动信息、目录或日志。该值只用于确认本机导入入口，仍须检查当前控制权。`access.rs` 交接时递增独立代次，原写入者重新获得控制权也不能复用票据。预览后释放许可，等待确认期间允许交接。复用 P0 的内部测试入口，不提前开启正式协商。`plugin-import.token` 随服务启动轮换、停机清理，只在预览和确认安装时校验。
- [x] 运行 `cargo test -p harnixd --lib plugins` 和 `cargo test -p harnixd --test plugin_install`。确认恢复矩阵、两个工作区、拒绝运行时、项目推荐无效、源目录修改不影响副本均通过。任务 8 再通过正式握手重复服务端测试。
- [x] 按全局检查后运行 `git commit -s -m "feat(plugin): 分开保存安装和工作区启用状态并支持故障恢复"`。

<a id="p1a-03"></a>

### 任务 3　让 Agent 使用当前实例的贡献（A03、A04、A06、A10）

**文件**　建 `crates/harnix-agent/src/contributions.rs`，改同目录 `{lib,skills,extensions,roles,custom_agents,runtime}.rs` 与 `runtime/{subagents,reliability_tests}.rs`。

**接口**　定义 `ContributionSource: Send + Sync`，默认 `EmptySource`。方法均借用 `&self`。`snapshot() -> Arc<ContributionSnapshot>`、`check_current(key: &ContributionKey) -> Result<(), ContributionError>`、`resolve_command(key: &ContributionKey, args: &str) -> Result<String, ContributionError>`、`read_skill(key: &ContributionKey, resource: Option<&str>) -> Result<String, ContributionError>`、`resolve_role(key: &ContributionKey) -> Result<RoleProfile, ContributionError>`。`ContributionKey` 含规范工作区、插件 ID、类型、本地名、实例 ID 和代次，Agent 无需依赖 P0 的 crate。`AgentRuntime::set_contribution_source(&self, source: Arc<dyn ContributionSource>) -> Result<(), ContributionError>` 通过 `OnceLock` 在放入运行时缓存前设置一次。

- [x] 在 `reliability_tests.rs` 用可替换目录写 `template_is_text`、`scoped_names` 与 `stale_child_skill`。让两个包、项目和用户提供同名条目。切换代次后再让现有会话和子代理读取原 Skill。对模板开头的 `/mcp:docs:review`、正文 `@secret.txt` 和用户明确附加文件分别计数。

```rust
assert_eq!(short.source, "project");
assert_eq!(qualified.full_name, "acme.review:check");
assert!(!initial_prompt.contains("REVIEW_IMPACT_BODY"));
assert!(body.contains("REVIEW_IMPACT_BODY"));
assert!(source.read_skill(&old_key, None).is_err());
assert_eq!((mcp_calls, template_file_reads, explicit_uploads), (0, 0, 1));
```

- [x] 运行 `cargo test -p harnix-agent --lib reliability_tests`，确认尚无 `ContributionSource`。
- [x] 在四个解析模块抽取接受已核验字节的入口。在 `contributions.rs` 提供 `parse_entries(files: &[(String, Vec<u8>)]) -> Result<Vec<ParsedEntry>, ContributionError>`，只接收清单登记的文件。`ParsedEntry` 分命令、Skill、角色、子代理，复用 `CustomSlashCommand`、`RoleProfile`、`CustomSubagentSpec`。Skill 元数据和按需读取分开，禁止把安装路径塞进原有扫描器。限制 Skill 正文 48 KiB，资源、命令和子代理文件各 32 KiB。角色仅接受设计稿的四个字段，补来源、空模型与空回退列表。子代理不扩大工具、模型、写权限，不允许嵌套。
- [x] 在 `runtime.rs` 的 `status_snapshot`、`prepare_turn_context`、`build_role_routing_snapshot` 及读 Skill 分支合并目录，`runtime/subagents.rs` 沿用同一键。对每轮提示中展示的 Skill 和子代理保留名称到实例的映射，不能在模型回调时只拿旧名称查新目录。内置保留名不可覆盖，已有短名顺序为项目、用户，再查唯一插件和默认值。同名插件只认全名，旧引用不能按名称重新解析。状态不泄露模板。每次读取和真正调用前核对当前实例，停用后提示重新选择角色。
- [x] 在 `contributions.rs` 定义 `PluginTurn { command: Option<ContributionKey>, args: String, role: Option<ContributionKey> }`。在 `runtime.rs` 新增 `start_plugin_turn_with_guard(self: &Arc<Self>, req: SessionTurnRequest, input: PluginTurn, guard: impl Send + 'static) -> Result<(String, String), String>`，和 `start_session_turn_with_guard` 共用内部启动逻辑。区分输入来源，先处理用户显式引用，再用 `resolve_command` 在服务端调用 `render_custom_command` 替换一次。两条提示词路径都禁止对渲染结果再做 MCP、文件或斜杠展开。用户原有命令照常解析。
- [x] 重跑 `cargo test -p harnix-agent --lib reliability_tests` 和 `cargo test -p harnix-agent --lib`，检查旧命令、手选模型和附件结果不变。
- [x] 按全局检查后运行 `git commit -s -m "feat(agent): 按实例解析插件贡献并区分模板与用户输入"`。

<a id="p1a-04"></a>

### 任务 4　服务端核对实例，防止重复启动任务（A03–A05、A10）

**文件**　建 `crates/harnixd/src/plugins/agent.rs`、`crates/harnixd/tests/plugin_review.rs`。改 `crates/harnixd/src/{lib,agent,plugins/mod,plugins/rpc,plugins/scope,plugins/journal}.rs`、`crates/harnix-agent/src/runtime.rs` 的 `TaskProvenance` 构造和兼容旧记录的可选来源字段、`crates/harnixd/tests/support/plugins.rs`。模拟模型沿用 `crates/harnixd/tests/support/mock_llm.rs`。

**接口**　`WorkspaceSource` 实现任务 3 的 `ContributionSource`。`AgentManager::handle_plugin_turn(&self, req: &PluginInvokeReq, events: &EventLog, permit: crate::access::Write) -> Result<AgentSessionTurnResp, PluginError>`。`journal.rs` 增加 `RequestLog::begin(&self, key: RequestKey, digest: [u8; 32]) -> Result<Admission, PluginError>` 和 `status(&self, key: &RequestKey) -> RequestState`。`RequestKey` 为宿主用户、规范根和请求号，`Admission` 为 `New` 或 `Existing(RequestState)`。管理和调用共用。

- [x] 用 `spawn_mock_llm_capture` 模拟一次 `skill_read` 和最终回复。写 `same_request_race`、`stale_after_reenable`、`review_role_and_skill`。两条并发路径在登记前同步，分别统计任务数与模型请求数。禁止用固定睡眠制造竞态。对同一请求号改参数、停用后换新请求号重用旧实例、无权查结果分别断言。

```rust
assert_eq!(tasks_started, 1);
assert_eq!(completed.task_id, original.task_id);
assert_eq!(changed.code, "REQUEST_CONFLICT");
assert_eq!(stale.code, "PLUGIN_STALE");
assert_eq!(calls_after_stale, calls_before_stale);
assert!(first.contains("按评审清单检查 src/lib.rs"));
assert!(first.contains("按风险排序"));
assert!(!first.contains("REVIEW_IMPACT_BODY"));
assert!(second.contains("REVIEW_IMPACT_BODY"));
```

- [x] 运行 `cargo test -p harnixd --lib plugins::agent`，确认未接入 `WorkspaceSource`。真实协议用例先在内部调度验证，任务 8 开启协商后再用独立服务验证。
- [x] 在 `plugins/agent.rs` 按工作区读取快照，用 `parse_entries` 在发布前解析，拒绝未登记资源和冒号伪造。`AgentManager` 在 `get_or_open` 与 `get_or_open_fast` 中共用初始化函数，在 `set_lsp_bridge` 旁设置来源。缓存命中和配置更新不重置。`run_headless_agent_task` 只读已明确启用且核验通过的记录，使用前重查。无交互、无权或状态不明时拒绝，不安装、不申请授权。目录查询不可触发模型发现。
- [x] 在 `rpc.rs` 检查外层工作区与 `turn.workspace_root` 一致。插件命令禁止传入 prompt，角色单独选择时允许普通用户正文。检查每个目标的全名、类型、实例与当前控制权，禁止普通会话接口凭角色字符串选中插件。先核对查看结果权限，再查重复请求。对新请求原子核对实例和授权、登记在途状态。摘要覆盖操作、目标、参数、预期版本和会话选项，不存原文和密钥。重复动作返回原状态，冲突拒绝。断线后只查状态，记录丢失返回 `Unknown`。应用请求须在消耗票据前完成去重。预览、目录和状态查询都不创建业务请求记录。`RequestLog` 通过 `finish(&self, key: &RequestKey, result: RequestState) -> Result<(), PluginError>` 保存原有结果。
- [x] 从 `handle_session_turn` 抽出公共选项转换，保留脏文件、附件、模型与出站策略。`handle_plugin_turn` 将写许可交给 `start_plugin_turn_with_guard`，并在任务溯源记录全名、来源、版本与摘要。启动失败也要结束登记。停用使排队操作失效，已发出的模型内容无法撤回，实际工具调用前重新核对权限。补 `assert!(access_handover_blocked_while_running)`、`assert_eq!(lost_record, RequestState::Unknown)`。
- [x] 运行 `cargo test -p harnixd --lib plugins` 和 `cargo test -p harnix-agent --lib reliability_tests`，确认并发、断线、快速路径与模板测试通过。
- [x] 按全局检查后运行 `git commit -s -m "feat(harnixd): 按当前插件实例启动会话并去重用户请求"`。

<a id="p1a-05"></a>

### 任务 5　让动态命令与静态 L1 共存（A07）

**文件**　改 `crates/harnix-workspace/src/{commands,keymap,modules,lib}.rs`，测试就近放入三个模块。

**接口**　保留 `CommandSpec`、`Keymap::lookup` 与 `ModuleHost::dispatch`。新增 `DynamicCommands::replace(&mut self, items: Vec<DynamicCommand>) -> Result<(), String>`、`get(&self, name: &str) -> Option<&DynamicCommand>`，以及 `Keymap::effective<'a>(&'a self, chord: &KeyChord, user: Option<&'a str>) -> Option<&'a str>`。`DynamicCommand` 存自有字符串、完整所有者身份、标题、来源、默认键位和执行位置。

- [x] 写 `dynamic_keys_restore` 和 `l1_stays_local`。先注册两个实例争用同一键位，改绑，再反复停用和启用。

```rust
assert_eq!(keys.effective(&chord, Some("user.choice")), Some("user.choice"));
assert_eq!(keys.effective(&built_in, None), keys.lookup(&built_in));
assert!(commands.get("acme.review:check").is_none());
assert_eq!(word_count_after, word_count_before);
```

- [x] 运行 `cargo test -p harnix-workspace`，确认缺少动态目录和 `effective`。
- [x] 在 `commands.rs` 建立按全名索引的独立目录，只接收服务端插件命令，验证完整候选后替换。`keymap.rs` 加 `replace_suggestions(&mut self, items: &[DynamicCommand]) -> Vec<KeyChord>`，沿用原有字母大小写归一化，优先用户、现有默认、插件建议。冲突返回对应键位，并从目录取得双方来源。按所有者清除，禁止泄漏字符串换取静态引用。`modules.rs` 的字数统计继续使用当前 `EditorDocument`。
- [x] 重跑 `cargo test -p harnix-workspace`，新旧路由均通过。
- [x] 按全局检查后运行 `git commit -s -m "feat(workspace): 支持动态命令和可撤销的插件键位"`。

<a id="p1a-06"></a>

### 任务 6　验证主题和高亮声明（A09）

**文件**　改 `crates/harnix-theme/src/lib.rs`、`crates/harnix-editor/src/highlight.rs`、`crates/harnixd/src/plugins/{mod,scope}.rs`。建 `crates/harnixd/tests/fixtures/plugins/acme.appearance/{harnix-plugin.json,commands/inspect.md,theme.json,rust.scm}`。测试放在主题和高亮模块。

**接口**　`ThemeTokens::with_plugin_accent(self, accent: Rgba) -> Self` 只改 `colors.text.accent`。`SyntaxHighlighter::set_plugin_query(&mut self, source: Option<&str>) -> Result<(), String>` 在内部使用 Tree-sitter，不暴露第三方类型。P0 的 `entries` 只传声明数据，不传本机包路径。

- [x] 写 `restore_accent` 与 `invalid_query_preserves_previous`，深浅两种主题都测。在一份 Rust 文档上比较实际高亮结果。

```rust
assert_eq!(base.with_plugin_accent(accent).colors.text.accent, accent);
assert_eq!(restored, base);
assert!(highlighter.set_plugin_query(Some("(identifier) @function")).is_ok());
assert!(highlighter.set_plugin_query(Some("(")).is_err());
assert_eq!(spans_after_error, spans_before_error);
assert_eq!(spans_after_disable, original_spans);
```

- [x] 运行 `cargo test -p harnix-theme` 与 `cargo test -p harnix-editor --lib highlight`，确认上述接口缺失。
- [x] 在 `acme.appearance` 使用 `themes: ["theme.json"]`、`highlights: {"rust":"rust.scm"}`、`commands: ["commands/"]` 和 `keybindings: [{"command":"inspect","chord":"Ctrl+N"}]`。`commands/inspect.md` 只含「检查当前文件」。这组键与已有默认键冲突时保留默认值并提示来源。主题文件仅覆盖语义字段 `text.accent`，使用四个 u8 通道。服务端只下发经清单和大小检查的声明。编辑器仅允许 Rust、Go，先编译新查询再替换，`None` 恢复原规则。保留 2 MiB 和单行 4096 字节的降级逻辑。禁止加载动态语法库。
- [x] 重跑上述两条命令，验证非法查询和停用不会破坏原配置。
- [x] 按全局检查后运行 `git commit -s -m "feat(editor): 支持可恢复的插件配色和高亮查询"`。

<a id="p1a-07"></a>

### 任务 7　客户端协商和目录同步（A08）

**文件**　改 `crates/harnix-desktop/src/{client,remote,ui,ui/access,ui/tests_v3}.rs`。建同目录下 `client/plugins.rs`、`ui/plugins.rs`、`ui/tests_v3/plugins.rs`。测试使用 `tests_v3::state()` 和 `TestClientCommands`。

**接口**　`DaemonClientHandle::request_plugin(&self, generation: u64, req: PluginRequest)` 通过 `ClientCommand` 发送，`ClientEvent` 返回连接代次、工作区、请求号和结果。`PluginRequest` 包装 P0 五组请求。`PluginUi::accept_catalog(&mut self, generation: u64, root: &str, response: PluginCatalogResp) -> bool` 决定能否发布。

- [x] 写 `late_catalog` 和 `reconnect_resets_revision`。先从 A 切到 B，再到达 A 的旧回包。随后重连 B，新服务端版本从小值起步。同一连接上的旧快照也要丢弃。

```rust
assert!(!ui.accept_catalog(old_connection, root_a, old_high_revision));
assert!(!ui.accept_catalog(current, root_b, older));
assert!(ui.accept_catalog(reconnected, root_b, first_snapshot));
assert_eq!(draft_after, draft_before);
assert_eq!(attachments_after, attachments_before);
```

- [x] 运行 `cargo test -p harnix-desktop --lib ui::tests_v3::plugins`，确认 `PluginUi` 未定义。
- [x] 在 `client.rs`、`remote.rs` 两条握手路径使用 P0 的 `open_control_with_features`，把最终交集存入 `ActiveConn`。旧端返回空时不发新消息。`ui/access.rs` 在订阅中设置 `watch_plugins`。首次订阅成功、切换工作区、重连和新通知触发目录请求，通知只作刷新信号。连接变化丢弃旧缓存，连接内按根和 revision 过滤，客户端不接收模板正文。
- [x] 在 `client/plugins.rs` 发送请求并关联回复。用本次启动的唯一前缀和递增计数生成请求号。重试保留原号，新动作分配新号。只在本机导入时从私有 runtime 目录读取凭据，禁止打印或转发。遇到未知结果仅发送 `PluginRequestStatusReq`，禁止自动重发。`ui/plugins.rs` 在同一帧更新命令、角色、键位和外观。
- [x] 重跑上述桌面测试，确认旧回复和断线不改变输入。
- [x] 按全局检查后运行 `git commit -s -m "feat(desktop): 协商插件能力并按连接同步工作区目录"`。

<a id="p1a-08"></a>

### 任务 8　开放完整工作台的导入和调用入口（A03、A04、A08–A10）

**文件**　改 `crates/harnix-desktop/src/{ui,ui/plugins,ui/palette,ui/tests_v3/plugins}.rs`、`crates/harnixd/src/{lib,plugins/rpc}.rs` 和 `crates/harnixd/tests/{plugin_access,plugin_install,plugin_review,support/plugins}.rs`。沿用 `ui/workspaces.rs` 的 `FileDialogOptions` 目录选择方式。

**接口**　`DesktopState::try_submit_plugin(&mut self, raw: &str, turn: AgentSessionTurnReq) -> bool` 在普通模板展开前截取插件请求。`DesktopState::apply_plugin_reply(&mut self, request_id: &str, reply: Result<PluginInvokeResp, ErrorResp>)` 按请求恢复或结束草稿。沿用 `build_session_turn_request`、任务 5 的 `effective` 和任务 7 的 `request_plugin`。

- [x] 写 `review_from_two_windows`、`stale_keeps_draft`、`appearance_and_light_mode`。先让 A 导入，B 旁观。A 停用后交接，B 用新请求号提交旧目标。让同一命令走斜杠、面板和键位三种入口。对不支持管理的模式、SSH、本机无证明和无写权逐项检查。补 `assert!(remote_catalog_ok && !remote_picker_visible)` 和 `assert!(import_without_proof.is_err())`。

```rust
assert_eq!(target.full_name, "acme.review:check");
assert!(turn.prompt.is_empty());
assert_eq!(args, "src/lib.rs");
assert_eq!(draft, "/acme.review:check src/lib.rs");
assert_eq!(images_after, images_before);
assert_eq!(dirty_buffer_after, dirty_buffer_before);
assert_eq!(automatic_retries, 0);
assert!(!light_mode_shows_management);
```

- [x] 运行 `cargo test -p harnix-desktop --lib ui::tests_v3::plugins`，确认缺少提交流程。加入需新端握手的集成用例后运行 `cargo test -p harnixd --test plugin_review`，确认此时服务端仍未宣告可用。
- [x] 在 `ui/palette.rs` 的 `Target` 增加动态命令和三个内置入口「从本地目录导入插件」「启用插件」「停用插件」。预览卡显示规范来源、版本、摘要、工作区、贡献、能力和「不启动外部程序」。可仅安装或安装并启用。仅本机允许选目录，SSH 可同步已启用目录。轻量、未连接、仅 SFTP 模式隐藏管理。旁观者可看目录，写入前检查 `whole_workspace()`，服务端再次检查。
- [x] 在 `ui.rs` 的 `try_handle_slash_command`、`submit_agent_prompt_with_images`、队列和键盘分发处保留实例身份。面板与键位只填入文本命令，用户确认才发送。角色选择独立携带 `PluginTarget`。旧用户命令仍按原模板展开。已选插件失效时禁止按同名资源重新解析、退回普通提示词或静默重发。收到 `PLUGIN_STALE` 保留输入和图片，刷新目录，等待用户重选。停用后撤下相应键位、角色和主题，刷新搜索，保留脏缓冲。
- [x] 在 `harnixd/src/lib.rs` 仅在宿主就绪时启用协商。旧连接仍传空列表，保留 P0 未协商测试。将任务 1、2、4 中的真实协议场景接到 `run_daemon_until`，用 `support/plugins.rs` 复用临时根、目录订阅和控制权交接。
- [x] 运行 `cargo test -p harnixd --test plugin_access --test plugin_install --test plugin_review` 和 `cargo test -p harnix-desktop --lib ui::tests_v3::plugins`。所有新用例通过，`AgentStatusResp.custom_commands` 不含插件正文。
- [x] 按全局检查后运行 `git commit -s -m "feat(desktop): 从工作台导入、启停并调用声明式插件"`。

<a id="p1a-09"></a>

### 任务 9　用干净目录重放，记录回退结果（A01–A10）

**文件**　改 `crates/harnixd/tests/{plugin_review,support/plugins}.rs`。建 `crates/harnixd/tests/fixtures/plugins/README.md` 和 `docs/reports/plugin-p1a.md`。若发现失败，修复所在任务列出的文件，按同一用例重新验证。

**接口**　复用 `run_daemon_until`、`PluginRequestStatusReq`、`PluginCatalogReq` 和 `spawn_mock_llm_capture`。在 `support/plugins.rs` 提供 `PluginHarness::restart(&mut self) -> std::io::Result<()>`，关闭旧连接和服务，沿用安装根、工作区与模型计数，重新握手并订阅。只在测试程序中暴露。

- [x] 写 `review_restart_and_rollback`。按落地方案第 1 节四步重放，再改源目录、重启、篡改安装副本。另装外观包证明故障隔离。旧客户端空能力握手后再发送一次原有用户命令。

```rust
assert_eq!(after_source_change, original_digest);
assert_ne!(before_restart.instance_id, after_restart.instance_id);
assert_eq!(calls_after_old_target, calls_before_old_target);
assert_eq!(review_state, "Suspended");
assert!(appearance_enabled && legacy_command_ok);
assert_eq!(legacy_plugin_messages, 0);
```

- [x] 运行 `cargo test -p harnixd --test plugin_review review_restart_and_rollback -- --exact`，确认缺少重启测试入口。
- [x] 实现 `restart`。用真实停机信号等待后台任务退出，不清空用户状态。再测回退顺序，先停止接收插件请求，再取消排队任务、核对在途结果，撤下动态目录与样式，重新以空功能列表连接。确认安装、工作区选择与审计仍可恢复。
- [x] 重新运行上述命令，预期 `1 passed`，再跑 `cargo test -p harnixd --test m2_services workspace_access_grants_only_current_request_and_refuses_stale_writes -- --exact`。
- [x] 在 README 写明样例目录、三项贡献、操作和预期反馈。报告逐项列出 A01–A10 对应的测试名、平台、版本、实际结果与未测项目。区分自动化重放和真实桌面手动操作，不将未做的实测标为通过。
- [x] 按全局检查后运行 `git commit -s -m "test(plugin): 验收双窗口、重启、旧客户端和故障隔离"`。

**交付检查**　重跑 P0 的 C01–C06，确认 A01–A10 和原有 Agent、L1、控制权、轻量模式回归全部通过。任务 8 开放入口后若回归失败，恢复服务端不宣告该功能的默认值，保留磁盘数据并复测旧版路径。P1b 另行评审。
