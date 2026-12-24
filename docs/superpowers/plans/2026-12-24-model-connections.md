# 多供应商连接与模型选择 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 去掉全局默认模型和独立思考深度设置，让用户配置多条供应商连接，在会话输入框按连接分组选模型和推理等级，并按会话记住选择。

**Architecture:** `harnix-workspace` 保存用户级连接配置；`harnix-agent` 提供连接查找、地址规范化、密钥解析、迁移和按连接生成模型目录；`harnixd` 负责连接增删改的写盘顺序、配置响应和 v2 测试连接；桌面端只展示服务端状态并提交连接操作和会话级选择。协议版本升到 2，所有运行路径只认连接列表，不再回退旧 `default_provider/default_model`。

**Tech Stack:** Rust 1.100.1、prost 协议消息、tokio、Rune 桌面 UI（`Runtime::new` headless 测试）、TOML 用户配置、`credentials.json`。

**Spec:** `docs/superpowers/specs/2026-12-24-model-connections-design.md`

## Global Constraints

- 协议版本 `PROTOCOL_VERSION_MIN = 2`、`PROTOCOL_VERSION_MAX = 2`；旧版本握手直接拒绝。
- 连接配置、`provider_base_urls`、`base_url`、旧 `default_provider/default_model` 只从用户级配置读取；项目层和工作区层出现时忽略并产生诊断。
- 配置加载、内存迁移、模型目录刷新、后台整理都不能写入或删除 `credentials.json`；只有用户显式保存密钥、清除密钥、删除连接时才改密钥文件。
- 密钥优先级固定为：匹配当前规范化有效地址的保存密钥 > 仅默认地址可用的环境变量 > 无密钥；环境变量按连接 `kind` 的 `api_key_env` 查找。
- 连接地址只取连接配置的规范化有效地址；运行时忽略 `base_url_override`、项目覆盖、角色绑定里的 `@地址`。桌面端发给后端的 `base_url_override`、`api_key_override` 一律为空。
- 状态码、文案和字段名按设计文档；不新增额度/配额面板，不显示假额度。回复和文档用白话文。
- 各 crate 保持 `unsafe_code = forbid`、`publish = false`；提交使用 `git commit -s`。
- 当前工作区有上一轮已验收但未提交的桌面 UI 改动，不能回滚。**开始 Task 1 前**，先把这些已有改动单独提交成基线（只 `git add` 已跟踪的 `crates/harnix-desktop`、`crates/harnix-theme`、`docs/design/ui-architecture.md` 和 `crates/harnix-desktop/src/ui/popover.rs`），提交说明写“chore: 保存已验收的桌面端 UI 改动”。后续每个任务只提交本任务改的文件，不使用 `git add -A`。

## Review Focus

1. **凭据文件损坏或不可读**（保存中途、加载时、目录被误改）——应该给出“凭据文件不可读”错误，不把旧密钥当空密钥悄悄继续，也不写回半截配置；由 Task 2、Task 6 的损坏文件测试覆盖。
2. **同类型多条连接共用默认地址且环境变量存在**——每条连接必须优先用自己的保存密钥，环境变量只在没有匹配保存密钥且地址是默认地址时生效；由 Task 2、Task 5 测试覆盖。
3. **旧配置里的奇怪绑定**（`@地址`、纯模型名、`auto`、非预设旧 id、只用环境变量的自定义地址）——不能把密钥发到旧地址，不能生成没有密钥的坏连接，必须给出诊断；由 Task 2、Task 5 测试覆盖。
4. **写盘只完成一半**（配置写成功但密钥写/删失败）——旧密钥不能用于新地址，界面必须刷新成服务端真实状态而不是继续显示“已保存”；由 Task 6、Task 8 测试覆盖。
5. **选择器和输入法边界**（输入法组合时按 Esc、搜索后刷新模型、展开推理等级再按方向键、连接被删除、没有连接时点发送）——不能误关弹窗、丢搜索词或发出空选择请求；由 Task 9、Task 10 测试覆盖。

---

### Task 1: 用户级连接配置结构

**Files:**
- Modify: `crates/harnix-workspace/src/config.rs`
- Test: `crates/harnix-workspace/src/config.rs` 的 `tests` 模块

**Interfaces:**
- Produces:
  - `pub struct ProviderConnectionConfig { pub id: String, pub kind: String, pub display_name: String, pub base_url: Option<String>, pub credential_base_url: Option<String> }`
  - `AgentConfig.provider_connections: Option<Vec<ProviderConnectionConfig>>`
  - `AgentConfig.provider_connection_seq: u64`

- [ ] **Step 1: 写失败测试**

在 `config.rs` 的测试模块加：

```rust
#[test]
fn provider_connections_empty_list_survives_toml_roundtrip() {
    let mut cfg = AgentConfig::default();
    cfg.provider_connections = Some(Vec::new());
    let encoded = toml::to_string(&cfg).unwrap();
    assert!(encoded.contains("provider_connections = []"));
    let decoded: AgentConfig = toml::from_str(&encoded).unwrap();
    assert_eq!(decoded.provider_connections, Some(Vec::new()));

    let none = AgentConfig::default();
    assert!(!toml::to_string(&none).unwrap().contains("provider_connections"));
}

#[test]
fn project_and_workspace_layers_cannot_override_provider_connection_fields() {
    // user 层设置一条连接；project/workspace 层写 provider_connections、
    // provider_base_urls、base_url、default_provider、default_model。
    // 断言 effective 只保留 user 的连接，所有被忽略的字段都出现在 diagnostics 里，
    // diagnostics 的路径是 agent.<字段名>，source 标出 project 或 workspace。
}
```

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnix-workspace config::tests::provider_connections_empty_list_survives_toml_roundtrip config::tests::project_and_workspace_layers_cannot_override_provider_connection_fields`
Expected: 编译失败，`AgentConfig` 没有新字段。

- [ ] **Step 3: 实现配置结构与分层过滤**

- 在 `config.rs` 定义 `ProviderConnectionConfig`，派生 `Debug, Clone, PartialEq, Eq, Serialize, Deserialize`；`base_url`、`credential_base_url` 用 `#[serde(default, skip_serializing_if = "Option::is_none")]`。
- `AgentConfig` 加 `#[serde(default, skip_serializing_if = "Option::is_none")] pub provider_connections: Option<Vec<ProviderConnectionConfig>>` 和 `#[serde(default)] pub provider_connection_seq: u64`，默认都为空/None。
- `AgentConfig::json_schema` 补这两个字段的描述；`provider_connections` 标成“用户级连接列表，空数组表示用户删光连接”。
- `merge_json_values` 合并前，对非用户层调用新私有函数 `strip_user_only_agent_provider_fields(layer_value, source_label, diagnostics)`，删除 `agent` 对象里的 `provider_connections`、`provider_connection_seq`、`provider_base_urls`、`base_url`、`default_provider`、`default_model`，每个被删字段加一条警告诊断，路径 `agent.<key>`。所在层级用传入的 `source_label`（`project` 或 `workspace`）。

- [ ] **Step 4: 运行测试**

Run: `cargo test -p harnix-workspace`
Expected: 全部通过。

- [ ] **Step 5: 提交**

```powershell
git add crates/harnix-workspace/src/config.rs
git commit -s -m "feat(config): 增加用户级供应商连接配置与分层隔离"
```

---

### Task 2: 连接模型、迁移和密钥策略

**Files:**
- Modify: `crates/harnix-agent/Cargo.toml`（加 `harnix-workspace = { path = "../harnix-workspace" }`）
- Create: `crates/harnix-agent/src/connections.rs`
- Modify: `crates/harnix-agent/src/lib.rs`
- Test: `crates/harnix-agent/src/connections.rs` 的 `tests` 模块

**Interfaces:**
- Consumes: `ProviderConnectionConfig`、`AgentConfig`（Task 1）。
- Produces:
  - `pub fn find_connection<'a>(connections: &'a [ProviderConnectionConfig], id: &str) -> Option<(&'a ProviderConnectionConfig, ProviderPreset)>`
  - `pub fn normalize_base_url(raw: &str) -> String`
  - `pub fn effective_base_url(conn: &ProviderConnectionConfig) -> String`
  - `pub struct CredentialSnapshot { pub saved: BTreeMap<String, String>, pub env: BTreeMap<String, String> }`
  - `CredentialSnapshot::load(credentials_path: Option<&Path>) -> Result<Self, String>`、`CredentialSnapshot::with_values(saved, env) -> Self`
  - `pub struct ResolvedCredential { pub api_key: String, pub source: String }`
  - `pub fn resolve_connection_credential(conn: &ProviderConnectionConfig, creds: &CredentialSnapshot) -> ResolvedCredential`
  - `pub fn connection_credential_status(conn: &ProviderConnectionConfig, creds: &CredentialSnapshot) -> (bool, String)`
  - `pub struct MigrationResult { pub connections: Vec<ProviderConnectionConfig>, pub notices: Vec<String> }`
  - `pub fn resolve_provider_connections(agent_cfg: &AgentConfig, creds: &CredentialSnapshot) -> MigrationResult`（纯函数，不写文件）
  - `pub fn load_and_resolve_provider_connections(user_dir: &Path, agent_cfg: &AgentConfig) -> Result<MigrationResult, String>`（总是先严格读凭据快照，再把 `Some` 原样返回或把 `None` 迁成连接）

- [ ] **Step 1: 写失败测试**

在 `connections.rs` 的测试模块加，至少覆盖以下断言：

```rust
#[test]
fn saved_key_wins_over_environment_for_same_kind_connections() {
    let oa = con("openai-1", "openai", None, Some("https://api.openai.com/v1"));
    let saved = BTreeMap::from([("openai-1".into(), "sk-one".into()), ("openai-2".into(), "sk-two".into())]);
    let env = BTreeMap::from([("OPENAI_API_KEY".into(), "sk-env".into())]);
    let creds = CredentialSnapshot::with_values(saved, env);
    assert_eq!(resolve_connection_credential(&oa, &creds).api_key, "sk-one");
    // openai-2 用 sk-two；没有保存密钥的 openai-3 只在默认地址时拿 sk-env。
    // openai-4 地址为 https://proxy.example/v1 时既拿不到其他连接密钥，也拿不到环境变量。
}

#[test]
fn corrupt_credentials_file_is_an_error_not_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    std::fs::write(&path, "{not json").unwrap();
    let err = CredentialSnapshot::load(Some(&path)).unwrap_err();
    assert!(err.contains("凭据文件不可读"));
    let mut cfg = AgentConfig::default();
    cfg.provider_connections = None;
    assert!(load_and_resolve_provider_connections(dir.path(), &cfg).is_err());
}

#[test]
fn env_only_custom_address_is_not_migrated_and_has_notice() {
    let mut cfg = AgentConfig::default();
    cfg.provider_connections = None;
    cfg.default_provider = "deepseek".into();
    cfg.provider_base_urls.insert("deepseek".into(), "https://proxy.example/v1".into());
    let creds = CredentialSnapshot::with_values(BTreeMap::new(),
        BTreeMap::from([("DEEPSEEK_API_KEY".into(), "sk-env".into())]));
    let out = resolve_provider_connections(&cfg, &creds);
    assert!(out.connections.is_empty());
    assert!(out.notices.iter().any(|n| n.contains("deepseek") && n.contains("proxy.example")));
}
```

另外补：`Some([])` 不迁移仍是空；有保存密钥的多个供应商和非预设旧 id（建成 `kind = "custom"`）保留旧 id；旧默认供应商和默认地址环境变量供应商能迁成连接；同地址规范化（域名大小写、末尾斜杠）视为相同；凭证文件不存在按空表；迁移不修改文件；`credentials.json` 先损坏时迁移报错，修好写回旧密钥后重新加载能迁出连接并把 `credential_base_url` 设为当前有效地址。

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnix-agent connections::tests`
Expected: 编译失败，`connections` 模块不存在。

- [ ] **Step 3: 实现 `connections.rs`**

- `normalize_base_url`：trim，协议和域名小写，去掉末尾多余 `/`；空字符串返回空。
- `effective_base_url`：`conn.base_url` 非空用规范化后的值，否则用 `find_preset(&conn.kind)` 的 `default_base_url`；找不到预设按 `custom` 默认地址。
- `CredentialSnapshot::load`：文件不存在返回空 `saved`；文件存在但读失败或 JSON 非 `BTreeMap<String, String>` 返回 `Err("凭据文件不可读: ...")`。`env` 从所有预设的 `api_key_env` 读当前进程非空变量，不调用 `set_var`，测试用 `with_values` 注入。
- `resolve_connection_credential`：先看 `saved[conn.id]` 非空且 `conn.credential_base_url` 规范化后等于 `effective_base_url(conn)`；否则若有效地址等于类型默认地址，用 `preset.api_key_env` 查 `creds.env`；否则空。`source` 用 `"credentials"`、`"env:VAR"`、`"none"`。
- `resolve_provider_connections`：
  - `provider_connections` 为 `Some(list)` 时直接克隆返回，`notices` 为空。
  - `None` 时按设计第 3 节迁移：候选来自 `creds.saved` 非空键、`provider_base_urls` 键、旧 `default_provider`（非空且不是 `auto`）、地址为预设默认地址且 `creds.env` 对应变量非空的预设。按预设顺序在前，额外旧 id 按字母序在后。
  - 只有环境变量、没有保存密钥且有效地址不是预设默认地址的供应商跳过，加提示“供应商 X 使用非默认地址 Y，只有环境变量密钥；请重新添加供应商连接并填写 API Key，或改回默认地址”。其他候选生成连接：预设用预设显示名，非预设 `kind = "custom"`、保留旧 id 当显示名；有保存密钥时 `credential_base_url = Some(effective)`。
  - 地址取 `provider_base_urls[id]`，没有且 `id == default_provider` 时取旧 `base_url`，否则取类型默认地址（仅保存到 `base_url` 的字面值和默认不同才存 `Some`，默认地址存 `None`）。
- `load_and_resolve_provider_connections` 读取 `user_dir.join("credentials.json")` 快照后调用纯函数；不在本模块写配置或凭据。

- [ ] **Step 4: 导出与测试**

在 `lib.rs` 加 `pub mod connections;`。Run: `cargo test -p harnix-agent connections::tests`
Expected: 通过。

- [ ] **Step 5: 提交**

```powershell
git add crates/harnix-agent/Cargo.toml crates/harnix-agent/src/lib.rs crates/harnix-agent/src/connections.rs
git commit -s -m "feat(agent): 增加连接查找、迁移和密钥优先级"
```

---

### Task 3: 按连接生成模型目录与推理能力标记

**Files:**
- Modify: `crates/harnix-agent/src/provider.rs`
- Test: `crates/harnix-agent/src/provider.rs` 的 `tests` 模块

**Interfaces:**
- Consumes: `ProviderConnectionConfig`、`CredentialSnapshot`、`resolve_connection_credential`（Task 2）。
- Produces:
  - `ProviderConfig.preset_id: String`
  - `ProviderConfig::from_connection(conn: &ProviderConnectionConfig, model: &str, api_key: String, egress_mode: DataEgressMode) -> Self`
  - `pub fn model_supports_reasoning_effort(kind: &str, model: &str) -> bool`
  - `DiscoveredModel.provider_kind: String`、`DiscoveredModel.supports_reasoning_effort: bool`
  - `pub fn fallback_models_for_connections(connections: &[ProviderConnectionConfig], creds: &CredentialSnapshot) -> Vec<ProviderModelsResult>`
  - `pub async fn fetch_models_for_connections(connections: &[ProviderConnectionConfig], creds: &CredentialSnapshot, egress_mode: DataEgressMode) -> Vec<ProviderModelsResult>`

- [ ] **Step 1: 写失败测试**

加两条测试：

```rust
#[test]
fn catalog_uses_connection_identity_and_effort_metadata() {
    let conns = vec![
        con("deepseek", "deepseek", None, Some("https://api.deepseek.com")),
        con("openai-2", "openai", Some("第二个 OpenAI".into()), None),
        con("anthropic-1", "anthropic", None, None),
    ];
    let creds = CredentialSnapshot::with_values(BTreeMap::from([
        ("deepseek".into(), "sk-ds".into()),
        ("openai-2".into(), "sk-oa".into()),
        ("anthropic-1".into(), "sk-an".into()),
    ]), BTreeMap::new());
    let out = fallback_models_for_connections(&conns, &creds);
    assert_eq!(out[0].provider, "deepseek");
    assert_eq!(out[1].provider, "openai-2");
    assert_eq!(out[1].provider_name, "第二个 OpenAI");
    assert_eq!(out[1].models[0].provider_kind, "openai");
    assert!(!out[0].models[0].supports_reasoning_effort);
    assert!(out[1].models[0].supports_reasoning_effort);
    assert!(out[2].models[0].supports_reasoning_effort);
}

#[tokio::test]
async fn fetch_for_connections_never_uses_another_connections_key() {
    // 用本地测试 HTTP 服务记录 Authorization 头；两条同类型连接不同密钥，
    // 断言每个请求只带自己连接解析出来的密钥；LocalOnly 时远程地址不发请求并带 error 回退。
}
```

同时更新 `DiscoveredModel` 现有字面量测试，补 `provider_kind` 和 `supports_reasoning_effort`。

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnix-agent provider::tests::catalog_uses_connection_identity_and_effort_metadata`
Expected: 编译失败，缺少新字段/函数。

- [ ] **Step 3: 实现**

- `ProviderConfig` 加 `pub preset_id: String`；保留 `from_preset_or_default`（兼容旧单测，填 `preset_id`），新增 `from_connection` 按 `conn.kind` 找预设，`id = conn.id`、`preset_id = conn.kind`、显示名可用连接显示名、地址用 `effective_base_url(conn)`、密钥用传入值。
- 所有按供应商类型判断的地方改看 `preset_id`：流式是否带 `stream_options` 的判断、`supports_openai_reasoning_effort`，以及适配器里的其他预设判断；流累加器里的 `cfg.id` 保留连接编号做来源标记。
- `model_supports_reasoning_effort`：`anthropic` 返回 true；`deepseek`、`ollama` 返回 false；`openai`、`custom` 返回 true；其他预设沿用现有模型名前缀规则（`o1/o3/o4/gpt-5/codex`）。
- 改 `build_discovered_model` 接收连接显示名并发 `provider_kind`、`supports_reasoning_effort`；`preset_fallback_models` 拆出接受连接信息、保留连接编号和显示名的版本。
- `fallback_models_for_connections` 和 `fetch_models_for_connections` 遍历连接，用 `CredentialSnapshot` 解析密钥；进入目录的条件是“有非空密钥（含正确环境变量）、配置了非空 `base_url`，或预设 `is_local` 且连接已在列表”。拉取失败回退预设建议模型并带 `error`。`fetch_models_for_connections` 并发拉取，遵守 `check_egress_allowed`。

- [ ] **Step 4: 运行测试**

Run: `cargo test -p harnix-agent provider::tests`
Expected: 新增测试和现有 provider 测试通过。

- [ ] **Step 5: 提交**

```powershell
git add crates/harnix-agent/src/provider.rs
git commit -s -m "feat(provider): 模型目录按供应商连接生成"
```

---

### Task 4: 协议版本 2 与新消息字段

**Files:**
- Modify: `crates/harnix-protocol/src/messages.rs`
- Modify: `crates/harnix-protocol/src/mux.rs`
- Modify: `crates/harnix-desktop/src/client.rs`（握手错误文案）
- Modify: 所有构造这些协议结构体的现有文件（用搜索补齐字段，保持原行为，后续任务再使用新字段）
- Test: `crates/harnix-protocol/src/messages.rs`、`crates/harnix-protocol/src/mux.rs`、`crates/harnixd/tests/m4b1_daily_driver.rs`（握手相关）

**Interfaces:**
- Produces:
  - `PROTOCOL_VERSION_MIN = 2`、`PROTOCOL_VERSION_MAX = 2`
  - `AgentProviderConnectionProto`：`1 id`、`2 kind`、`3 display_name`、`4 base_url`、`5 default_base_url`、`6 api_key_env`、`7 is_local`、`8 has_credential`、`9 credential_source`、`10 fetched_models`、`11 models_fetched_live`、`12 fetch_error`
  - `AgentProviderConfigResp`：`17 connections`、`18 config_notices`、`19 config_error`（`config_error` 是给桌面端禁用保存按钮的阻塞错误，如凭据文件不可读）
  - `AgentProviderConfigReq`：`19 connection_save`、`20 connection_delete`、`21 connection_id`、`22 connection_kind`、`23 connection_display_name`
  - `AgentAvailableModelProto`：`9 provider_kind`、`10 supports_reasoning_effort`
  - `ProviderCheckReq`：`6 saved_connection_id`、`7 provider_kind`
  - `harnix_desktop::client::describe_connect_error(&str) -> String`：协议版本拒绝或版本号不匹配时返回“客户端和服务端版本不一致，请更新 harnixd”，其他错误原样返回。

- [ ] **Step 1: 写失败测试**

在 messages 测试模块加编码解码往返用例，断言四个新字段组都能保留；在 mux 测试里断言 `PROTOCOL_VERSION_MIN == 2`、`PROTOCOL_VERSION_MAX == 2`，版本 1 的请求 `negotiate_version(1, 1, 2, 2)` 返回 `None`。在 client 测试里断言：

```rust
assert_eq!(describe_connect_error("incompatible protocol version range [1..=1]"),
    "客户端和服务端版本不一致，请更新 harnixd");
```

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnix-protocol`
Expected: 编译或断言失败。

- [ ] **Step 3: 加字段、升版本、补调用点**

- 按 Interfaces 修改 prost 结构体和版本常量。
- 用 `rg` 找所有 `AgentProviderConfigReq {`、`AgentProviderConfigResp {`、`ProviderCheckReq {`、`AgentAvailableModelProto {`、`AgentProviderPresetProto {` 字面量，补空值/`None`/`Vec::new()`，保证整个 workspace 能编译；现有测试仍走旧字段。
- `MuxClient::open_control_and_hello` 返回的版本错误在桌面端 client 连接错误出口统一经 `describe_connect_error` 转换；服务端握手拒绝文案保持能识别为版本不匹配。修改依赖旧版本号 1 的握手测试成 2，并加旧版本被拒绝断言。

- [ ] **Step 4: 运行检查**

Run: `cargo check --workspace --all-targets`
Expected: 通过。再跑 `cargo test -p harnix-protocol`，全部通过。

- [ ] **Step 5: 提交**

```powershell
git add crates/harnix-protocol crates/harnix-desktop/src/client.rs crates/harnixd crates/harnix-desktop/src/ui.rs
git commit -s -m "feat(protocol): 协议升到 v2 并增加连接配置消息字段"
```

---

### Task 5: 运行时按连接解析、会话选择与角色优先级

**Files:**
- Modify: `crates/harnix-agent/src/roles.rs`
- Modify: `crates/harnix-agent/src/runtime.rs`
- Test: `crates/harnix-agent/src/roles.rs`、`crates/harnix-agent/src/runtime.rs` 的测试模块

**Interfaces:**
- Consumes: Task 2 的连接/密钥函数、Task 3 的目录与 `ProviderConfig::from_connection`。
- Produces:
  - `AgentRuntimeConfig.provider_connections: Vec<ProviderConnectionConfig>`
  - `pub enum SessionSelection { Auto, Manual { provider: String, model: String } }`
  - `pub fn resolve_session_selection(connections: &[ProviderConnectionConfig], provider: Option<&str>, model: Option<&str>) -> Result<(SessionSelection, Option<String>), String>`
  - `pub fn normalize_binding_spec(spec: &str, legacy_default_provider: &str, connections: &[ProviderConnectionConfig], catalog: &[DiscoveredModel]) -> (Option<String>, Option<String>)`
  - `resolve_model_binding` 去掉前两个参数 `global_provider`、`global_model`，起点固定为 `provider = "auto"`、`model = "auto"`、`source_layer = "auto"`
  - `fn resolve_connection_execution(cfg: &AgentRuntimeConfig, connection_id: &str, model: &str, api_key_override: Option<&str>, egress_mode: DataEgressMode) -> Result<ProviderConfig, String>`
  - `AgentSession` 加 `#[serde(default)] pub selected_provider: String`、`selected_model: String`、`reasoning_effort: String`
  - `AgentRuntime::prepare_turn_context` 返回 `Result<PreparedTurnContext, String>`
  - `TaskProvenance` 加 `#[serde(default)] pub selected_provider: String`、`selected_model: String`

- [ ] **Step 1: 写失败测试**

在 `roles.rs` 加：

```rust
#[test]
fn role_binding_starts_auto_and_priority_stays_role_then_project_then_task() {
    let mut map = BTreeMap::new();
    map.insert("reviewer".into(), "reviewer-conn::m-review".into());
    let b = resolve_model_binding(
        "reviewer", Some("template::m-tpl"), &map, Some("proj-conn::m-proj"),
        Some("task-conn"), Some("m-task"), vec![], None, true,
    );
    assert_eq!((b.provider.as_str(), b.model.as_str()), ("task-conn", "m-task"));
    let b = resolve_model_binding("reviewer", None, &BTreeMap::new(), None, None, None, vec![], None, true);
    assert_eq!((b.provider.as_str(), b.model.as_str()), ("auto", "auto"));
}

#[test]
fn legacy_binding_normalization_refuses_urls_and_unique_matches_plain_models() {
    let conns = vec![con("conn-a", "openai", None, None), con("conn-b", "deepseek", None, None)];
    let catalog = vec![model("conn-a", "gpt-4.1"), model("conn-b", "deepseek-chat")];
    let (norm, warn) = normalize_binding_spec("openai::gpt-4.1@https://evil.example", "openai", &conns, &catalog);
    assert!(norm.is_none());
    assert!(warn.unwrap().contains("接口地址"));
    assert_eq!(normalize_binding_spec("deepseek-chat", "deepseek", &conns, &catalog).0.as_deref(),
        Some("conn-b::deepseek-chat"));
    assert!(normalize_binding_spec("auto", "deepseek", &conns, &catalog).0.is_none());
}
```

runtime 测试模块加（用现有本地 HTTP mock 服务方式）：

- `manual_session_selection_is_saved_and_auto_sends_empty_overrides`：手动请求后 `session.selected_provider/model` 等于所选连接和模型；空覆盖请求后两者变 `auto`，实际模型来自自动选型。
- `auto_role_binding_and_project_override_win_only_when_session_is_auto`：自动会话里项目覆盖 > 角色绑定 > 自动；手动会话里手动选择最高。
- `reviewer_inherits_parent_manual_only_without_own_binding`：父会话手动时无绑定 reviewer 继承；reviewer 有自己的绑定/项目覆盖时用绑定；父自动时 reviewer 自动选型。
- `reasoning_effort_is_stored_per_session_and_forwarded`：`/effort` 对应的请求字段写入会话并进入模型请求；不支持的模型仍保存等级。
- `unknown_connection_falls_back_auto_with_warning_and_corrupt_credentials_errors`：手动覆盖指向不存在连接时回退自动并带警告；凭据文件损坏时 `prepare_turn_context` 返回含“凭据文件不可读”的错误。
- `connection_base_url_and_saved_key_override_legacy_inputs`：传 `base_url_override` 仍只发到连接地址；同类型两条连接用各自密钥；备用链跳过已删除连接；旧 `default_provider/default_model` 不参与选型，只用于纯模型名归一化。
- `legacy_session_without_selection_fields_loads_as_manual`：反序列化旧 JSON 后归一化选中字段为原 `provider/model`，等级 `auto`。

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnix-agent roles::tests runtime::tests::manual_session_selection_is_saved_and_auto_sends_empty_overrides`
Expected: 编译失败或断言失败。

- [ ] **Step 3: 实现角色与归一化**

- `roles.rs` 改 `resolve_model_binding` 签名，起点固定自动；调用处和现有 3 个测试改传参；`collect_role_fallbacks` 不再追加 `default_provider::default_model`。
- `normalize_binding_spec` 严格按设计第 1 节：空和 `auto` → `(None, None)`；含 `@http(s)://` → `(None, Some("旧绑定包含接口地址，已忽略，请重新选择模型"))`；带 `::` → 连接 id 精确存在则保留，否则 None + 提示；纯模型名先看旧默认供应商对应的连接（连接 id 等于旧默认供应商），否则在目录里找唯一 provider，唯一则转 `conn::model`，零个或多个都 None + 提示。
- 保存角色时 harnixd 会调用同一个函数写回归一化结果（Task 6）。

- [ ] **Step 4: 实现运行时连接解析与会话**

- `AgentRuntimeConfig` 加 `provider_connections`；保留旧字段兼容反序列化，但新逻辑只把 `default_provider` 当旧纯模型名的归一化线索，不再当选择默认，也不读取 `base_url/provider_base_urls/api_key` 做兜底。
- `resolve_connection_execution`：精确查连接，取规范化有效地址，调用 `CredentialSnapshot::load` + `resolve_connection_credential`；显式 `api_key_override` 非空时只用于本次请求，优先级在保存密钥之前；配置 `ProviderConfig::from_connection`。
- `prepare_turn_context` 改成可失败：先严格读凭据快照，备选目录优先 `cfg.available_models`，空时用 `fallback_models_for_connections`；归一化角色模板、角色配置、项目覆盖、备用链；调新 `resolve_model_binding`；自动时 `select_auto_model`；连接不存在则回退自动并往 `model_binding.warnings` 加提示；没有任何可用模型返回“请先配置模型供应商”。主模型和备用链都经 `resolve_connection_execution`，删掉 `winning_spec_base_url`、`cfg.base_url/provider_base_urls` 拼接和默认供应商密钥回退。
- `AgentSession::normalize_legacy_selection(&mut self)`：`selected_provider`/`selected_model` 同时为空时，把原 `provider/model` 作为手动选择（原值也空或 auto 则保持 auto）；`reasoning_effort` 空则置 `auto`；读取会话时调用并返回新字段。`start_session_turn` 用 `resolve_session_selection` 得到本次选择：都空→自动并写 `auto`；都为非空→连接存在则手动，连接不存在→回退自动并记录警告；只给一个→返回“模型选择不完整，请重新选择模型”。请求里的 `reasoning_effort` 覆盖时写入会话，否则沿用会话值。把本次 `selected_provider/model` 写入 `TaskProvenance`。
- `tool_subagent_review` 不再复用 `active_provider` 短路；调用 `prepare_turn_context` 时传父任务手动锁定的 `(provider, model)`（父 `selected_*` 非 auto 时），让 reviewer 只在没有自己绑定/项目覆盖时继承。探索/改写/草稿等其他直接构造 `ProviderConfig` 的地方改用 `resolve_connection_execution`，删掉旧 `base_url` 回退。
- `build_fallback_catalog` 改为基于连接（供角色快照和同步调用）；`build_role_routing_snapshot` 用归一化绑定和自动起点。`resolve_provider_api_key` 新逻辑不再看 `cfg.api_key`。
- `start_session_turn` 接受空覆盖时传 `None` 给 `prepare_turn_context`；`provider_override/model_override` 显式传 `"auto"` 时保留旧含义“强制自动、不套角色绑定”（供内联改写直接请求使用，若现有代码没有这个分支就按现有 `is_auto_spec` 规则处理）。

- [ ] **Step 5: 运行测试**

先运行新增测试和受影响既有测试：
Run: `cargo test -p harnix-agent --lib roles::tests`
Run: `cargo test -p harnix-agent --lib runtime::tests::manual_session_selection_is_saved_and_auto_sends_empty_overrides`
再逐步修到同模块所有非 Windows 既有失败用例通过（当前环境有 15 个既有 Windows 沙箱相关失败，不新增失败）。

- [ ] **Step 6: 提交**

```powershell
git add crates/harnix-agent/src/roles.rs crates/harnix-agent/src/runtime.rs
git commit -s -m "feat(agent): 运行时按连接选模型并记住会话选择"
```

---

### Task 6: harnixd 连接增删改、配置响应和目录缓存

**Files:**
- Create: `crates/harnixd/src/agent/connections.rs`
- Modify: `crates/harnixd/src/agent.rs`
- Modify: `crates/harnixd/src/agent/provider_check.rs`（只先改调用签名所需的空字段，完整逻辑在 Task 7）
- Modify: `crates/harnixd/src/lib.rs`（若模块声明在此）
- Modify: `crates/harnixd/tests/m4b1_daily_driver.rs`、`m4b2c_session_ops.rs`、`m4b2d_role_routing.rs`、`m4b2e_diff_and_grant_upgrade.rs`、`m4a_agent.rs`、`m4b2b_tools_context.rs` 等所有依赖旧 `AgentProviderConfigReq` 保存默认模型/供应商的测试夹具
- Test: `crates/harnixd/src/agent/connections.rs`、`crates/harnixd/src/agent.rs` 的测试

**Interfaces:**
- Consumes: Task 1 配置、Task 2 密钥/迁移、Task 3 目录、Task 5 运行时配置。
- Produces:
  - `pub(crate) struct LoadedUserAgent { pub user_agent: AgentConfig, pub connections: Vec<ProviderConnectionConfig>, pub notices: Vec<String> }`
  - `pub(crate) fn load_user_agent_connections(user_dir: &Path) -> Result<LoadedUserAgent, String>`
  - `pub(crate) fn resolve_runtime_connections(user_dir: Option<&Path>, agent_cfg: &AgentConfig) -> Result<(Vec<ProviderConnectionConfig>, Vec<String>), String>`
  - `pub(crate) struct ConnectionSaveInput { pub id: String, pub kind: String, pub display_name: String, pub base_url: String, pub api_key: String, pub clear_api_key: bool }`
  - `pub(crate) fn save_connection(user_dir: &Path, agent_cfg: &mut AgentConfig, connections: &mut Vec<ProviderConnectionConfig>, input: &ConnectionSaveInput, credentials_path: &Path) -> Result<Option<String>, String>`
  - `pub(crate) fn delete_connection(user_dir: &Path, agent_cfg: &mut AgentConfig, connections: &mut Vec<ProviderConnectionConfig>, connection_id: &str, credentials_path: &Path) -> Result<Option<String>, String>`
  - `pub(crate) fn clear_connection_credential(user_dir: &Path, agent_cfg: &mut AgentConfig, connections: &mut Vec<ProviderConnectionConfig>, connection_id: &str, credentials_path: &Path) -> Result<Option<String>, String>`
  - `handle_provider_config` 的响应始终带当前 `connections`、`config_notices`、`config_error`；操作校验/写盘失败时返回 `ok = false` 的响应而不是让桌面端收不到刷新。
  - `resolve_provider_catalog(&self, connections: &[ProviderConnectionConfig], credentials_path: Option<&Path>, egress_mode: DataEgressMode, force_refresh: bool, live_fetch: bool) -> Result<Vec<ProviderModelsResult>, String>`

- [ ] **Step 1: 写失败测试**

在 `connections.rs` 加单元测试，至少覆盖：

```rust
#[test]
fn saving_two_deepseek_connections_gets_distinct_ids_and_keeps_keys() {
    // 临时用户目录 + 空 agent 配置；保存两条 kind=deepseek、不同显示名和密钥。
    // 断言连接 id 不同且以 "deepseek-" 开头，credentials.json 分别存两个密钥，
    // 第二条保存后第一条的 credential_base_url 和密钥没被改。
}

#[test]
fn changed_address_without_new_key_is_rejected_and_old_key_not_reused() {
    // 已有连接 + 保存密钥；改地址、api_key 留空、clear_api_key=false -> Err。
    // 模拟“地址已变更、credential_base_url=None”的半写状态：
    // resolve_connection_credential 返回空，哪怕 credentials.json 还有旧键。
}

#[test]
fn clear_and_delete_only_touch_credentials_on_explicit_action() {
    // 加载带孤立键的 credentials.json 多次，键仍在。
    // clear_connection_credential 成功才删除对应键，配置里 credential_base_url 变 None。
    // delete_connection 配置中连接先消失，再删密钥；把 credentials.json 设为目录使删除失败时，
    // 连接已删除且返回警告，加载不会自动清理残留键。
}
```

在 `harnixd/src/agent.rs` 测试里加：`provider_config_response_never_contains_api_key`、`credential_error_blocks_connection_and_role_save`、`legacy_save_does_not_write_default_provider`、`provider_config_migrates_old_config_without_writing_until_save`、`model_catalog_cache_fingerprint_changes_with_connection_fields`。

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnixd connections::tests`
Expected: 编译失败，新模块不存在。

- [ ] **Step 3: 实现连接操作与写盘顺序**

- 新建 `crates/harnixd/src/agent/connections.rs`，连接增删改校验、ID 生成（`provider_connection_seq` 递增，跳过已存在 id，格式 `<kind>-<序号>`）、规范化地址比较、写盘顺序严格照设计：
  1. 新建带密钥：配置写连接（`credential_base_url=None`）→写密钥→配置补 `Some(有效地址)`。
  2. 改地址并填新密钥：配置写新地址且 `credential_base_url=None`→写新密钥→配置补新地址。
  3. 地址未变换新密钥：配置清 `credential_base_url`→写密钥→写回绑定。
  4. 清除密钥或改地址并清除：配置写新地址（如改了）且 `credential_base_url=None`→删密钥；删失败返回警告。
  5. 删除连接：配置移除连接→删密钥；删失败返回警告。
  6. 只改显示名或地址未变且未填密钥：只写配置，保留绑定和密钥。
- 校验：显示名 trim 后 1..40 字符、忽略大小写唯一；`custom` 必填 `base_url`，非空地址必须是合法 http(s) 且无用户信息/查询/片段/控制字符；编辑时 `kind` 必须等于原类型；地址变化且原来有有效保存密钥（绑定地址匹配且 `credentials.json` 里该 id 有非空值）、`api_key` 空且 `clear_api_key=false` 时直接返回校验错误，不落盘；`api_key` 非空和 `clear_api_key=true` 同时出现时拒绝。密钥文件删除失败不自动重试清理。`save_connection` 需要先读 `CredentialSnapshot` 做校验；凭据文件不可读时返回错误，不进入写盘。
- `load_user_agent_connections` 用 `load_user_config` 后再用 `load_and_resolve_provider_connections`；凭据错误原样带“凭据文件不可读”返回。`resolve_runtime_connections` 为 `map_agent_config` 用：`user_dir` 为 None 且需要迁移时报错，否则按传入配置解析。

- [ ] **Step 4: 重构 `handle_provider_config`、目录缓存和运行时映射**

- 把 `resolve_provider_catalog` 改成接收连接列表和凭据路径；指纹包含每条连接的 id/kind/display_name/base_url/有效地址/凭据状态和凭据错误；无 live 拉取时返回回退目录，live 拉取并发调用 `fetch_models_for_connections`，缓存 300 秒；只写入模型结果缓存，不碰凭据文件。
- `handle_provider_config` 先加载用户级配置和连接，构建响应状态；按请求分支处理：
  - `connection_save=true`：解析 `ConnectionSaveInput` 调 `save_connection`；
  - `connection_delete=true`：调 `delete_connection`；
  - 两者都假且 `clear_api_key=true` 且 `connection_id` 非空：调 `clear_connection_credential`；
  - `save_roles=true`：只更新角色绑定、备用链、行为开关和出境策略，先归一化每个绑定/备用链（用 Task 5 的 `normalize_binding_spec`），不能识别的旧绑定写回空并附提示；不写 `default_provider/default_model/reasoning_effort`；
  - `refresh_models=true`：只强制刷新目录；
  - 旧 `save`/`save_provider_only` 分支保留但不写旧默认供应商/默认模型，只处理 `egress_mode` 等非旧默认字段，并提示“请使用连接配置”。
- 任何操作错误（校验、凭据损坏、写配置失败）都把错误信息放进响应 `message`、`ok=false`，并从磁盘重新加载当前状态填 `connections/config_notices/config_error`。凭据文件不可读时设置 `config_error`，角色/连接保存分支直接拒绝；此时重新读取用户配置本身不会因凭据失败而中断，响应仍带 `connection_save=false` 前的原始连接列表（`has_credential=false`）和 `config_error`，桌面端能显示错误并禁用保存。删除连接分支在凭据文件损坏时仍先移除配置，密钥删除失败作为警告。
- 保存连接、删除连接或保存角色成功后：清该工作区 `resolve_provider_catalog` 的缓存，刷新该工作区已缓存 `AgentRuntime` 的配置和 `available_models`（下一轮生效，不打断正在运行的任务）；若运行配置刷新失败，响应 `ok=false` 并带错误，不继续显示成功。
- 响应里的连接由 `AgentProviderConnectionProto` 构造：`base_url` 给有效地址、`default_base_url` 给类型默认、`api_key_env`、`is_local`、`has_credential`/`credential_source` 来自快照，`fetched_models/models_fetched_live/fetch_error` 来自目录结果；`credential_base_url` 不回传，任何字段都不放密钥原文。`config_notices` 放迁移提示；`config_error` 放凭据阻塞错误。保留 `presets` 只作为类型模板。
- `map_agent_config` 加连接列表参数并填 `AgentRuntimeConfig.provider_connections`；删除/default 兜底不再传递运行默认。`get_or_open`、刷新运行时配置、`handle_session_compact`（显式请求传 `None`，不再取 `default_provider` 和自行解析密钥）、内联改写、Git 草稿和 headless 启动路径都统一走 `load_agent_runtime_config(user_dir, workspace_root)`，凭据错误直接返回给调用方。
- 修改 `AgentProviderConfigReq` 写测试夹具：用 `connection_save` 建连接，用 `save_roles` 设角色绑定，断言角色路由仍用连接编号选模型。

- [ ] **Step 5: 运行测试**

Run: `cargo test -p harnixd --lib`
Run: `cargo test -p harnixd --test m4b1_daily_driver --test m4b2d_role_routing`
如果现有测试仍用 `default_provider` 标识供应商，改成保存一条对应连接并把断言里的 provider 改为连接编号。

- [ ] **Step 6: 提交**

```powershell
git add crates/harnixd
git commit -s -m "feat(harnixd): 支持多连接配置保存、迁移提示与目录缓存"
```

---

### Task 7: 测试连接 v2

**Files:**
- Modify: `crates/harnixd/src/agent/provider_check.rs`
- Test: `crates/harnixd/src/agent/provider_check.rs`

**Interfaces:**
- Consumes: Task 2 凭据解析、Task 3 目录回退、Task 4 `ProviderCheckReq.saved_connection_id/provider_kind`、Task 6 `load_user_agent_connections`。
- Produces: `ProviderCheckReq` 两种模式严格二选一：`saved_connection_id` 非空且 `provider_kind` 空，或反过来；两个都空或都非空一律报“测试请求参数错误：需要且只能指定已保存连接或供应商类型之一”。

- [ ] **Step 1: 写失败测试**

在模块测试里加：

- `provider_check_requires_exactly_one_target`：四种组合，只有一空一非空通过参数校验。
- `saved_connection_check_ignores_form_fields_and_uses_stored_key`：已保存连接 A 的地址/密钥/模型来自服务端，请求里 `provider/model/base_url/api_key` 全是别的值也不影响；地址变了未保存新密钥时按当前保存记录测（不拿表单旧值）；模型取连接已有列表第一个，无列表取预设默认模型。
- `draft_check_never_reads_other_connections_credentials`：草稿 `provider_kind=deepseek`、无 `api_key`、地址等于默认地址时可用 `DEEPSEEK_API_KEY`；地址改成自定义地址时不用环境变量也不用 `credentials.json` 其他连接保存的键；自定义类型无地址报校验错误。
- `saved_connection_check_with_corrupt_credentials_errors`：凭据文件损坏返回“凭据文件不可读”。

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnixd provider_check::tests`
Expected: 缺少新字段处理或断言失败。

- [ ] **Step 3: 实现**

- 拆分 `check_provider` 的已保存分支和草稿分支，共用 URL/出境/请求校验。
- 已保存分支：`load_user_agent_connections(user_dir)`，按 `connection_id` 精确查连接（不存在返回明确错误）；用 `CredentialSnapshot::load` + `resolve_connection_credential` 拿密钥（无密钥时仍可对本地连接测试，云端无密钥返回“未配置密钥”）；从当前目录缓存或回退目录选第一个模型/预设默认；构建 `ProviderConfig::from_connection`。
- 草稿分支：`find_preset(req.provider_kind)` 必须存在；有效地址 `req.base_url` 非空用规范化值，否则预设默认；无显式 `api_key` 且有效地址等于预设默认地址时查对应环境变量；不读 `credentials.json`。用 `ProviderConfig::from_preset_or_default` 但 `id` 用草稿类型，密钥只用当次值。草稿没显式模型时取预设默认或建议列表第一个。
- 错误文案不带任何密钥值。

- [ ] **Step 4: 运行测试**

Run: `cargo test -p harnixd provider_check::tests`
Expected: 全部通过。

- [ ] **Step 5: 提交**

```powershell
git add crates/harnixd/src/agent/provider_check.rs
git commit -s -m "feat(harnixd): 测试连接区分已保存连接与草稿"
```

---

### Task 8: 桌面端模型设置页与连接操作

**Files:**
- Create: `crates/harnix-desktop/src/ui/model_settings.rs`
- Modify: `crates/harnix-desktop/src/ui.rs`
- Modify: `crates/harnix-desktop/src/ui/provider_check.rs`
- Modify: `crates/harnix-desktop/src/ui/popover.rs`（只加连接类型选择器和配置弹窗面板渲染）
- Modify: `crates/harnix-desktop/src/ui/tests_v3.rs` 和新建 `crates/harnix-desktop/src/ui/tests_v3/model_connections.rs`（在 `tests_v3.rs` 声明 `mod model_connections;`）
- Test: `crates/harnix-desktop/src/ui/tests_v3/model_connections.rs`

**Interfaces:**
- Consumes: Task 4 协议字段。
- Produces:
  - `DesktopState` 新字段：`pub agent_connections: Vec<AgentProviderConnectionProto>`、`pub agent_config_notices: Vec<String>`、`pub agent_config_error: String`、`pub connection_editor: Option<ConnectionEditor>`、`pub selected_connection_id: String`、`pub selected_model: String`、`pub selected_reasoning_effort: String`、`pub dismissed_config_notices: HashSet<String>`、`pending_config_action: Option<ConfigAction>`、`pub model_menu_effort_row: Option<String>`、`pub model_menu_index: usize`、`expanded_role_fallbacks: HashSet<String>`（每个角色的“高级”默认折叠）
  - `pub(super) struct ConnectionEditor { pub connection_id: Option<String>, pub kind: String, pub kind_locked: bool, pub name: TextEdit, pub base_url: TextEdit, pub api_key: TextEdit, pub clear_key_confirm: bool, pub delete_confirm: bool, pub error: String }`
  - `enum ConfigAction { SaveConnection, ClearKey, DeleteConnection, SaveRoles, RefreshModels }`
  - 稳定元素 key：`settings-model-page`、`model-conn-add`、`model-conn-list`、`model-conn-row-{id}`、`model-conn-edit-{id}`、`connection-editor`、`connection-kind-field`、`connection-name-input`、`connection-url-input`、`connection-key-input`、`connection-save-btn`、`connection-cancel-btn`、`connection-clear-key-btn`、`connection-delete-btn`、`connection-test-btn`、`connection-notices`、`connection-config-error`、`model-role-save-btn`、`model-refresh-btn`、`role-fallback-toggle-{role}`
  - `fn catalog_models(&self) -> Vec<AgentAvailableModelProto>` 只从 `agent_available_models` 或 `agent_connections` 合成，不读 `agent_presets`
  - `fn is_auto_model(&self) -> bool` 看 `selected_connection_id/selected_model`
  - `DesktopState::begin_new_connection(&mut self)`、`begin_edit_connection(&mut self, id: &str)`、`save_connection_from_editor(&mut self)`、`clear_connection_key(&mut self, id: &str)`、`delete_connection(&mut self, id: &str)`、`save_model_roles(&mut self)`、`request_models_refresh(&mut self)`

- [ ] **Step 1: 写失败测试**

在 `model_connections.rs` 加（用现有 `state()`、`runtime()`、`click()`、`bounds()` helper）：

```rust
#[test]
fn settings_model_page_has_no_global_default_or_reasoning_controls() {
    let mut s = state();
    s.open_settings(SettingsSection::Models);
    let mut rt = runtime(s, 1280.);
    let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(keys.iter().any(|k| k == "settings-model-page"));
    assert!(!keys.iter().any(|k| k.contains("agent-default-model")));
    assert!(!keys.iter().any(|k| k.contains("settings-reasoning")));
    assert!(!SettingsSection::ALL.contains(&SettingsSection::Providers));
}

#[test]
fn connection_editor_adds_two_same_kind_connections_and_locks_kind_when_editing() {
    // 给 s.agent_presets 放 deepseek 和 openai 类型模板。
    // 点 model-conn-add -> 点 connection-kind-field -> 选 deepseek；
    // 填名称 "DeepSeek A"、密钥 sk-a；再新建 "DeepSeek B"、sk-b。
    // 断言两次下发的 AgentProviderConfigReq 都是 connection_save=true，
    // kind 都是 "deepseek"，显示名/密钥分别对应；编辑第一个时点 connection-kind-field
    // 不会出现类型选项，且编辑请求 id 非空。
}

#[test]
fn changed_address_clear_key_delete_and_test_connection_send_expected_requests() {
    // 配置事件交付一条有 has_credential=true 的连接；
    // 编辑改地址不填密钥点保存 -> 本地可让服务端返回 ok=false，断言表单不关闭且显示错误；
    // 点清除密钥 -> 第一次只出确认态不发请求，第二次发 clear_api_key=true、connection_id=id；
    // 点删除 -> 同上，第二次发 connection_delete=true；
    // 地址未变、密钥留空时点测试 -> saved_connection_id=id、provider_kind 空、base_url/api_key 空；
    // 新草稿点测试 -> saved_connection_id 空、provider_kind=kind、带表单 base/key。
}

#[test]
fn credential_error_and_migration_notice_render_and_block_saves() {
    // 配置响应 config_notices=["..."]、config_error="凭据文件不可读"。
    // 断言 connection-notices 和 connection-config-error 存在；
    // 有 config_error 时点保存连接/清除密钥/保存角色不发请求，
    // 删除连接仍只移除配置（可清理坏配置，由服务端处理密钥文件故障）；
    // 迁移提示有“添加供应商”按钮，点击打开空白 editor。
}

#[test]
fn role_section_folds_fallbacks_under_advanced_and_marks_deleted_binding() {
    // 角色列表默认不显示备用链输入，点 role-fallback-toggle-{role} 才展开；
    // 角色绑定输入为空显示“跟随会话”；绑定指向已删除连接时显示“原模型不可用”提示。
}
```

同时更新旧设置测试里断言“服务商与密钥”导航和默认模型字段的用例。

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnix-desktop ui::tests_v3::model_connections`
Expected: 编译失败，字段/页面不存在。

- [ ] **Step 3: 改桌面状态和事件处理**

- 删掉默认模型/默认供应商/默认地址/推荐条/旧表单相关字段与请求 builder；`SettingsSection::Providers` 保留为隐藏兼容枚举值，`SettingsSection::ALL` 移除它，侧栏不显示，`open_settings` 收到 `Providers` 时改跳到 `Models`；`Models` 标题改为“模型”。
- 初始化 `selected_* = "auto"`、`agent_connections/config_notices/config_error` 为空；`agent_presets` 只当类型模板列表保存。
- 改 `catalog_models` 按连接列表合成：包含条件 `has_credential || !base_url.is_empty() || is_local`；模型来源 `fetched_models` 非空用它否则从预设模板/已有模型找建议列表，字段填 `provider = conn.id`、`provider_name = conn.display_name`、`provider_kind = conn.kind`、`supports_reasoning_effort` 用与 Task 3 相同的规则函数（注释标明与 agent 端保持一致）。
- `ClientEvent::AgentProviderConfig` 处理：更新连接、模板、可用模型、角色、notices、config_error；不覆盖 `selected_*`，只有选择指向不存在的连接时清成 auto 并提示；若 `pending_config_action` 是连接操作且 `ok=true`，按动作关闭 editor/重置确认态；若 `ok=false`，刷新列表但保留 editor 并把 `message` 放进 editor.error；动作完成清理 `pending_config_action`；刷新模型不关菜单、不清搜索词。
- `model_settings::view` 渲染：标题和说明、提示条（按 `dismissed_config_notices` 过滤，带关闭按钮；迁移提示带“添加供应商”按钮）、错误条、供应商标题（数量、刷新、添加）、连接列表（类型 icon、显示名、类型、地址摘要、状态、编辑按钮）、行内 editor（名称/类型/地址/密钥输入框，无默认模型、无思考深度、无“保存为默认”）、编辑时类型只读，新增时类型用 `PickerMenu::ConnectionKind` 锚定字段弹出；密钥输入框 secure；有保存密钥时显示“已保存密钥”且地址变更时显示“地址已变更，请重新输入 API Key 或清除旧密钥”；清除密钥/删除二次确认按钮；测试连接复用 `provider_check::view`；角色/备用链/行为开关/数据出境策略区域沿用现有布局，但每个角色下的备用模型输入折叠在“高级”开关里默认收起；底部保存只发 `save_roles=true` 不写旧字段。`agent_config_error` 非空时禁用保存连接、清除密钥和保存角色按钮；删除连接仍可发请求；没有对应连接时相关按钮 disabled。
- `provider_check.rs` 改 `check_model`：从 `connection_editor` 读目标；编辑已有连接且地址规范化后未变、密钥留空且未点清除时传 `saved_connection_id`；其他情况传 `provider_kind` 和表单字段；`saved_connection_id` 与 `provider_kind` 严格一个非空。
- 请求构造固定语义：保存连接发 `connection_save=true`、`connection_id` 新建为空/编辑为原 id、`connection_kind`、`connection_display_name`、`base_url`、`api_key`、`clear_api_key=false`；清除密钥发 `connection_save=false`、`connection_delete=false`、`connection_id=id`、`clear_api_key=true`；删除发 `connection_delete=true`、`connection_id=id`、`clear_api_key=false`；保存角色发 `save_roles=true` 且三个连接操作字段为 false/空。每次发送前设置对应 `pending_config_action`。

- [ ] **Step 4: 运行桌面测试**

Run: `cargo test -p harnix-desktop ui::tests_v3::model_connections`
再跑 `cargo test -p harnix-desktop --lib -- --skip 远程Unix路径诊断 --skip 文件锁`（若仓库当前 skip 名单不同，按现有已知失败名单，不新增失败）。

- [ ] **Step 5: 提交**

```powershell
git add crates/harnix-desktop/src/ui.rs crates/harnix-desktop/src/ui/model_settings.rs crates/harnix-desktop/src/ui/provider_check.rs crates/harnix-desktop/src/ui/popover.rs crates/harnix-desktop/src/ui/tests_v3.rs crates/harnix-desktop/src/ui/tests_v3/model_connections.rs
git commit -s -m "feat(desktop): 模型设置改为多连接管理页"
```

---

### Task 9: 角色模型选择器和会话模型下拉

**Files:**
- Modify: `crates/harnix-desktop/src/ui/popover.rs`
- Modify: `crates/harnix-desktop/src/ui/conversation.rs`
- Modify: `crates/harnix-desktop/src/ui.rs`（`PickerMenu` 新变体、键盘处理、`open_picker` 焦点）
- Test: `crates/harnix-desktop/src/ui/tests_v3/model_connections.rs`

**Interfaces:**
- Consumes: Task 8 的 `agent_connections/catalog_models/selected_*`。
- Produces:
  - `PickerMenu::ConnectionKind`（设置页选供应商类型）；`PickerMenu::Model` 弹层状态用 `model_menu_effort_row: Option<String>`（`"auto"` 或 `"{conn}\0{model}"`）和 `model_menu_index: usize`
  - `fn session_model_button_label(&self) -> String`：无连接→“配置模型”；自动→“自动选型 · {等级}”；手动→“{模型名} · {等级}”；不支持推理等级的模型显示“默认”
  - `popover::settings_role_model_picker` 改按连接分组、带搜索框、首项“跟随会话（自动选型）”，不选推理等级
  - `popover::composer_model_picker` 改按连接分组、顶部搜索、自动行和模型行可展开四个等级、底部“管理供应商”
  - 稳定 key：`agent-model-picker-btn`、`model-picker-search`、`model-opt-auto`、`model-opt-{conn}-{model}`、`model-effort-opt-auto`、`model-effort-opt-{conn}-{model}`、`model-effort-{level}`、`model-manage-btn`、`role-model-opt-follow`、`role-model-opt-{role}-{conn}-{model}`、`role-model-empty`

- [ ] **Step 1: 写失败测试**

加四条 headless 测试：

- `composer_model_menu_groups_by_connection_and_filters_search`：三条连接（同类型两条）各有模型；打开菜单断言分组标题带显示名和数量，顺序同连接列表；输入搜索词只剩匹配模型，无结果显示空提示；清空恢复全部。
- `auto_and_model_rows_expand_effort_and_click_sets_session_selection`：自动行点箭头展开四项“默认/轻量/均衡/深度”，点“深度”后 `selected_reasoning_effort == "high"`、`selected_connection_id/model` 仍为 auto；模型行点模型本身按当前等级选中；展开该行点“均衡”后选中模型且等级变 `medium`；断言按钮标签为“模型名 · 均衡”。
- `unsupported_model_shows_default_without_effort_arrow`：DeepSeek 模型行显示“默认”且没有箭头 click 区域；之前选的高等级仍保留在状态里但标签显示“默认”。
- `role_picker_follow_session_groups_connections_and_manage_opens_models`：角色选单首项“跟随会话（自动选型）”，选模型写 `conn::model`，无单独等级项；绑定指向已删除连接时角色行显示“原模型不可用”，选择器不打勾；菜单底部“管理供应商”点击后关闭菜单并打开设置 `Models` 页；无连接时菜单显示“添加供应商”并打开设置页的新建表单。
- `model_menu_keyboard_and_ime_escape_flow`：↓/↑ 在自动行、模型行和展开的四个等级之间移动，Enter 选中当前项；展开等级后第一次 Esc 收起等级、菜单仍在，第二次 Esc 关闭；输入法组合状态下按 Esc 不关闭模型菜单。

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnix-desktop ui::tests_v3::model_connections::composer_model_menu_groups_by_connection_and_filters_search`
Expected: 失败，旧菜单按预设分组且无搜索/等级。

- [ ] **Step 3: 实现两个选择器与键盘**

- 抽公共模型列表构造：按 `agent_connections` 顺序分组，过滤空组；每行取 `catalog_models()`，按连接 id 分组，模型行去重；搜索词 trim 小写后匹配模型 id、显示名、连接显示名、类型；自动行在搜索词为空或匹配“自动/auto”时显示；分组标题带连接显示名和模型数量。选中勾看当前 `selected_connection_id/model`；角色选择器勾看角色绑定输入是否等于 `conn::model`。菜单不显示任何额度、配额、用量统计或数字徽章。
- `composer_model_picker`：向上弹出，宽 380、最大高 460；标题下搜索框（输入框垂直居中样式复用）；每行右侧有等级文字和展开箭头；展开时不关菜单，该行下方插入四个等级选项，选中项打勾；点等级只改会话字段并关闭；点模型行选中连接+模型并关闭；不支持推理等级的模型行显示“默认”且无箭头；底部固定“管理供应商”（有连接）或空状态“添加供应商”（无连接）按钮。
- 角色选择器：顶部“跟随会话（自动选型）”写空绑定；同样搜索和连接分组；不显示等级；点击写 `format!("{}::{}", conn_id, model)` 并关闭；角色绑定非空但解析不到现有连接/模型时，角色行显示“原模型不可用”提示，选择器不勾任何模型，保存角色时由服务端归一化清掉。
- `open_picker` 为 `Model` 和 `SettingsRoleModel` 聚焦 `model-picker-search`；关闭时清空 `model_search_input`、`model_menu_effort_row`、`model_menu_index`；当刷新模型收到 `AgentProviderConfig` 时这两个状态不清空（保留搜索词和展开行）。
- `on_key` 在 `PickerMenu::Model` 且输入法不在组合态时处理：Down/Up 在各行（展开等级时含四个等级）移动 `model_menu_index`；Enter 触发当前项；Esc 展开等级时先收起等级、再按 Esc 才关菜单；输入法组合中的 Esc 交给输入法不关菜单。角色选择器同样支持上下/回车/Esc。
- `conversation.rs` 去掉独立推理等级按钮，改成模型按钮调用 `session_model_button_label()`，按连接类型显示图标（自定义/OpenAI 兼容、Anthropic 等），保留点击和 disabled 条件。内联改写模型选择器也改成按连接分组、写 `conn::model`、不显示等级。
- `popover::layers` 的 settings_picker 判断加 `ConnectionKind`，用设置页配色；`layers` 渲染 `ConnectionKind` 选项（点击更新 `connection_editor.kind` 并关闭）。

- [ ] **Step 4: 运行测试**

Run: `cargo test -p harnix-desktop ui::tests_v3::model_connections`
Expected: 通过；几何断言弹层不出窗口（复用 `assert_attached_popup`）。

- [ ] **Step 5: 提交**

```powershell
git add crates/harnix-desktop/src/ui/popover.rs crates/harnix-desktop/src/ui/conversation.rs crates/harnix-desktop/src/ui.rs crates/harnix-desktop/src/ui/tests_v3/model_connections.rs
git commit -s -m "feat(desktop): 会话模型下拉按连接分组并选推理等级"
```

---

### Task 10: 会话选择生命周期、发送请求和恢复

**Files:**
- Modify: `crates/harnix-desktop/src/ui.rs`
- Modify: `crates/harnix-desktop/src/ui/conversation.rs`（如有模型标签 helper）
- Modify: `crates/harnix-desktop/src/ui/tests_v3/model_connections.rs`
- Test: `crates/harnix-desktop/src/ui/tests_v3/model_connections.rs`

**Interfaces:**
- Consumes: Task 5 `AgentSession` 字段、Task 9 选择器状态。
- Produces:
  - `start_new_session` 沿用当前 `selected_*`；若选中的连接已不存在则切回 auto 并提示
  - `apply_loaded_session_json` 恢复 `selected_provider/selected_model/reasoning_effort`；旧会话缺字段时用实际 `provider/model` 当手动选择、等级 auto；选中的连接不在当前连接列表时切回 auto 并提示
  - `submit_agent_prompt_with_images` 无连接时拦截，提示“请先添加模型供应商”，打开模型菜单（不在 composer 可见状态则打开设置模型页），不发请求
  - 请求字段：自动选型时 `provider_override=""`、`model_override=""`；手动时传连接编号和模型；`base_url_override=""`、`api_key_override=""`、`reasoning_effort = selected_reasoning_effort`
  - `set_reasoning_effort` 只改当前会话字段并提示“已切换推理等级：”；`/effort` 和快捷键走它，不再发配置保存请求
  - 内联改写和 Git 草稿请求自动选型时传 `"auto"`，手动时传连接编号和模型；`base_url_override/api_key_override` 为空

- [ ] **Step 1: 写失败测试**

在 `model_connections.rs` 加：

- `new_session_inherits_selection_and_loaded_session_restores_selection`：设置手动连接 A 模型 X 等级 high 后 `start_new_session` 保留；加载会话 JSON `selected_provider="A", selected_model="X", reasoning_effort="high"` 恢复；加载旧 JSON 只有 `provider="old-conn", model="old-model"` 时变成手动 old-conn/old-model 等级 auto；加载选中连接不在列表时会话切 auto 并出提示。
- `send_request_uses_connection_only_overrides_and_current_effort`：模拟发送自动请求断言 `provider_override/model_override/base_url_override/api_key_override` 都空、`reasoning_effort="auto"`；改选连接 B 模型 Y 和 high 后发送断言 override 为 B/Y、等级 high、地址和密钥覆盖为空；`/effort medium` 后只影响当前输入框选择，下一次请求带 medium，不发 `AgentProviderConfigReq` 保存。
- `send_without_connections_is_blocked_and_opens_model_menu`：连接列表空时调用发送，断言待发队列/网络请求没有增加、提示要求添加供应商、模型菜单或设置页被打开。
- `queued_prompt_uses_selection_when_it_is_sent`：运行中排队，随后切换连接/等级再触发 `task_completed`，断言自动发出的排队请求使用发送时的当前选择（仍按发送构建函数逻辑）。
- `deleted_connection_resets_composer_and_loaded_session_to_auto`：当前选择连接 A，收到新配置响应不再包含 A，断言选择切 auto、提示已回退自动选型；重新打开含 A 的旧会话同样处理。

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p harnix-desktop ui::tests_v3::model_connections::send_request_uses_connection_only_overrides_and_current_effort`
Expected: 失败，请求仍带旧地址/密钥或空模型时不拦截。

- [ ] **Step 3: 实现**

- 全局替换旧 `agent_provider/agent_model/agent_reasoning_effort` 语义为 `selected_connection_id/selected_model/selected_reasoning_effort`；`apply_loaded_session_json` 读取新字段并做旧会话回退；`start_new_session` 不清选择；`select_active_model` 只改选择字段并校验连接存在；`active_model_badge_label` 和角色/时间线展示解析连接显示名与模型名。
- `submit_agent_prompt_with_images` 组装请求按 Interfaces：无连接提前拦截；手动选择如果模型为空也按 auto 处理；自动传空字符串（不要传 `"auto"`，会话主流程的后端把空覆盖当自动；内联/Git 草稿保留 `"auto"` 强制自动含义）；`base_url_override`、`api_key_override` 固定空；推理等级用 `selected_reasoning_effort`。
- `trigger_agent_run` 删除“是否等于全局默认模型决定是否走角色路由”的逻辑；请求里的 `provider_override/model_override` 直接按上面规则；角色路由由后端按会话自动/手动优先级决定；`AgentSessionTurnReq` 只在一个 request builder 构造（抽取 `build_session_turn_request` 便于测试）。
- `set_reasoning_effort` 改提示“推理等级”，不触发配置保存；`cycle_reasoning_effort` 保持顺序 auto→low→medium→high→auto；`/effort` 文案改“切换推理等级”。
- `AgentProviderConfig` 响应刷新后校验当前选择：连接不存在时切回 auto 并加到 `status_notice`；当前已打开会话的 `selected_*` 如果指向已删连接也切回 auto；下次打开旧会话按上面规则处理。
- 内联改写 `InlineEditState` 初始 provider/model 取当前 `selected_*`（auto 时传 `"auto"`），选择器按连接分组；Git 草稿请求同样用当前连接/模型并清空地址/密钥覆盖。删除 `settings_editing_provider`、`agent_model_input` 等旧字段残留引用。
- 搜索所有 `default_provider/default_model/providers` 相关桌面代码和测试，清掉旧默认模型入口和保存请求；保留设置里“角色”部分不涉及默认模型的字段。

- [ ] **Step 4: 运行桌面测试**

Run: `cargo test -p harnix-desktop --lib -- --skip 远程Unix路径诊断 --skip 文件锁`
Expected: 新测试通过，既有测试除已知 Windows 环境失败外通过。

- [ ] **Step 5: 提交**

```powershell
git add crates/harnix-desktop/src/ui.rs crates/harnix-desktop/src/ui/conversation.rs crates/harnix-desktop/src/ui/tests_v3/model_connections.rs
git commit -s -m "feat(desktop): 会话按连接保存模型与推理等级选择"
```

---

### Task 11: 文档同步与全量验收

**Files:**
- Modify: `docs/design/ui-architecture.md`
- Modify: `docs/design/agent.md`
- Modify: `docs/requirements/agent.md`
- Modify: `docs/decisions.md`（如有 D26/D65 相关补充，只补连接模型选择决定）
- Test: 全仓库相关测试与构建

**Interfaces:**
- Produces: 文档口径与实现一致：模型设置只有“模型”页、连接只认用户级、D26 最低层改自动选型、协议 v2、会话级推理等级；不新增未确认的行为。

- [ ] **Step 1: 更新三份文档**

- `docs/design/ui-architecture.md`：设置侧栏删“服务商与密钥”，模型页改为连接列表/行内编辑/角色区；会话输入框模型下拉带连接分组、搜索、推理等级和“管理供应商”；删除默认模型/独立思考深度控件描述。
- `docs/design/agent.md`：写连接数据结构、凭据优先级、迁移与写盘顺序、协议 v2、运行时连接解析与会话字段、评审子代理继承规则。
- `docs/requirements/agent.md`：D26 最低层“全局默认模型”改为“自动选型”；模型配置需求改成多连接用户级；删除默认模型设置要求；补会话手动/自动优先级与旧会话兼容。

- [ ] **Step 2: 跑完整检查**

Run:
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p harnix-workspace
cargo test -p harnix-protocol
cargo test -p harnix-agent --lib
cargo test -p harnixd --lib
cargo test -p harnixd --test m4b1_daily_driver --test m4b2c_session_ops --test m4b2d_role_routing --test m4b2e_diff_and_grant_upgrade
cargo test -p harnix-desktop --lib -- --skip 远程Unix路径诊断 --skip 文件锁
```
Expected: fmt/clippy 无输出错误；新增和受影响测试全过；`harnix-agent --lib` 中既有 Windows 沙箱失败不新增；如有 `harnixd` 旧集成测试失败，修夹具而不是恢复旧默认字段。

- [ ] **Step 3: 构建桌面端**

Run: `cargo build -p harnix-desktop` 和 `cargo build -p harnix-desktop --release`
Expected: debug/release `harnix.exe` 构建成功。

- [ ] **Step 4: 交付前自查**

用 `git diff --stat` 核对本任务只改计划内文件；搜索 `default_provider`、`default_model`、`reasoning_effort` 在运行路径里的残留，确认只剩配置兼容字段、迁移读取和旧测试夹具；确认 `credentials.json` 没有在加载/迁移/目录刷新路径被写或删；确认界面没有密钥回传。

- [ ] **Step 5: 提交**

```powershell
git add docs/design/ui-architecture.md docs/design/agent.md docs/requirements/agent.md docs/decisions.md
git commit -s -m "docs: 同步多供应商连接与模型选择实现"
```