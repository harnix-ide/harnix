# 插件 P0 实施计划 · 让宿主规则可以独立验证

> **给执行者**　逐项勾选 `- [ ]`。由用户选定执行方式后，使用 `superpowers:subagent-driven-development`（推荐）或 `superpowers:executing-plans` 执行。

**Goal**　在没有插件运行时和真实模型的情况下，通过 C01–C06，证明非法包、越权调用和过期实例都不能产生副作用。

**Architecture**　新增 `harnix-plugin` 承载纯数据和判断。`harnixd` 读取真实文件、验签并持有写许可。协议只传结构化身份和结果。P0 以测试宿主跑通访问检查，正式服务端不宣告插件可用。

**Tech Stack**　Rust、serde_json、semver、sha2、ring、prost、yamux、Tokio。wit-parser 只用于测试。

**Spec**　[落地方案第 1–3、5 节](../specs/2026-12-27-plugin-system-rollout-design.md) · [V2 规格第 2.4、3、4.3、6.1 节](../../design/plugin-system-v2.md) · [下一批 P1a](2026-12-27-plugin-p1a-declarative.md) · [任务索引](2026-12-27-plugin-system-tasks.md)

## Global Constraints

- Rust `1.100.1`、edition `2024`、工作区版本 `0.3.2`。沿用工作区 lint、`unsafe_code = "forbid"` 和 `publish = false`。文档、注释、提示用白话中文，桌面文案沿用中英切换。
- `PROTOCOL_VERSION_MIN/MAX = 2`，仅双方协商 `plugin_catalog_v1` 后使用插件消息。保留原有 L1、用户命令和轻量模式。插件 API 测试版本为 `1.0.0`。
- 本计划属于 V2，沿用[桌面发布顺序](../../requirements/desktop-release.md)。路径从仓库根算。测试用临时用户目录、工作区和密钥，禁用外网，不读取真实用户配置。
- 每项提交前依次运行 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --all-features`。三条都返回 0 后，只暂存该项列出的改动，执行 `git diff --cached --check` 和该项的签署提交命令。定向测试必须实际命中列出的用例。
- 生产代码中只有 `harnixd` 直接依赖 `harnix-plugin`。新库不读写磁盘，不引入网络、渲染、模型、Wasmtime。`harnix-core` 不动。签名验证仅在服务端执行。

## Review Focus

1. JSON 嵌套对象的重复键不会被后值悄悄覆盖。任务 1 测 `duplicate_nested_key`。
2. 同一份包调换文件枚举顺序后摘要不变，改可执行位后摘要变化。任务 2 测 `stable_digest`。
3. 停用后立即启用同一版本，迟到的注销事件不能删除新实例。任务 3 测 `late_unload`。
4. 同一传输上另开的控制流未协商插件能力时，不能借第一条流调用。任务 4 测 `separate_control_streams`。
5. 父目录的写入者遇到另一个窗口持有的子工作区时不能发起全区命令。任务 5 测 `nested_writer`。

---

## 文件和顺序

| 任务 | 主要文件 | 可独立检查的结果 |
| --- | --- | --- |
| 1 | `crates/harnix-plugin/src/{manifest,resolve,lock}.rs`、`wit/` | 清单、依赖图、WIT、锁记录可检查 |
| 2 | 同一库的 `trust.rs`、`crates/harnixd/src/plugins/verify.rs` | 对实际文件验签，按来源判断是否可安装 |
| 3 | `crates/harnix-plugin/src/{capability,catalog,lifecycle,testing}.rs` | 无界面宿主能演练授权、冲突和失效 |
| 4 | `crates/harnix-protocol/src/{messages,mux,lib}.rs` | 新旧客户端可以互通 |
| 5 | `crates/harnixd/src/{lib,access,plugins/rpc}.rs` | 双窗口用真实许可验证拒绝路径 |

对应设计稿的提交组 01、02、03。把验签与授权、协议与服务端访问检查分别提交，便于单独复查。执行前确认 V2 规格含 `acme.review`、`acme.svn-tools` 与 `world full-plugin`。使用 [V2 规格](../../design/plugin-system-v2.md) 的 2026-12-27 修订版作为测试样例来源。

<a id="p0-01"></a>

### 任务 1　解析清单，确定依赖顺序（C01、C02）

**文件**　改 `Cargo.toml`、`Cargo.lock`、`AGENTS.md` 中的 crate 列表。建 `crates/harnix-plugin/Cargo.toml`、`src/{lib,manifest,resolve,lock}.rs`、`tests/contract.rs`、`tests/fixtures/{review,svn,plugins.lock}.json`、`wit/plugin.wit`，后几项相对新 crate。

**接口**　`manifest.rs` 产出 `parse_manifest(bytes: &[u8]) -> Result<Manifest, Vec<Diagnostic>>`、`validate_files(m: &Manifest, files: &[FileFact]) -> Result<(), Vec<Diagnostic>>`、`check_exports(world: World, names: &[String]) -> Result<(), Diagnostic>`。`resolve.rs` 提供 `resolve(packages: &[Package], host_api: &semver::Version) -> Result<LoadOrder, ResolveError>`。`lock.rs` 提供 `decode_lock(bytes: &[u8]) -> Result<PluginLock, Diagnostic>`、`encode_lock(lock: &PluginLock) -> Result<Vec<u8>, Diagnostic>`。由 `lib.rs` 导出。

- [x] 把 V2 第 2.4 节两个 JSON、第 6.1 节锁记录和第 4.3 节整段 WIT 分别存入上述文件。用 `include_str!` 按章节对比文档和样例，JSON 比解析后的值，WIT 比去掉首尾空白后的内容。用 `wit_parser::Resolve` 读取包，检查三个 world 展开后的导出。写出以下断言，`review` 等变量取自对应样例。

```rust
// examples_match_spec
assert_eq!(parse_manifest(review).unwrap().id, "acme.review");
assert_eq!(parse_manifest(svn).unwrap().id, "acme.svn-tools");
assert_eq!(decode_lock(&encode_lock(&lock).unwrap()).unwrap(), lock);
assert_eq!(worlds.len(), 3);
assert_eq!(check_exports(World::Tool, &base_exports).unwrap_err().field, "tools");
// duplicate_nested_key
assert!(parse_manifest(&duplicate_roles).unwrap_err().iter().any(|d| d.code == "DUPLICATE_KEY"));
// bad_graph_and_paths
assert_eq!(resolve(&cycle, &api).unwrap_err(), ResolveError::Cycle(vec!["a.one".into(), "b.two".into(), "a.one".into()]));
assert!(validate_files(&manifest, &escaped).is_err());
```

- [x] 注册工作区成员并创建最小库目标，继承 workspace package 和 lint。运行 `cargo test -p harnix-plugin --test contract`，确认缺少 `parse_manifest` 等导出。用同一份 review 清单构造两个 `roles` 键，不能先过 `serde_json::Value` 丢掉重复键。
- [x] 在 `manifest.rs` 用 serde 递归访问对象后再转强类型。`Diagnostic` 至少含 `file, field, code`。限制 `schema_version = 1`，拒绝双清单、空名、有歧义的冒号、缺入口、无效能力范围、重复文件映射、绝对路径、父路径、链接和重复规范路径。`FileFact` 含相对路径、文件类型和可执行位。目录贡献匹配文件前缀，入口和 Schema 必须是普通文件。`handler` 必须与 `runtime` 对应。除 V2 两个例子外，给声明字段 `agents: Vec<String>`、`themes: Vec<String>`、`highlights: BTreeMap<String, String>` 和 `keybindings: Vec<KeyBinding>` 增加表测，`KeyBinding` 含字符串 `command` 和 `chord`，命令只引用包内贡献。
- [x] 在 `resolve.rs` 让 `Package` 携带清单与 `PackageRef { id, source, version, content_sha256 }`。按 ID 排序后拓扑遍历，`LoadOrder` 保存依赖在前的 ID 列表。用 `semver = "1"` 核对宿主 API 和全部版本要求。补 `assert!(resolve(&bad, &api).is_err())` 表测缺依赖、来源冲突、版本无交集和错误 API。打乱输入再次断言顺序一致。锁记录保留来源和提交号，损坏或未知版本必须报错。
- [x] 在 `manifest.rs` 定义 `World::{Base,Tool,Full}`。基础要求 `activate/deactivate`，工具再要 `tools`，完整再要 `commands/context/hooks/events/views`。将 `wit-parser = "0.221.3"` 放在 dev-dependencies，WIT 测试从实际导出构造 `base_exports`，不手抄预期当输入。
- [x] 重跑 `cargo test -p harnix-plugin --test contract`，全部通过。
- [x] 更新工作区说明，按全局检查后运行 `git commit -s -m "feat(plugin): 校验清单、依赖、锁记录和 WIT 契约"`。

<a id="p0-02"></a>

### 任务 2　核对实际文件和来源（C03）

**文件**　改 `Cargo.toml`、`Cargo.lock`、`crates/harnix-plugin/src/lib.rs`、`crates/harnixd/{Cargo.toml,src/lib.rs}`。建 `crates/harnix-plugin/src/trust.rs`、`crates/harnixd/src/plugins/{mod,verify}.rs`。单元测试放在 `verify.rs`。

**接口**　使用任务 1 的 `parse_manifest`、`validate_files`、`PackageRef`。`trust.rs` 输出 `evaluate_source(policy: &SourcePolicy, origin: &Origin, verification: Verification) -> TrustDecision`。`verify.rs` 输出 `verify_package(staged: &Path, policy: &VerifyPolicy) -> Result<VerifiedPackage, VerifyError>`、`content_digest(files: &[FileRecord]) -> [u8; 32]`。`VerifyPolicy` 包含宿主确定的来源、可信密钥、签名要求和已确认摘要。`VerifiedPackage` 保存 `package: Package`、`files: Vec<FileRecord>` 和 `decision: TrustDecision`。

- [x] 用临时目录和测试密钥创建 review 包。`signed_dir` 含有效签名，`unsigned_dir` 不含签名。写 `stable_digest` 和 `signature_matrix`。`reordered` 只逆转文件顺序，`changed_mode` 只切换可执行位。

```rust
assert_eq!(content_digest(&files), content_digest(&reordered));
assert_ne!(content_digest(&files), content_digest(&changed_mode));
assert_eq!(verify_package(signed_dir, &signed).unwrap().decision, TrustDecision::Allow);
assert_eq!(verify_package(unsigned_dir, &third_party).unwrap().decision, TrustDecision::Ask);
assert!(verify_package(signed_dir, &wrong_publisher).is_err());
for policy in [&unsigned_official, &unsigned_enterprise, &forced_dev] {
    assert!(verify_package(unsigned_dir, policy).is_err());
}
```

- [x] 在 `harnixd` 注册模块，运行 `cargo test -p harnixd --lib plugins::verify`，先看到缺少 `verify_package`。分别使用有、无签名的副本，禁止把有效签名用例的签名带到缺签名用例。
- [x] 在 `verify.rs` 复用工作区 `sha2`，使用锁文件已有的 `ring 0.17` 的 Ed25519 验签接口。`FileRecord` 保存 `FileFact` 和读取到的字节。按规范 UTF-8 相对路径排序，用小端 u64 长度标明路径和内容边界，依次加入路径、类型、可执行位、内容。提议以独立的 `harnix-plugin.sig` 保存发布者标识和签名字节，从清单文件集摘要中排除。签名输入按同一长度规则串联 ID、版本和摘要。宿主缓存不参与计算，拒绝路径别名、非常规文件和复制期间的类型变化。
- [x] 在 `trust.rs` 区分官方、企业、第三方、开发来源。已提供却验证失败的签名一律拒绝。强制签名时不豁免开发包。第三方只有明确确认相同来源和摘要后才放行。增加 `assert!(verify_package(tampered, &signed).is_err())` 和无效签名第三方用例。
- [x] 重跑 `cargo test -p harnixd --lib plugins::verify`，上述用例全部通过。
- [x] 按全局检查后运行 `git commit -s -m "feat(plugin): 按文件摘要、来源和发布者核验插件包"`。

<a id="p0-03"></a>

### 任务 3　检查授权，按实例维护目录（C04）

**文件**　改 `crates/harnix-plugin/src/lib.rs`。建同目录 `{capability,catalog,lifecycle,testing}.rs` 和 `crates/harnix-plugin/tests/policy.rs`。

**接口**　沿用 `PackageRef`。`capability.rs` 提供 `decide(ctx: &CallContext, action: &Action) -> Decision`。`catalog.rs` 提供 `build_catalog(items: &[Contribution]) -> Result<CatalogSnapshot, Conflict>`。`lifecycle.rs` 提供 `transition(current: &Instance, event: Event) -> Result<Instance, TransitionError>`。`testing.rs` 的 `MockPluginHost::call(&mut self, ctx: &CallContext, action: &Action) -> Decision` 使用以上规则，仅记录通过的调用。

- [x] 写 `grants_stay_scoped` 和 `late_unload`。`read` 只读已授权范围，`old` 与 `new` 是同版本的两次启用。对未获准的工作区、来源、摘要、过期实例、越界动作、撤销、Agent 限制和无头询问分别建立上下文。

```rust
assert_eq!(host.call(&allowed, &read), Decision::Allow);
for ctx in denied { assert_eq!(host.call(&ctx, &read), Decision::Deny); }
assert_eq!(host.calls.len(), 1);
assert_eq!(decide(&interactive, &read), Decision::Ask);
assert_ne!(old.reference, new.reference);
assert!(transition(&new, Event::Disable(old.reference.clone())).is_err());
assert_eq!(new.state, State::Loaded);
```

- [x] 运行 `cargo test -p harnix-plugin --test policy`，确认 `decide` 等尚未定义。
- [x] 在 `capability.rs` 把 `CapabilityGrant` 绑定到用户、规范工作区、来源、ID、内容摘要、动作与范围。检查连接控制权、实际目标、清单、用户授权、宿主策略、调用方及 Agent 限制。明确拒绝优先。无交互时 `Ask` 转 `Deny`。文本贡献只能按已确认的用途使用，不由空能力列表推导执行权。`MockPluginHost` 注入时间、实例和许可结果，拒绝时记录原因但不递增调用计数。
- [x] 在 `lifecycle.rs` 定义 `InstanceRef { workspace: String, plugin_id: String, instance_id: String, generation: u64 }`。启用分配新身份，纯声明包只到 `Loaded`。支持 `Installed/Loaded/Active/Suspended/Faulted`。在 `catalog.rs` 按插件 ID、类型、本地名构造键，记录 `client/server`、来源和实例，禁止插件注册客户端处理器。全名冲突失败，短名歧义只保留全名。增加 `catalog_order`，断言 `assert_eq!(build_catalog(&a), build_catalog(&reversed))` 和 `assert!(build_catalog(&duplicate).is_err())`。
- [x] 重跑 `cargo test -p harnix-plugin --test policy`，两组拒绝和排序均通过。
- [x] 按全局检查后运行 `git commit -s -m "feat(plugin): 按工作区、授权和实例维护贡献目录"`。

<a id="p0-04"></a>

### 任务 4　协商可选协议并验证旧端（C05）

**文件**　改 `crates/harnix-protocol/src/{messages,mux,lib}.rs`、`crates/harnixd/src/lib.rs`。建 `crates/harnix-protocol/src/messages/plugins.rs`。测试放 `messages.rs::v2_tests`、`mux.rs`，用 `rg -n 'Hello(Req|Resp) *\{' crates` 核对所有构造点。

**接口**　保留 `MuxClient::open_control_and_hello`，新增 `open_control_with_features(&self, client_id: &str, client_version: &str, token: &str, features: &[String]) -> io::Result<(MuxStream, HelloResp)>`。`negotiate_plugins(offered: &[String], enabled: bool) -> Vec<String>` 返回去重交集。协议类型单独定义，禁止依赖插件 crate。

- [x] 在旧版测试结构中只保留 Hello 原字段 1–5。写 `hello_v2_compat`、`separate_control_streams`。让测试对端在同一 Mux 上分别接受两次握手，只有第一次请求功能。`legacy` 为旧版编码，`first/second` 是两条控制流各自收到的响应。

```rust
assert!(HelloReq::decode(legacy.as_slice()).unwrap().features.is_empty());
assert_eq!(first.features, ["plugin_catalog_v1"]);
assert!(second.features.is_empty());
assert_eq!(first.chosen_version, 2);
assert!(negotiate_plugins(&first.features, false).is_empty());
assert!(LegacyResp::decode(first.encode_to_vec().as_slice()).unwrap().accepted);
```

- [x] 运行 `cargo test -p harnix-protocol`，确认旧结构缺少 `features`。
- [x] 为 `HelloReq/HelloResp` 追加 tag 6 的 `repeated string features`。原方法用空列表调用新方法。失败握手永远返回空列表。仅成功协商的控制流可发插件 RPC。`harnixd` 逐条控制流保存协商结果，P0 正式入口传 `enabled = false`，不依赖连接级 `conn_auth` 判断具体功能。
- [x] 在 `plugins.rs` 定义下表的消息。更新 `ControlEnvelope` 的 `oneof` 标签表、`Payload` 变体、导入和 `lib.rs` 导出。按表中字段顺序从 1 递增。已有最高编号为 109，实施前再核对。`workspace_root` 必填，版本为 u64，业务请求号是字符串，独立于帧的 `id`。

| 控制消息请求 / 响应 tag | 请求字段 | 返回内容 |
| --- | --- | --- |
| `PluginCatalogReq/Resp` 110 / 111 | workspace_root、可选 known_revision | revision、unchanged、entries、packages。每项带全名、类型、标题、来源标签、实例、执行位置和可选界面声明。包列表含版本、摘要、安装和启用状态，隐藏用户路径 |
| `PluginPreviewReq/Resp` 112 / 113 | workspace_root、source_dir、local_proof | ticket、source、version、digest、contributions、expires_ms |
| `PluginApplyReq/Resp` 114 / 115 | workspace_root、action、ticket、package、expected_revision、request_id、local_proof | 安装状态、启用状态、revision、失败原因。action 取 install、install_enable、enable、disable、cancel |
| `PluginInvokeReq/Resp` 116 / 117 | workspace_root、command、args、role、request_id、turn | `AgentSessionTurnResp`。command 与 role 各为可选的 `PluginTarget`，至少一个存在 |
| `PluginRequestStatusReq/Resp` 118 / 119 | workspace_root、request_id | state、可选 apply 或 invoke 的既有结果 |

- [x] `PluginTarget` 含全名和 `PluginInstance`，后者复制 `InstanceRef` 的四个字段。`turn` 复用 `AgentSessionTurnReq`，命令模式下 prompt 必须为空。`package` 只引用已安装身份。请求方不能指定服务端信任级别。拒绝用已有 `ErrorResp`。在 `WorkspaceAccess` 的 tag 10 追加可选 `PluginCatalogChanged { workspace_root, revision }`，随已协商的工作区订阅推送。`WorkspaceRequest` 追加 tag 5 的 `watch_plugins: bool`。补 `plugin_frames_roundtrip`，对十种载荷及订阅通知断言 `assert_eq!(decoded, original)`。
- [x] 运行 `cargo test -p harnix-protocol`，旧版互通和新消息均通过。
- [x] 按全局检查后运行 `git commit -s -m "feat(protocol): 在 v2 握手中协商插件目录和调用消息"`。

<a id="p0-05"></a>

### 任务 5　验证工作区订阅与写许可（C06）

**文件**　改 `crates/harnixd/src/{lib,access,plugins/mod}.rs`，建 `crates/harnixd/src/plugins/rpc.rs`、`crates/harnixd/tests/{plugin_access,support/plugins}.rs`、`docs/reports/plugin-p0.md`。参照 `crates/harnixd/tests/m2_services.rs` 的 `next_access` 与 `workspace_access_grants_only_current_request_and_refuses_stale_writes`。

**接口**　沿用 `Access::whole(self: &Arc<Self>, client: u64, root: &str, notify: bool) -> Result<Write, String>`。新增 `Access::watched_root(&self, client: u64, root: &str) -> Result<PathBuf, String>`、`plugins::rpc::classify(p: &Payload) -> Option<PluginAccess>`。`PluginAccess` 分 `Read/Manage/Invoke`。服务端单元测试向内部调度函数传入已协商标识和计数型假处理器，正式二进制无开启测试宿主的参数。

- [x] 写 `nested_writer`、`watch_required`、`handover_invalidates_preview`。集成测试用 `run_daemon_until` 启动真实服务，检查未协商时插件请求失败、普通命令可用。`rpc.rs` 单元测试在相同调度路径传入测试处理器，验证真实 `Access`。子区先建立独立写权，再打开父区。交接后用原预览者提交。

```rust
assert!(access.watched_root(unsubscribed, root).is_err());
assert!(access.whole(parent_writer, root, false).is_err());
assert_eq!(observer_error.code, "WORKSPACE_READ_ONLY");
assert_eq!(old_owner_error.code, "WORKSPACE_READ_ONLY");
assert_eq!((file_writes, model_requests), (0, 0));
```

- [x] 运行 `cargo test -p harnixd --lib plugins::rpc` 和 `cargo test -p harnixd --test plugin_access`，确认访问方法缺失或未协商请求落入旧分支。
- [x] 在 `access.rs` 按连接和规范根统计存活的 watch，断流或断线释放。`Access::begin` 会自动加入工作区，故先验证活动订阅，再申请许可。目录、状态只读。用 `classify` 让预览、确认、取消、启停均归为 `Manage`，命令归为 `Invoke`。`write_permission` 显式处理预览、确认、取消、启停与调用，用 `access.whole(conn_id, root, false)` 避免增加文件版本。无权时返回 `WORKSPACE_READ_ONLY`。在 `dispatch_control_payload` 进入写许可分支前拦住未协商请求，避免自动加入。
- [x] 在 `lib.rs` 给每条控制流传递协商标记，连接级只记录是否存在协商过的控制流供 watch 校验。`access.rs` 单独保存插件 revision，变化时唤醒已有订阅，按根、连接和 `watch_plugins` 过滤，不广播模板、票据或路径详情。补 `assert_eq!(before.revision, after.revision)`，确认启停通知不增加文件版本。`support/plugins.rs` 将测试服务启动、双连接和订阅封装成 `PluginHarness`，保留临时根、连接和关闭句柄，供 P1a 复用。
- [x] 重跑上述两个目标，再运行 `cargo test -p harnixd --test m2_services workspace_access_grants_only_current_request_and_refuses_stale_writes -- --exact`。前者覆盖协商后的权限分支，后者仍通过。运行 `cargo test -p harnix-plugin` 和 `cargo test -p harnix-protocol`，核对 C01–C06。
- [x] 在 `docs/reports/plugin-p0.md` 记录版本、平台、实际命令、拒绝原因、调用次数与未覆盖平台。按全局检查后运行 `git commit -s -m "feat(harnixd): 在插件分发前检查订阅、控制权和许可"`。

**交付检查**　六项均通过且默认握手无插件功能才进入 P1a。失败时保持正式入口关闭。P0 没有安装状态或外部进程需要回退，不能据此宣称 WASM、进程隔离或第三方代码已经验收。
